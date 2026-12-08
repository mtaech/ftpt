use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;
use chrono::{DateTime, Local, NaiveDateTime, TimeZone};
use thiserror::Error;
use photo_domain::{FocusPoint, FocusShape, ImageFormat};
use serde_json::Value as JsonValue;

use photo_domain::ExifMetadata;

/// 轻量拍摄日期来源（用于导入按日期分目录与审阅日分组，区分真 EXIF 与 mtime 回退）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureDateSource {
    /// EXIF `DateTimeOriginal`（tag `0x9003`）
    ExifOriginal,
    /// EXIF `DateTimeDigitized` / `CreateDate`（tag `0x9004` / `0x0132`）
    CreateDate,
    /// 无有效 EXIF 时回退的文件修改时间 `mtime`
    FileMtime,
}

/// 轻量拍摄日期结果（纯 Rust 64KB 头快读产物，零 Perl 进程依赖）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureDate {
    /// 规范化 EXIF 时间串：`"YYYY:MM:DD HH:MM:SS"`
    pub date_time: String,
    /// 日期分组键：`"YYYY-MM-DD"`
    pub date_ymd: String,
    /// Unix 秒时间戳（本地时区近似，用于排序/聚类）
    pub timestamp_secs: i64,
    pub source: CaptureDateSource,
}

/// 批量调用 exiftool 时的每块文件上限（约 128×35 行 ≈ 4,500 行，远低于 20,000 行 / 8MB 上限）。
const EXIFTOOL_BATCH_CHUNK: usize = 128;

/// 纯 Rust EXIF 头部快读最大读取字节数（64KB 覆盖绝大多数相机 JPEG APP1 与 TIFF/RAW IFD0+ExifIFD）。
const FAST_EXIF_HEADER_LIMIT: usize = 64 * 1024;

/// EXIF 提取错误
#[derive(Error, Debug)]
pub enum ExifError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("EXIF parse error: {0}")]
    Parse(String),
    #[error("RAW EXIF error: {0}")]
    Raw(String),
    #[error("EXIF provider error: {0}")]
    Provider(String),
}

// ============================================================================
// EXIF 后端抽象（2026-08 重构：kamadak-exif 移除，exiftool 为主后端）
//
// 统一接口：前端（`photo-ui`）启动时经 [`init_provider`] 注入后端（默认 exiftool，
// 找不到二进制时回退 FlashRaw）；调用方永远走 [`extract_exif`] 模块函数，
// 不感知具体后端。对焦点等厂商私有字段由 exiftool 主后端解析（SubjectArea /
// AFPointPosition / AFAreaX*）；无 exiftool 时由 FlashRaw 兜底基础 RAW 元数据。
// ============================================================================

/// EXIF 提取后端抽象
pub trait ExifProvider: Send + Sync {
    /// 提取单个文件 EXIF
    fn extract(&self, path: &Path, format: &ImageFormat) -> Result<ExifMetadata, ExifError>;

    /// 类型擦除访问（shutdown 时 downcast 到具体后端）
    fn as_any(&self) -> &dyn std::any::Any;

    /// 批量提取（后端可一次起多个子进程/单次命令处理，默认退化为逐文件）
    fn extract_batch(
        &self,
        files: &[(PathBuf, ImageFormat)],
    ) -> Vec<(PathBuf, Result<ExifMetadata, ExifError>)> {
        files
            .iter()
            .map(|(p, f)| (p.clone(), self.extract(p, f)))
            .collect()
    }
}

/// 全局 EXIF provider（`photo-ui` 启动时设置；未设置时惰性取默认）
static PROVIDER: OnceLock<Arc<dyn ExifProvider>> = OnceLock::new();

/// 注入全局 provider（幂等：重复调用返回 Err 表示已被占用）
pub fn init_provider(p: Arc<dyn ExifProvider>) -> Result<(), Arc<dyn ExifProvider>> {
    PROVIDER.set(p)
}

/// 全局 provider：默认尝试 exiftool，失败回退 FlashRaw（RAW 可用基础元数据，常规图无后端）
///
/// 测试环境（cfg(test)）不 spawn 真实 exiftool 进程——避免残留子进程
/// 拖住后续 cargo 命令（Windows 文件锁/句柄问题）；exiftool 的 JSON 映射
/// 由纯函数测试覆盖，进程层协议用 photo-engine example 手动验证。
fn provider() -> &'static dyn ExifProvider {
    PROVIDER
        .get_or_init(|| -> Arc<dyn ExifProvider> {
            #[cfg(test)]
            {
                return Arc::new(FlashRawProvider);
            }
            #[cfg(not(test))]
            {
                match ExifToolProvider::spawn() {
                    Ok(p) => Arc::new(p),
                    Err(e) => {
                        tracing::warn!("exiftool 不可用（{e}），回退 FlashRaw 后端");
                        Arc::new(FlashRawProvider)
                    }
                }
            }
        })
        .as_ref()
}

/// 关闭全局 exiftool 长驻进程（`photo-ui` 退出时调用；无 exiftool 时 no-op）
pub fn shutdown_provider() {
    if let Some(p) = PROVIDER.get() {
        if let Some(t) = p.as_ref().as_any().downcast_ref::<ExifToolProvider>() {
            t.terminate();
        }
    }
}

/// 统一入口：委托全局 provider 提取，失败时记录 warning
pub fn extract_exif(path: &Path, format: &ImageFormat) -> Result<ExifMetadata, ExifError> {
    let result = provider().extract(path, format);
    if let Err(e) = &result {
        tracing::warn!("EXIF 提取失败 {} (格式 {:?}): {e}", path.display(), format);
    }
    result
}

/// 统一入口：批量提取（exiftool 后端按 128 张分块处理，既大幅降低进程往返又不会撞 20k 行/8MB 输出上限；
/// 其他后端按 trait 默认实现退化为逐文件）。返回顺序与入参一致。
pub fn extract_batch(
    files: &[(PathBuf, ImageFormat)],
) -> Vec<(PathBuf, Result<ExifMetadata, ExifError>)> {
    let results = provider().extract_batch(files);
    for (path, r) in &results {
        if let Err(e) = r {
            tracing::warn!("EXIF 批量提取失败 {}: {e}", path.display());
        }
    }
    results
}

/// 可取消的分块批量 EXIF 提取：每 128 张为一块，块间检查 `cancel` 令牌。
pub fn extract_batch_cancelable(
    files: &[(PathBuf, ImageFormat)],
    cancel: &AtomicBool,
) -> Vec<(PathBuf, Result<ExifMetadata, ExifError>)> {
    let mut out = Vec::with_capacity(files.len());
    for chunk in files.chunks(EXIFTOOL_BATCH_CHUNK) {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        out.extend(extract_batch(chunk));
    }
    out
}

/// 从 Unix 秒时间戳构造 `CaptureDate`（按本地时区格式化，标记 `FileMtime`）。
pub fn capture_date_from_mtime(mtime_secs: i64) -> Option<CaptureDate> {
    let dt: DateTime<Local> = Local.timestamp_opt(mtime_secs, 0).single()?;
    Some(CaptureDate {
        date_time: dt.format("%Y:%m:%d %H:%M:%S").to_string(),
        date_ymd: dt.format("%Y-%m-%d").to_string(),
        timestamp_secs: mtime_secs,
        source: CaptureDateSource::FileMtime,
    })
}

/// 校验并构造 EXIF ASCII 日期串（`"YYYY:MM:DD HH:MM:SS"`）。排除全零占位 `"0000:00:00 00:00:00"`。
fn parse_exif_ascii_datetime(raw: &str, source: CaptureDateSource) -> Option<CaptureDate> {
    let trimmed = raw.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    if trimmed.len() < 19 || !trimmed.is_ascii() {
        return None;
    }
    let slice = &trimmed[..19];
    if slice.starts_with("0000") {
        return None;
    }
    let naive = NaiveDateTime::parse_from_str(slice, "%Y:%m:%d %H:%M:%S")
        .or_else(|_| NaiveDateTime::parse_from_str(slice, "%Y-%m-%d %H:%M:%S"))
        .or_else(|_| NaiveDateTime::parse_from_str(slice, "%Y-%m-%dT%H:%M:%S"))
        .ok()?;
    let timestamp_secs = Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|dt| dt.timestamp())
        .unwrap_or_else(|| naive.and_utc().timestamp());
    Some(CaptureDate {
        date_time: naive.format("%Y:%m:%d %H:%M:%S").to_string(),
        date_ymd: naive.format("%Y-%m-%d").to_string(),
        timestamp_secs,
        source,
    })
}

fn read_u16_endian(buf: &[u8], off: usize, big_endian: bool) -> Option<u16> {
    let end = off.checked_add(2)?;
    let s = buf.get(off..end)?;
    Some(if big_endian {
        u16::from_be_bytes([s[0], s[1]])
    } else {
        u16::from_le_bytes([s[0], s[1]])
    })
}

fn read_u32_endian(buf: &[u8], off: usize, big_endian: bool) -> Option<u32> {
    let end = off.checked_add(4)?;
    let s = buf.get(off..end)?;
    Some(if big_endian {
        u32::from_be_bytes([s[0], s[1], s[2], s[3]])
    } else {
        u32::from_le_bytes([s[0], s[1], s[2], s[3]])
    })
}

/// 解析 TIFF 块内的 ASCII tag（type=2，count>=19）：支持偏移引用与溢出安全切片读取。
fn read_tiff_ascii_value(tiff: &[u8], count: u32, val_off_pos: usize, big_endian: bool) -> Option<&str> {
    if count < 19 || count > 64 {
        return None;
    }
    let data_off = read_u32_endian(tiff, val_off_pos, big_endian)? as usize;
    let end = data_off.checked_add(count as usize)?;
    let slice = tiff.get(data_off..end)?;
    std::str::from_utf8(slice).ok()
}

/// 纯 Rust 解析 TIFF 头部（支持标准 TIFF `II/MM` + 0x002A 与松下 RW2 `II` + 0x0055），
/// 依次提取 `DateTimeOriginal(0x9003)` → `DateTimeDigitized(0x9004)` → `DateTime(0x0132)`。
pub(crate) fn parse_exif_date_from_tiff(tiff: &[u8]) -> Option<CaptureDate> {
    if tiff.len() < 8 {
        return None;
    }
    let big_endian = match &tiff[0..2] {
        b"II" => false,
        b"MM" => true,
        _ => return None,
    };
    let magic = read_u16_endian(tiff, 2, big_endian)?;
    // 0x002A = 标准 TIFF/EXIF/NEF/CR2/ARW/DNG/PEF；0x0055 = Panasonic RW2
    if magic != 0x002A && magic != 0x0055 {
        return None;
    }
    let ifd0_off = read_u32_endian(tiff, 4, big_endian)? as usize;
    let ifd0_count = (read_u16_endian(tiff, ifd0_off, big_endian)? as usize).min(256);

    let mut exif_ifd_off: Option<usize> = None;
    let mut fallback_datetime: Option<CaptureDate> = None;
    for i in 0..ifd0_count {
        let entry = ifd0_off.checked_add(2)?.checked_add(i * 12)?;
        if entry + 12 > tiff.len() {
            break;
        }
        let tag = read_u16_endian(tiff, entry, big_endian)?;
        let ty = read_u16_endian(tiff, entry + 2, big_endian)?;
        let count = read_u32_endian(tiff, entry + 4, big_endian)?;
        match tag {
            0x8769 => {
                // ExifIFDPointer（LONG / IFD）
                if let Some(off) = read_u32_endian(tiff, entry + 8, big_endian) {
                    exif_ifd_off = Some(off as usize);
                }
            }
            0x0132 if ty == 2 => {
                if let Some(s) = read_tiff_ascii_value(tiff, count, entry + 8, big_endian)
                    && let Some(dt) = parse_exif_ascii_datetime(s, CaptureDateSource::CreateDate)
                {
                    fallback_datetime = Some(dt);
                }
            }
            _ => {}
        }
    }

    if let Some(exif_off) = exif_ifd_off
        && let Some(exif_count) = read_u16_endian(tiff, exif_off, big_endian)
    {
        let mut create_date: Option<CaptureDate> = None;
        for i in 0..(exif_count as usize).min(256) {
            let Some(entry) = exif_off.checked_add(2).and_then(|v| v.checked_add(i * 12)) else {
                break;
            };
            if entry + 12 > tiff.len() {
                break;
            }
            let Some(tag) = read_u16_endian(tiff, entry, big_endian) else {
                break;
            };
            let Some(ty) = read_u16_endian(tiff, entry + 2, big_endian) else {
                break;
            };
            let Some(count) = read_u32_endian(tiff, entry + 4, big_endian) else {
                break;
            };
            if ty != 2 {
                continue;
            }
            match tag {
                0x9003 => {
                    if let Some(s) = read_tiff_ascii_value(tiff, count, entry + 8, big_endian)
                        && let Some(dt) =
                            parse_exif_ascii_datetime(s, CaptureDateSource::ExifOriginal)
                    {
                        return Some(dt);
                    }
                }
                0x9004 if create_date.is_none() => {
                    if let Some(s) = read_tiff_ascii_value(tiff, count, entry + 8, big_endian) {
                        create_date = parse_exif_ascii_datetime(s, CaptureDateSource::CreateDate);
                    }
                }
                _ => {}
            }
        }
        if create_date.is_some() {
            return create_date;
        }
    }

    fallback_datetime
}

/// 纯 Rust 解析 JPEG APP1 EXIF 拍摄时间（不解码像素、不读超过 64KB）。
pub(crate) fn parse_exif_date_from_jpeg(bytes: &[u8]) -> Option<CaptureDate> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut pos = 2usize;
    while pos + 4 <= bytes.len() {
        // 标准 JPEG 段必须以 0xFF 起始；遇到畸形非 marker 字节立刻停止，避免盲跳
        if bytes[pos] != 0xFF {
            break;
        }
        // 跳过连续填充 0xFF
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;
        // SOS / EOI 后均为图像熵编码流，停止扫描
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        // 无长度段（RST0..7 / TEM / SOI）
        if matches!(marker, 0x01 | 0xD0..=0xD8) {
            continue;
        }
        let Some(len_end) = pos.checked_add(2) else {
            break;
        };
        if len_end > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        if seg_len < 2 {
            break;
        }
        let payload_start = len_end;
        let payload_end = pos.saturating_add(seg_len).min(bytes.len());
        if marker == 0xE1
            && payload_end > payload_start.saturating_add(6)
            && &bytes[payload_start..payload_start + 6] == b"Exif\0\0"
            && let Some(dt) = parse_exif_date_from_tiff(&bytes[payload_start + 6..payload_end])
        {
            return Some(dt);
        }
        pos = pos.saturating_add(seg_len);
    }
    None
}

/// 纯 Rust 64KB 头部拍摄时间快读：
/// - JPEG：扫 APP1 EXIF 提取 `DateTimeOriginal`/`DateTimeDigitized`/`DateTime`；
/// - TIFF-based RAW（NEF/CR2/ARW/DNG/ORF/PEF/RW2 等）：直接解析前 64KB TIFF IFD；
/// - 未命中或视频/PNG 等格式：回退文件修改时间 `mtime`（`CaptureDateSource::FileMtime`）。
pub fn read_capture_date_fast(path: &Path, format: &ImageFormat) -> Option<CaptureDate> {
    if matches!(
        format,
        ImageFormat::Jpeg | ImageFormat::Tiff | ImageFormat::Raw(_)
    ) && let Ok(mut file) = std::fs::File::open(path)
    {
        let mut buf = [0u8; FAST_EXIF_HEADER_LIMIT];
        let mut filled = 0usize;
        while filled < buf.len() {
            match file.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(_) => break,
            }
        }
        let head = &buf[..filled];
        let parsed = if matches!(format, ImageFormat::Jpeg) {
            parse_exif_date_from_jpeg(head)
        } else {
            parse_exif_date_from_tiff(head).or_else(|| parse_exif_date_from_jpeg(head))
        };
        if parsed.is_some() {
            return parsed;
        }
    }

    // 回退文件修改时间 mtime
    let mtime = std::fs::metadata(path).ok()?.modified().ok()?;
    let secs = mtime
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)?;
    capture_date_from_mtime(secs)
}

// ============================================================================
// exiftool 后端（主）：-stay_open 长驻进程 + JSON 输出
// ============================================================================

/// 提取的 exiftool tag 列表（# 后缀 = 数值格式）
const EXIFTOOL_TAGS: &[&str] = &[
    "-Make", "-Model", "-LensModel", "-Lens",
    "-ExposureTime", "-FNumber", "-ISO", "-FocalLength",
    "-ExposureCompensation", "-WhiteBalance", "-DateTimeOriginal",
    "-CreateDate", "-MediaCreateDate",
    "-ImageWidth", "-ImageHeight", "-Orientation#", "-ColorSpace",
    "-GPSLatitude#", "-GPSLongitude#", "-GPSAltitude#",
    "-SubjectArea", "-AFPointPosition", "-AFAreaSize",
    "-AFImageWidth", "-AFAreaXPosition", "-AFAreaYPosition",
    "-AFAreaWidth", "-AFAreaHeight",
];

/// exiftool 长驻会话（-stay_open True -@ -，stdin 写参数、stdout 读 JSON）
struct ExifToolSession {
    #[allow(dead_code)]
    child: Child,
    stdin: BufWriter<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    /// 协议错位标记：任一次执行失败后置位，下次使用前重建子进程
    poisoned: bool,
}

impl Drop for ExifToolSession {
    fn drop(&mut self) {
        // 通知 exiftool 退出并回收子进程（防泄漏；ExifToolProvider 销毁时触发）
        let _ = writeln!(self.stdin, "-stay_open");
        let _ = writeln!(self.stdin, "False");
        let _ = writeln!(self.stdin, "-execute");
        let _ = self.stdin.flush();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl ExifToolSession {
    /// 执行一次参数列表：写 stdin + `-execute`，读 stdout 直到 `{ready}` 标记。
    /// 任一步失败都置 poisoned——会话可能残留未读完的输出，下一条命令会错位。
    fn execute(&mut self, args: &[String]) -> Result<String, ExifError> {
        let result = self.execute_inner(args);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn execute_inner(&mut self, args: &[String]) -> Result<String, ExifError> {
        for a in args {
            writeln!(self.stdin, "{a}").map_err(|e| ExifError::Provider(format!("写 exiftool stdin 失败: {e}")))?;
        }
        writeln!(self.stdin, "-execute")
            .map_err(|e| ExifError::Provider(format!("写 exiftool execute 失败: {e}")))?;
        self.stdin.flush().map_err(|e| ExifError::Provider(format!("flush exiftool stdin 失败: {e}")))?;
        let mut out = String::new();
        let mut line = String::new();
        let mut lines = 0u32;
        loop {
            line.clear();
            let n = self
                .stdout
                .read_line(&mut line)
                .map_err(|e| ExifError::Provider(format!("读 exiftool stdout 失败: {e}")))?;
            if n == 0 {
                return Err(ExifError::Provider("exiftool 提前退出（进程崩溃？）".into()));
            }
            if line.trim() == "{ready}" {
                break;
            }
            out.push_str(&line);
            lines += 1;
            // 防御：异常文件可能让 exiftool 刷出大量错误行，限制读取上限避免挂起
            if lines > 20_000 || out.len() > 8 * 1024 * 1024 {
                return Err(ExifError::Provider("exiftool 输出异常（超出上限）".into()));
            }
        }
        Ok(out)
    }
}

/// exiftool 后端（主）：长驻进程复用，避免每次 spawn 的 Perl 启动开销
pub struct ExifToolProvider {
    inner: Mutex<ExifToolSession>,
}

impl ExifToolProvider {
    /// 定位 exiftool 根目录/二进制：env PHOTO_EXIFTOOL → exe 同级 exiftool/ →
    /// 仓库 local-lib/exiftool/（开发/测试）→ PATH
    #[doc(hidden)]
    pub fn debug_find_root() -> Option<PathBuf> {
        Self::find_root()
    }
    #[doc(hidden)]
    pub fn debug_resolve() -> Option<(PathBuf, Vec<String>)> {
        Self::resolve_cmd()
    }
    /// 从可执行文件路径查找随包分发的 exiftool（便携布局 exe 同级 exiftool/，
    /// 或 AppImage / FHS 布局 `<prefix>/bin/ftpt` → `<prefix>/share/ftpt/exiftool/`）。
    fn find_bundled_near_exe(exe: &Path) -> Option<PathBuf> {
        let d = exe.parent()?;
        let dir = d.join("exiftool");
        if dir.is_dir() {
            return Some(dir);
        }
        let f = d.join("exiftool.exe");
        if f.exists() {
            return Some(f);
        }
        // AppImage / FHS 布局兜底：<prefix>/bin/ftpt → <prefix>/share/ftpt/exiftool/
        if let Some(prefix) = d.parent() {
            let share_dir = prefix.join("share").join("ftpt").join("exiftool");
            if share_dir.is_dir() {
                return Some(share_dir);
            }
        }
        None
    }

    /// 定位 exiftool 根目录/二进制：env PHOTO_EXIFTOOL → exe 同级/FHS share/ftpt exiftool/ →
    /// 仓库 local-lib/exiftool/（开发/测试）→ PATH
    fn find_root() -> Option<PathBuf> {
        // env 覆盖：可指向文件或目录（空串按未设置）
        if let Some(p) = std::env::var_os("PHOTO_EXIFTOOL").filter(|v| !v.is_empty()) {
            let p = PathBuf::from(p);
            if p.exists() {
                return Some(p);
            }
        }
        // 打包布局：exe 同级 exiftool/ 或 FHS share/ftpt/exiftool/
        if let Ok(exe) = std::env::current_exe() {
            if let Some(found) = Self::find_bundled_near_exe(&exe) {
                return Some(found);
            }
        }
        // 开发/测试布局：从 CARGO_MANIFEST_DIR / cwd / exe 向上找仓库 local-lib/exiftool/
        // （CARGO_TARGET_DIR 在仓库外时，只从 exe 向上找不到仓库根——cargo run -p photo-ui 常见）
        let mut starts: Vec<PathBuf> = Vec::new();
        if let Ok(m) = std::env::var("CARGO_MANIFEST_DIR") {
            starts.push(PathBuf::from(m));
        }
        if let Ok(cwd) = std::env::current_dir() {
            starts.push(cwd);
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(d) = exe.parent() {
                starts.push(d.to_path_buf());
            }
        }
        for start in starts {
            let mut dir = Some(start);
            for _ in 0..6 {
                let Some(d) = dir else { break };
                let cand = d.join("local-lib").join("exiftool");
                if cand.is_dir() {
                    return Some(cand);
                }
                dir = d.parent().map(|p| p.to_path_buf());
            }
        }
        // PATH
        for dir in std::env::split_paths(&std::env::var("PATH").unwrap_or_default()) {
            for name in ["exiftool.exe", "exiftool"] {
                let p = dir.join(name);
                if p.exists() {
                    return Some(p);
                }
            }
        }
        None
    }

    /// 解析实际执行命令：(program, args 前缀)
    ///
    /// Windows 官方包为 exiftool(-k).exe（内嵌 -k，每个命令后等 ENTER，
    /// 不适合程序化调用）→ 用同目录 perl.exe + exiftool.pl。
    /// Linux 源码包为纯 Perl 脚本 → 用系统 perl 执行。
    fn resolve_cmd() -> Option<(PathBuf, Vec<String>)> {
        let root = Self::find_root()?;
        Self::resolve_cmd_from_root(&root)
    }

    /// 根据已定位的根路径解析实际执行命令（纯路径逻辑，便于单测）。
    fn resolve_cmd_from_root(root: &Path) -> Option<(PathBuf, Vec<String>)> {
        if root.is_file() {
            // 用户显式指定二进制（如 PATH 里的正式 exiftool）
            return Some((root.to_path_buf(), Vec::new()));
        }
        // 目录：按平台解析（local-lib/exiftool/{windows,linux} 固定布局，
        // 版本号记录在 VERSION.txt，升级时覆盖对应平台目录即可）
        #[cfg(windows)]
        {
            let win = root.join("windows");
            let perl = win.join("exiftool_files").join("perl.exe");
            let pl = win.join("exiftool_files").join("exiftool.pl");
            if perl.exists() && pl.exists() {
                return Some((perl, vec![pl.to_string_lossy().into_owned()]));
            }
            let exe = win.join("exiftool.exe");
            if exe.exists() {
                return Some((exe, Vec::new()));
            }
        }
        #[cfg(not(windows))]
        {
            // Linux 源码包：优先 <root>/linux/exiftool，也兼容直接指向 linux/ 目录的 <root>/exiftool
            for script in [root.join("linux").join("exiftool"), root.join("exiftool")] {
                if script.is_file() {
                    return Some((
                        PathBuf::from("perl"),
                        vec![script.to_string_lossy().into_owned()],
                    ));
                }
            }
        }
        None
    }

    /// 启动长驻进程（自动定位 + 平台解析执行方式）
    pub fn spawn() -> Result<Self, ExifError> {
        let (prog, prefix) = Self::resolve_cmd().ok_or_else(|| {
            ExifError::Provider(
                "未找到 exiftool（env PHOTO_EXIFTOOL / exe 同级 exiftool/ / local-lib / PATH）".into(),
            )
        })?;
        Self::spawn_with(&prog, &prefix)
    }

    /// 用解析出的 (program, args 前缀) 启动长驻进程
    pub fn spawn_with(program: &Path, prefix: &[String]) -> Result<Self, ExifError> {
        let mut cmd = Command::new(program);
        cmd.args(prefix);
        let mut child = cmd
            .args(["-stay_open", "True", "-@", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| ExifError::Provider(format!("启动 exiftool 失败: {e}")))?;
        let stdin = BufWriter::new(
            child
                .stdin
                .take()
                .ok_or_else(|| ExifError::Provider("exiftool stdin 不可用".into()))?,
        );
        let stdout = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| ExifError::Provider("exiftool stdout 不可用".into()))?,
        );
        Ok(Self {
            inner: Mutex::new(ExifToolSession {
                child,
                stdin,
                stdout,
                poisoned: false,
            }),
        })
    }

    /// 取得可用会话锁：上次执行失败（poisoned）时先重建子进程再返回。
    /// 持锁重建——其他线程阻塞在 lock 上，不会拿到已错位的旧会话。
    fn lock_healthy(&self) -> Result<std::sync::MutexGuard<'_, ExifToolSession>, ExifError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|e| ExifError::Provider(format!("exiftool 会话锁中毒: {e}")))?;
        if guard.poisoned {
            let fresh = Self::spawn()?;
            let new_session = fresh
                .inner
                .into_inner()
                .map_err(|_| ExifError::Provider("exiftool 新会话不可用".into()))?;
            *guard = new_session;
            tracing::warn!("exiftool 会话已重建（上次执行失败导致协议错位）");
        }
        Ok(guard)
    }

    /// 终止长驻进程（应用退出时调用；session Drop 也会 kill，这里主动触发）
    pub fn terminate(&self) {
        if let Ok(mut s) = self.inner.lock() {
            // 通知退出并回收（写失败/已死则静默）
            let _ = writeln!(s.stdin, "-stay_open");
            let _ = writeln!(s.stdin, "False");
            let _ = writeln!(s.stdin, "-execute");
            let _ = s.stdin.flush();
            let _ = s.child.kill();
            let _ = s.child.wait();
        }
    }

    /// 构造一次提取命令的参数（JSON + tag 列表 + 路径）
    /// 注意：不能用 -q——它同时抑制 -stay_open 模式的 {ready} 标记，
    /// 导致 execute 读不到结果边界而挂起。
    fn command_args(paths: &[&Path]) -> Vec<String> {
        let mut args = vec![
            "-json".into(),
            "-charset".into(),
            "filename=UTF8".into(),
        ];
        args.extend(EXIFTOOL_TAGS.iter().map(|t| (*t).to_string()));
        args.extend(paths.iter().map(|p| p.to_string_lossy().into_owned()));
        args
    }
}

impl ExifProvider for ExifToolProvider {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn extract(&self, path: &Path, _format: &ImageFormat) -> Result<ExifMetadata, ExifError> {
        let mut session = self.lock_healthy()?;
        let args = Self::command_args(std::slice::from_ref(&path));
        let out = session.execute(&args)?;
        let arr: Vec<JsonValue> = serde_json::from_str(&out)
            .map_err(|e| ExifError::Parse(format!("exiftool JSON 解析失败: {e}")))?;
        let v = arr
            .first()
            .ok_or_else(|| ExifError::Parse("exiftool 返回空结果".into()))?;
        exif_json_to_meta(v, path)
    }

    fn extract_batch(
        &self,
        files: &[(PathBuf, ImageFormat)],
    ) -> Vec<(PathBuf, Result<ExifMetadata, ExifError>)> {
        if files.is_empty() {
            return Vec::new();
        }
        // 按每批 128 张分块调用，既复用长驻进程又避免 >600 张撞 20,000 行 / 8MB 溢出导致会话重建
        let mut all_results = Vec::with_capacity(files.len());
        for chunk in files.chunks(EXIFTOOL_BATCH_CHUNK) {
            let mut session = match self.lock_healthy() {
                Ok(s) => s,
                Err(e) => {
                    all_results.extend(chunk.iter().map(|(p, _)| {
                        (
                            p.clone(),
                            Err(ExifError::Provider(format!("exiftool 会话不可用: {e}"))),
                        )
                    }));
                    continue;
                }
            };
            let paths: Vec<&Path> = chunk.iter().map(|(p, _)| p.as_path()).collect();
            let args = Self::command_args(&paths);
            let out = match session.execute(&args) {
                Ok(o) => o,
                Err(e) => {
                    all_results.extend(chunk.iter().map(|(p, _)| {
                        (
                            p.clone(),
                            Err(ExifError::Provider(format!("exiftool 批量提取失败: {e}"))),
                        )
                    }));
                    continue;
                }
            };
            let arr: Vec<JsonValue> = serde_json::from_str(&out).unwrap_or_default();
            // 按 SourceFile 匹配回每个文件（Windows 回显可能是反斜杠，统一正斜杠）
            let mut map = std::collections::HashMap::with_capacity(arr.len());
            for v in arr {
                if let Some(sf) = v.get("SourceFile").and_then(|x| x.as_str()) {
                    map.insert(sf.replace('\\', "/"), v);
                }
            }
            all_results.extend(chunk.iter().map(|(p, _)| {
                let key = p.to_string_lossy().replace('\\', "/");
                let res = map
                    .get(&key)
                    .map(|v| exif_json_to_meta(v, p))
                    .unwrap_or_else(|| {
                        Err(ExifError::Parse(format!(
                            "exiftool 未返回 {} 的结果",
                            p.display()
                        )))
                    });
                (p.clone(), res)
            }));
        }
        all_results
    }
}

/// 快门秒数 → 显示字符串（整倒数 → "1/N"，否则秒）
fn format_shutter(secs: f64) -> String {
    if secs <= 0.0 {
        return String::new();
    }
    let inv = (1.0 / secs).round();
    if (inv - (1.0 / secs)).abs() < 0.01 && inv <= 100_000.0 {
        format!("1/{inv}")
    } else {
        format!("{secs:.4}s")
    }
}

/// exiftool JSON 对象 → ExifMetadata
fn exif_json_to_meta(v: &JsonValue, path: &Path) -> Result<ExifMetadata, ExifError> {
    let mut meta = ExifMetadata::default();
    // 字符串 tag（空串视为缺失）
    let str_opt = |k: &str| v.get(k).and_then(|x| x.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
    meta.camera.make = str_opt("Make");
    meta.camera.model = str_opt("Model");
    meta.camera.lens = str_opt("LensModel").or_else(|| str_opt("Lens"));
    meta.date_time_original = str_opt("DateTimeOriginal")
        .or_else(|| str_opt("CreateDate"))
        .or_else(|| str_opt("MediaCreateDate"));
    meta.shooting.white_balance = str_opt("WhiteBalance");
    meta.color_space = str_opt("ColorSpace");

    // 数值/字符串混合 tag
    meta.shooting.exposure_time = str_opt("ExposureTime").or_else(|| {
        v.get("ExposureTime")
            .and_then(|x| x.as_f64())
            .map(format_shutter)
            .filter(|s| !s.is_empty())
    });
    meta.shooting.f_number = v
        .get("FNumber")
        .and_then(|x| x.as_f64())
        .map(|f| format!("{f}"))
        .or_else(|| str_opt("FNumber"));
    meta.shooting.iso = v
        .get("ISO")
        .and_then(|x| x.as_u64())
        .map(|x| x as u32)
        .or_else(|| str_opt("ISO").and_then(|s| s.parse().ok()));
    meta.shooting.focal_length = str_opt("FocalLength");
    meta.shooting.exposure_compensation = str_opt("ExposureCompensation").or_else(|| {
        v.get("ExposureCompensation")
            .and_then(|x| x.as_f64())
            .map(|f| format!("{f}"))
    });

    meta.image_width = v.get("ImageWidth").and_then(|x| x.as_u64()).map(|x| x as u32);
    meta.image_height = v.get("ImageHeight").and_then(|x| x.as_u64()).map(|x| x as u32);
    meta.orientation = v.get("Orientation").and_then(|x| x.as_u64()).map(|x| x as u16);

    // GPS：exiftool `-GPSLatitude#` 输出十进制度（南纬/西经已带符号）
    // 存 (deg, 0, 0)，enrich_with_exif 的 dms_to_decimal(deg,0,0) = deg 原样
    meta.gps.latitude = v.get("GPSLatitude").and_then(|x| x.as_f64()).map(|d| (d, 0.0, 0.0));
    meta.gps.longitude = v.get("GPSLongitude").and_then(|x| x.as_f64()).map(|d| (d, 0.0, 0.0));
    meta.gps.altitude = v.get("GPSAltitude").and_then(|x| x.as_f64());

    // 对焦点：SubjectArea（JPEG）→ Panasonic AFPointPosition+AFAreaSize → Nikon AFAreaX*
    meta.focus_point = focus_from_exif_json(v);

    if let Ok(fs) = std::fs::metadata(path) {
        meta.file_size = Some(fs.len());
    }
    Ok(meta)
}

/// 从 exiftool JSON 构造对焦点（优先级：JPEG SubjectArea > Panasonic > Nikon）
fn focus_from_exif_json(v: &JsonValue) -> Option<FocusPoint> {
    // 1) JPEG 标准 SubjectArea（像素坐标，需尺寸 + orientation 归一化）
    if let Some(s) = v.get("SubjectArea").and_then(|x| x.as_str()) {
        if let (Some(iw), Some(ih)) = (
            v.get("ImageWidth").and_then(|x| x.as_u64()),
            v.get("ImageHeight").and_then(|x| x.as_u64()),
        ) {
            if iw > 0 && ih > 0 {
                if let Some((shape, x, y, w, h)) = subject_area_str(s) {
                    return Some(normalize_focus(
                        shape,
                        x,
                        y,
                        w,
                        h,
                        v.get("Orientation").and_then(|x| x.as_u64()).map(|x| x as u16),
                        iw as f64,
                        ih as f64,
                    ));
                }
            }
        }
    }
    // 2) Panasonic AFPointPosition（中心 0–1）+ AFAreaSize（区域尺寸 0–1）
    if let Some((cx, cy)) = pair_str(v.get("AFPointPosition").and_then(|x| x.as_str()).unwrap_or("")) {
        if let Some((w, h)) = pair_str(v.get("AFAreaSize").and_then(|x| x.as_str()).unwrap_or("")) {
            if w > 0.0 && h > 0.0 && cx >= 0.0 && cx <= 1.0 && cy >= 0.0 && cy <= 1.0 {
                return Some(FocusPoint::rectangle(
                    (cx - w / 2.0) as f32,
                    (cy - h / 2.0) as f32,
                    w as f32,
                    h as f32,
                ));
            }
            return Some(FocusPoint::point(cx as f32, cy as f32));
        }
        return Some(FocusPoint::point(cx as f32, cy as f32));
    }
    // 3) Nikon AFImageWidth + AFAreaX/YPosition（AF 图像坐标系，同本地 parse_af_info）
    if let Some(img_w) = v.get("AFImageWidth").and_then(|x| x.as_f64()) {
        if img_w > 0.0 {
            let get = |k: &str| v.get(k).and_then(|x| x.as_f64());
            if let (Some(xp), Some(yp)) = (get("AFAreaXPosition"), get("AFAreaYPosition")) {
                let img_h = get("AFImageHeight").unwrap_or(img_w);
                if img_h > 0.0 {
                    let (w, h) = (get("AFAreaWidth").unwrap_or(0.0), get("AFAreaHeight").unwrap_or(0.0));
                    return Some(FocusPoint::rectangle(
                        ((xp - w / 2.0) / img_w) as f32,
                        ((yp - h / 2.0) / img_h) as f32,
                        (w / img_w) as f32,
                        (h / img_h) as f32,
                    ));
                }
            }
        }
    }
    None
}

/// 解析 "x y" 对（空白分隔）
fn pair_str(s: &str) -> Option<(f64, f64)> {
    let mut it = s.split_whitespace();
    let x = it.next()?.parse().ok()?;
    let y = it.next()?.parse().ok()?;
    Some((x, y))
}

/// 解析 exiftool SubjectArea 字符串："x y" 点 / "x y d" 圆 / "x y w h" 矩形（像素）
fn subject_area_str(s: &str) -> Option<(FocusShape, f64, f64, f64, f64)> {
    let nums: Vec<f64> = s.split_whitespace().filter_map(|t| t.parse().ok()).collect();
    match nums.as_slice() {
        [x, y] => Some((FocusShape::Point, *x, *y, 0.0, 0.0)),
        [x, y, d] => Some((FocusShape::Circle, *x, *y, *d, *d)),
        [x, y, w, h] => Some((FocusShape::Rectangle, *x, *y, *w, *h)),
        _ => None,
    }
}

/// 像素矩形按 EXIF orientation 旋转（相对原始图像坐标，原点左上）。
/// 返回旋转后的 (左上角 x, 左上角 y, 宽, 高)：
/// - 3 (180°)：(W-x-w, H-y-h)，尺寸不变
/// - 6 (90° CW)：(H-y-h, x)，宽高交换
/// - 8 (270° CW)：(y, W-x-w)，宽高交换
/// 其余（1/2/4/5/7 或未知）按不旋转处理。
fn rotate_focus_rect(
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    orientation: Option<u16>,
    img_w: f64,
    img_h: f64,
) -> (f64, f64, f64, f64) {
    match orientation {
        Some(3) => (img_w - x - w, img_h - y - h, w, h),
        Some(6) => (img_h - y - h, x, h, w),
        Some(8) => (y, img_w - x - w, h, w),
        _ => (x, y, w, h),
    }
}

/// 对焦点像素值 → 归一化 FocusPoint（相对 orientation 修正后的显示方向）。
/// 统一以「左上角 + 宽高」矩形表达旋转，再按 shape 还原语义：
/// Point 取旋转后点坐标；Circle 由旋转后外接矩还原圆心 + 直径（圆旋转后不变形）；
/// Rectangle 直接用旋转后左上角 + 交换后的宽高。
fn normalize_focus(
    shape: FocusShape,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    orientation: Option<u16>,
    img_w: f64,
    img_h: f64,
) -> FocusPoint {
    let (rect_x, rect_y, rect_w, rect_h) = match shape {
        FocusShape::Point => (x, y, 0.0, 0.0),
        // 圆转外接矩参与旋转：圆心 (x,y)、直径 d
        FocusShape::Circle => (x - w / 2.0, y - h / 2.0, w, h),
        FocusShape::Rectangle => (x, y, w, h),
    };
    let (rx, ry, rw, rh) =
        rotate_focus_rect(rect_x, rect_y, rect_w, rect_h, orientation, img_w, img_h);
    // 显示尺寸：90°/270° 旋转后宽高互换
    let (dw, dh) = match orientation {
        Some(6) | Some(8) => (img_h, img_w),
        _ => (img_w, img_h),
    };
    if dw <= 0.0 || dh <= 0.0 {
        return FocusPoint::point(0.0, 0.0);
    }
    match shape {
        FocusShape::Point => FocusPoint::point((rx / dw) as f32, (ry / dh) as f32),
        FocusShape::Circle => FocusPoint::circle(
            ((rx + rw / 2.0) / dw) as f32,
            ((ry + rh / 2.0) / dh) as f32,
            (rw / dw) as f32,
        ),
        FocusShape::Rectangle => FocusPoint::rectangle(
            (rx / dw) as f32,
            (ry / dh) as f32,
            (rw / dw) as f32,
            (rh / dh) as f32,
        ),
    }
}

// ============================================================================
// FlashRaw 后端（回退）：零像素解码读取 RAW 容器头基础 EXIF（exiftool 不可用时）。
// 仅 RAW 有数据，常规图无后端；厂商私有对焦点依赖 exiftool 主后端。
// ============================================================================

pub struct FlashRawProvider;

impl ExifProvider for FlashRawProvider {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn extract(&self, path: &Path, format: &ImageFormat) -> Result<ExifMetadata, ExifError> {
        match format {
            ImageFormat::Raw(_) => extract_exif_raw(path),
            _ => Err(ExifError::Provider(format!(
                "FlashRaw 后端不支持常规图 {}（exiftool 不可用）",
                path.display()
            ))),
        }
    }
}

/// 从 RAW 文件读取基础 EXIF（FlashRaw 回退后端：mmap 仅解析容器头，不解像素）。
fn extract_exif_raw(path: &Path) -> Result<ExifMetadata, ExifError> {
    let raw = flashraw::FlashRaw::open_path(path).map_err(|e| ExifError::Raw(e.to_string()))?;
    Ok(flashraw_meta_to_exif(raw.metadata(), path))
}

/// 将 FlashRaw 规范化的 ISO-8601 时间（`YYYY-MM-DDTHH:MM:SS[...]`）对齐为 EXIF 标准格式
/// `YYYY:MM:DD HH:MM:SS`，确保与 ExifTool 输出及下游按日期拆分逻辑一致。
fn normalize_capture_time(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() < 19 || s.starts_with("0000") {
        return None;
    }
    let head = &s[..19];
    let bytes = head.as_bytes();
    if (bytes[4] == b'-' || bytes[4] == b':')
        && (bytes[7] == b'-' || bytes[7] == b':')
        && (bytes[10] == b'T' || bytes[10] == b't' || bytes[10] == b' ')
        && bytes[13] == b':'
        && bytes[16] == b':'
    {
        return Some(format!(
            "{}:{}:{} {}",
            &head[0..4],
            &head[5..7],
            &head[8..10],
            &head[11..19]
        ));
    }
    Some(s.to_string())
}

/// 从 `flashraw::RawMetadata` 转为 `ExifMetadata`（纯映射，便于单测验证）。
///
/// GPS 与 `exif_json_to_meta` 同构：FlashRaw 直接给十进制度，存作 `(deg, 0.0, 0.0)`
/// 供 `CaptureMeta::enrich_with_exif`（`photo_domain::dms_to_decimal`）统一还原。
fn flashraw_meta_to_exif(m: &flashraw::RawMetadata, path: &Path) -> ExifMetadata {
    let non_empty = |s: &str| {
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_string())
    };
    let mut meta = ExifMetadata::default();
    meta.camera.make = non_empty(&m.make).or_else(|| non_empty(&m.canonical_make));
    meta.camera.model = non_empty(&m.model).or_else(|| non_empty(&m.canonical_model));
    meta.camera.lens = m.lens.model.as_deref().and_then(non_empty);
    meta.date_time_original = m.capture_time.as_deref().and_then(normalize_capture_time);
    meta.shooting.exposure_time = m
        .exposure
        .exposure_time
        .map(format_shutter)
        .filter(|s| !s.is_empty());
    meta.shooting.f_number = m
        .exposure
        .f_number
        .filter(|&v| v > 0.0)
        .map(|v| format!("{v}"));
    meta.shooting.iso = m.exposure.iso;
    meta.shooting.focal_length = m
        .exposure
        .focal_length
        .filter(|&v| v > 0.0)
        .map(|v| format!("{v:.1} mm"));
    meta.shooting.exposure_compensation = m.exposure.exposure_bias.map(|v| format!("{v}"));
    meta.image_width = (m.width > 0).then_some(m.width);
    meta.image_height = (m.height > 0).then_some(m.height);
    meta.orientation = Some(m.orientation.exif() as u16);
    if let Some(gps) = &m.gps {
        if let Some(lat) = gps.latitude {
            meta.gps.latitude = Some((lat, 0.0, 0.0));
        }
        if let Some(lon) = gps.longitude {
            meta.gps.longitude = Some((lon, 0.0, 0.0));
        }
        meta.gps.altitude = gps.altitude;
    }
    if let Ok(fs) = std::fs::metadata(path) {
        meta.file_size = Some(fs.len());
    }
    meta
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// 创建一个包含基本 EXIF 的测试 JPEG 文件
    /// 使用 image crate 写一个简单图片，然后附加 EXIF 头
    fn create_test_jpeg_with_exif(dir: &TempDir, name: &str) -> std::path::PathBuf {
        let path = dir.path().join(name);
        // 使用 image crate 生成 160x120 的 JPEG
        let img = image::RgbImage::new(160, 120);
        img.save(&path).unwrap();
        path
    }

    #[test]
    fn test_flashraw_provider_rejects_regular_images() {
        // 无 exiftool 环境（测试/CI）：FlashRaw 后端不支持常规图。
        // 直接构造 FlashRawProvider 验证，避免触发全局 provider 启动真实 exiftool。
        let dir = TempDir::new().unwrap();
        let path = create_test_jpeg_with_exif(&dir, "test.jpg");
        let provider = FlashRawProvider;
        match provider.extract(&path, &ImageFormat::Jpeg) {
            Err(ExifError::Provider(_)) => {}
            other => panic!("expected Provider error, got {other:?}"),
        }
    }

    #[test]
    fn test_extract_exif_nonexistent_file() {
        let path = std::path::Path::new("/nonexistent/photo.jpg");
        let result = extract_exif(path, &ImageFormat::Jpeg);
        assert!(result.is_err());
    }

    #[test]
    fn test_default_exif_metadata_is_empty() {
        let meta = ExifMetadata::default();
        assert!(meta.camera.make.is_none());
        assert!(meta.camera.model.is_none());
        assert!(meta.shooting.iso.is_none());
        assert!(meta.image_width.is_none());
        assert!(meta.image_height.is_none());
        assert!(meta.file_size.is_none());
    }

    #[test]
    fn test_extract_exif_raw_handles_nonexistent() {
        let path = std::path::Path::new("/nonexistent/photo.nef");
        let result = extract_exif(path, &ImageFormat::Raw("NEF".into()));
        // RAW 文件不存在：可能是 IO 错误或 Raw 错误
        assert!(result.is_err());
    }

    #[test]
    fn test_focus_from_exif_json_panasonic_and_nikon() {
        // Panasonic：AFPointPosition（中心 0–1）+ AFAreaSize
        let pan = serde_json::json!({
            "AFPointPosition": "0.5 0.5",
            "AFAreaSize": "0.1 0.15",
        });
        let fp = focus_from_exif_json(&pan).expect("Panasonic 应有对焦点");
        assert_eq!(fp.shape, FocusShape::Rectangle);
        assert!((fp.x - 0.45).abs() < 1e-4);
        assert!((fp.y - 0.425).abs() < 1e-4);
        assert!((fp.width - 0.1).abs() < 1e-4);
        assert!((fp.height - 0.15).abs() < 1e-4);

        // Nikon：AFImageWidth + AFAreaX/YPosition（AF 图像坐标系）
        let nikon = serde_json::json!({
            "AFImageWidth": 8256,
            "AFImageHeight": 5504,
            "AFAreaXPosition": 5423,
            "AFAreaYPosition": 4127,
            "AFAreaWidth": 807,
            "AFAreaHeight": 857,
        });
        let fp = focus_from_exif_json(&nikon).expect("Nikon 应有对焦点");
        assert_eq!(fp.shape, FocusShape::Rectangle);
        assert!((fp.x - (5423.0 / 8256.0 - 807.0 / 8256.0 / 2.0) as f32).abs() < 1e-4);
        assert!((fp.width - (807.0 / 8256.0) as f32).abs() < 1e-4);

        // JPEG SubjectArea 字符串（像素 + 尺寸 + orientation）
        let jpeg = serde_json::json!({
            "SubjectArea": "100 50 200 100",
            "ImageWidth": 400,
            "ImageHeight": 200,
            "Orientation": 6,
        });
        let fp = focus_from_exif_json(&jpeg).expect("JPEG SubjectArea 应有对焦点");
        // orientation 6（90° CW）矩形旋转后左上角 (H-y-h, x, h, w) = (50, 100, 100, 200)
        // 显示 200×400 → (0.25, 0.25, 0.5, 0.5)
        assert!((fp.x - 0.25).abs() < 1e-4);
        assert!((fp.y - 0.25).abs() < 1e-4);

        // 无任何对焦数据 → None
        assert!(focus_from_exif_json(&serde_json::json!({})).is_none());
    }

    #[test]
    fn test_exif_json_to_meta_basic_fields() {
        let v = serde_json::json!({
            "Make": "NIKON CORPORATION",
            "Model": "NIKON Z 7",
            "ExposureTime": "1/400",
            "FNumber": 7.1,
            "ISO": 400,
            "FocalLength": "500.0 mm",
            "WhiteBalance": "Auto",
            "DateTimeOriginal": "2026:06:19 14:40:12",
            "ImageWidth": 8256,
            "ImageHeight": 5504,
            "Orientation": 1,
            "ColorSpace": "sRGB",
            "GPSLatitude": 39.9,
            "GPSLongitude": -116.4,
        });
        let path = std::path::Path::new("/nonexistent");
        let meta = exif_json_to_meta(&v, path).expect("映射不应失败");
        assert_eq!(meta.camera.make.as_deref(), Some("NIKON CORPORATION"));
        assert_eq!(meta.shooting.exposure_time.as_deref(), Some("1/400"));
        assert_eq!(meta.shooting.f_number.as_deref(), Some("7.1"));
        assert_eq!(meta.shooting.iso, Some(400));
        assert_eq!(meta.image_width, Some(8256));
        assert_eq!(meta.orientation, Some(1));
        assert_eq!(meta.gps.latitude, Some((39.9, 0.0, 0.0)));
        assert_eq!(meta.gps.longitude, Some((-116.4, 0.0, 0.0)));
    }

    // ── 对焦点解析（SubjectArea 字符串）──────────────────────────

    #[test]
    fn test_subject_area_str_point_circle_rectangle() {
        // 2 个数 = 点
        let (shape, x, y, w, h) = subject_area_str("100 200").unwrap();
        assert_eq!(shape, FocusShape::Point);
        assert_eq!((x, y, w, h), (100.0, 200.0, 0.0, 0.0));

        // 3 个数 = 圆（圆心 + 直径）
        let (shape, x, y, w, h) = subject_area_str("100 200 50").unwrap();
        assert_eq!(shape, FocusShape::Circle);
        assert_eq!((x, y, w, h), (100.0, 200.0, 50.0, 50.0));

        // 4 个数 = 矩形（左上角 + 宽高）
        let (shape, x, y, w, h) = subject_area_str("100 200 60 40").unwrap();
        assert_eq!(shape, FocusShape::Rectangle);
        assert_eq!((x, y, w, h), (100.0, 200.0, 60.0, 40.0));

        // 空/不足 → None
        assert!(subject_area_str("").is_none());
        assert!(subject_area_str("100").is_none());
    }

    #[test]
    fn test_normalize_focus_orientation_identity() {
        // 无旋转：点 (100, 50) 在 400×200 图上 → (0.25, 0.25)
        let p = normalize_focus(FocusShape::Point, 100.0, 50.0, 0.0, 0.0, None, 400.0, 200.0);
        assert_eq!(p, FocusPoint::point(0.25, 0.25));

        // 矩形：左上角 (100, 50) 宽 200 高 100 → 归一化 (0.25, 0.25, 0.5, 0.5)
        let r = normalize_focus(FocusShape::Rectangle, 100.0, 50.0, 200.0, 100.0, None, 400.0, 200.0);
        assert_eq!(r, FocusPoint::rectangle(0.25, 0.25, 0.5, 0.5));

        // 圆：圆心 (100, 50) 直径 40 → 圆心 (0.25, 0.25) 直径 0.1
        let c = normalize_focus(FocusShape::Circle, 100.0, 50.0, 40.0, 40.0, None, 400.0, 200.0);
        assert_eq!(c, FocusPoint::circle(0.25, 0.25, 0.1));
    }

    #[test]
    fn test_normalize_focus_orientation_rotations() {
        // 180°（orientation 3）：点 (100, 50) 在 400×200 → (300, 150) → (0.75, 0.75)
        let p = normalize_focus(FocusShape::Point, 100.0, 50.0, 0.0, 0.0, Some(3), 400.0, 200.0);
        assert_eq!(p, FocusPoint::point(0.75, 0.75));

        // 90° CW（orientation 6）：点 (100, 50) 在 400×200 → 显示 200×400
        // 旋转后坐标 (H-y, x) = (200-50, 100) = (150, 100) → (0.75, 0.25)
        let p = normalize_focus(FocusShape::Point, 100.0, 50.0, 0.0, 0.0, Some(6), 400.0, 200.0);
        assert_eq!(p, FocusPoint::point(0.75, 0.25));

        // 270° CW（orientation 8）：点 (100, 50) → (y, W-x) = (50, 300) → (0.25, 0.75)
        let p = normalize_focus(FocusShape::Point, 100.0, 50.0, 0.0, 0.0, Some(8), 400.0, 200.0);
        assert_eq!(p, FocusPoint::point(0.25, 0.75));

        // 矩形旋转 90°：左上角 (100, 50) 宽 200 高 100 →
        // 外接矩旋转 (H-y-h, x, h, w) = (200-50-100, 100, 100, 200) = (50, 100, 100, 200)
        // 显示 200×400 → (0.25, 0.25, 0.5, 0.5)
        let r = normalize_focus(FocusShape::Rectangle, 100.0, 50.0, 200.0, 100.0, Some(6), 400.0, 200.0);
        assert_eq!(r, FocusPoint::rectangle(0.25, 0.25, 0.5, 0.5));

        // 圆旋转 90°：圆心 (100, 50) 直径 40 → 旋转后圆心 (H-cy, cx) = (150, 100)
        // 显示 200×400 → (0.75, 0.25)，直径 40/200 = 0.2
        let c = normalize_focus(FocusShape::Circle, 100.0, 50.0, 40.0, 40.0, Some(6), 400.0, 200.0);
        assert_eq!(c, FocusPoint::circle(0.75, 0.25, 0.2));
    }

    // ── FlashRaw 回退元数据映射 ─────────────────────────────────────────

    #[test]
    fn test_flashraw_meta_to_exif_maps_fields_and_normalizes_time() {
        let mut raw = flashraw::RawMetadata::new("Panasonic", "DC-S1RM2");
        raw.lens.model = Some("LUMIX S 100-500/F5-7.1".into());
        raw.exposure.iso = Some(6400);
        raw.exposure.exposure_time = Some(0.001);
        raw.exposure.f_number = Some(7.1);
        raw.exposure.focal_length = Some(500.0);
        raw.exposure.exposure_bias = Some(0.33);
        raw.capture_time = Some("2026-12-06T09:15:30+08:00".into());
        raw.width = 8144;
        raw.height = 5424;
        raw.orientation = flashraw::Orientation::Rotate90;
        let mut gps = flashraw::GpsInfo::default();
        gps.latitude = Some(32.06);
        gps.longitude = Some(118.79);
        gps.altitude = Some(12.5);
        raw.gps = Some(gps);

        let meta = flashraw_meta_to_exif(&raw, std::path::Path::new("/nonexistent.rw2"));
        assert_eq!(meta.camera.make.as_deref(), Some("Panasonic"));
        assert_eq!(meta.camera.model.as_deref(), Some("DC-S1RM2"));
        assert_eq!(meta.camera.lens.as_deref(), Some("LUMIX S 100-500/F5-7.1"));
        assert_eq!(meta.date_time_original.as_deref(), Some("2026:12:06 09:15:30"));
        assert_eq!(meta.shooting.exposure_time.as_deref(), Some("1/1000"));
        assert_eq!(meta.shooting.f_number.as_deref(), Some("7.1"));
        assert_eq!(meta.shooting.iso, Some(6400));
        assert_eq!(meta.shooting.focal_length.as_deref(), Some("500.0 mm"));
        assert_eq!(meta.shooting.exposure_compensation.as_deref(), Some("0.33"));
        assert_eq!(meta.image_width, Some(8144));
        assert_eq!(meta.image_height, Some(5424));
        assert_eq!(meta.orientation, Some(6));
        assert_eq!(meta.gps.latitude, Some((32.06, 0.0, 0.0)));
        assert_eq!(meta.gps.longitude, Some((118.79, 0.0, 0.0)));
        assert_eq!(meta.gps.altitude, Some(12.5));
        assert!(normalize_capture_time("0000:00:00 00:00:00").is_none());
    }

    /// 构造带 ExifIFD `DateTimeOriginal` 的最小合法 TIFF 块（大端/小端均可测）。
    fn build_minimal_tiff_with_date(date_ascii: &str, tag: u16, big_endian: bool) -> Vec<u8> {
        let mut tiff = Vec::new();
        let push_u16 = |b: &mut Vec<u8>, v: u16| {
            if big_endian {
                b.extend_from_slice(&v.to_be_bytes());
            } else {
                b.extend_from_slice(&v.to_le_bytes());
            }
        };
        let push_u32 = |b: &mut Vec<u8>, v: u32| {
            if big_endian {
                b.extend_from_slice(&v.to_be_bytes());
            } else {
                b.extend_from_slice(&v.to_le_bytes());
            }
        };
        // Header (8B): byte order + 0x002A + IFD0 offset (8)
        tiff.extend_from_slice(if big_endian { b"MM" } else { b"II" });
        push_u16(&mut tiff, 0x002A);
        push_u32(&mut tiff, 8);
        // IFD0 at 8 (18B): 1 entry (ExifIFDPointer -> 26) + next IFD = 0
        push_u16(&mut tiff, 1);
        push_u16(&mut tiff, 0x8769);
        push_u16(&mut tiff, 4); // LONG
        push_u32(&mut tiff, 1);
        push_u32(&mut tiff, 26);
        push_u32(&mut tiff, 0);
        // ExifIFD at 26 (18B): 1 entry (tag -> ASCII at 44) + next IFD = 0
        let mut date_bytes = date_ascii.as_bytes().to_vec();
        date_bytes.push(0);
        push_u16(&mut tiff, 1);
        push_u16(&mut tiff, tag);
        push_u16(&mut tiff, 2); // ASCII
        push_u32(&mut tiff, date_bytes.len() as u32);
        push_u32(&mut tiff, 44);
        push_u32(&mut tiff, 0);
        // ASCII payload at 44
        tiff.extend_from_slice(&date_bytes);
        tiff
    }

    #[test]
    fn test_read_capture_date_fast_jpeg_exif_and_mtime_fallback() {
        let dir = TempDir::new().unwrap();
        // 1) JPEG APP1 EXIF DateTimeOriginal（小端）
        let tiff = build_minimal_tiff_with_date("2026:05:12 07:15:30", 0x9003, false);
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        let seg_len = (2 + 6 + tiff.len()) as u16;
        jpeg.extend_from_slice(&seg_len.to_be_bytes());
        jpeg.extend_from_slice(b"Exif\0\0");
        jpeg.extend_from_slice(&tiff);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);

        let jpg_path = dir.path().join("with_exif.jpg");
        std::fs::write(&jpg_path, &jpeg).unwrap();
        let parsed = read_capture_date_fast(&jpg_path, &ImageFormat::Jpeg).unwrap();
        assert_eq!(parsed.date_time, "2026:05:12 07:15:30");
        assert_eq!(parsed.date_ymd, "2026-05-12");
        assert_eq!(parsed.source, CaptureDateSource::ExifOriginal);

        // 2) TIFF-based RAW（大端 CreateDate 0x9004）
        let raw_tiff = build_minimal_tiff_with_date("2025:11:03 16:40:00", 0x9004, true);
        let raw_path = dir.path().join("bird.nef");
        std::fs::write(&raw_path, &raw_tiff).unwrap();
        let parsed_raw =
            read_capture_date_fast(&raw_path, &ImageFormat::Raw("NEF".into())).unwrap();
        assert_eq!(parsed_raw.date_ymd, "2025-11-03");
        assert_eq!(parsed_raw.source, CaptureDateSource::CreateDate);

        // 3) 无 EXIF JPEG → 自动回退文件 mtime
        let plain = dir.path().join("no_exif.jpg");
        std::fs::write(&plain, b"\xFF\xD8\xFF\xD9").unwrap();
        let fallback = read_capture_date_fast(&plain, &ImageFormat::Jpeg).unwrap();
        assert_eq!(fallback.source, CaptureDateSource::FileMtime);
        assert_eq!(fallback.date_ymd.len(), 10);

        // 4) exiftool JSON 回退 CreateDate / MediaCreateDate
        let v = serde_json::json!({ "MediaCreateDate": "2026:09:01 12:00:00" });
        let meta = exif_json_to_meta(&v, &plain).unwrap();
        assert_eq!(meta.date_time_original.as_deref(), Some("2026:09:01 12:00:00"));
    }

    #[test]
    fn test_fast_exif_parsers_never_panic_on_corrupted_or_truncated_inputs() {
        let dir = TempDir::new().unwrap();
        // 1) 空字节、极短字节、非 0xFF 畸形 JPEG、seg_len=0/1/超大截断
        let malformed_jpegs: &[&[u8]] = &[
            b"",
            b"\xFF",
            b"\xFF\xD8",
            b"\xFF\xD8\x00\x01\x02\x03\x04\x05",
            b"\xFF\xD8\xFF\xE1\x00\x00Exif\0\0",
            b"\xFF\xD8\xFF\xE1\x00\x01",
            b"\xFF\xD8\xFF\xE1\xFF\xFFExif\0\0II\x2A\x00",
            b"\xFF\xD8\xFF\xFF\xFF\xFF",
        ];
        for bytes in malformed_jpegs {
            assert!(parse_exif_date_from_jpeg(bytes).is_none());
        }

        // 2) 畸形 TIFF：极大 IFD0 偏移 / u32::MAX ASCII 偏移 / 超大 count / 全零日期
        let mut overflow_tiff = Vec::new();
        overflow_tiff.extend_from_slice(b"II\x2A\x00");
        overflow_tiff.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_exif_date_from_tiff(&overflow_tiff).is_none());

        let mut bad_ascii_off = build_minimal_tiff_with_date("2026:05:12 07:15:30", 0x9003, false);
        // 把 ExifIFD 第 1 项的值偏移覆写为 u32::MAX，触发 checked_add 防溢出
        bad_ascii_off[26 + 2 + 8..26 + 2 + 12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_exif_date_from_tiff(&bad_ascii_off).is_none());

        let zero_date_tiff = build_minimal_tiff_with_date("0000:00:00 00:00:00", 0x9003, false);
        assert!(parse_exif_date_from_tiff(&zero_date_tiff).is_none());

        // 3) 损坏文件通过 read_capture_date_fast 也不 panic，并安全回退 FileMtime
        let bad_file = dir.path().join("corrupt.jpg");
        std::fs::write(&bad_file, b"\xFF\xD8\xFF\xE1\xFF\xFFExif\0\0II\x2A\x00\xFF\xFF\xFF\xFF").unwrap();
        let fallback = read_capture_date_fast(&bad_file, &ImageFormat::Jpeg).unwrap();
        assert_eq!(fallback.source, CaptureDateSource::FileMtime);
    }

    #[test]
    fn test_find_bundled_exiftool_portable_and_appdir_fhs() {
        let dir = TempDir::new().unwrap();
        // 1. 便携布局：exe 同级 exiftool/
        let portable_exif = dir.path().join("portable").join("exiftool");
        std::fs::create_dir_all(&portable_exif).unwrap();
        let portable_exe = dir.path().join("portable").join("ftpt");
        assert_eq!(
            ExifToolProvider::find_bundled_near_exe(&portable_exe),
            Some(portable_exif)
        );

        // 2. AppImage / FHS 布局：usr/bin/ftpt → usr/share/ftpt/exiftool/
        let appdir = dir.path().join("appdir");
        let bin_dir = appdir.join("usr").join("bin");
        let share_exif = appdir.join("usr").join("share").join("ftpt").join("exiftool");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&share_exif).unwrap();
        let appdir_exe = bin_dir.join("ftpt");
        assert_eq!(
            ExifToolProvider::find_bundled_near_exe(&appdir_exe),
            Some(share_exif)
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn test_resolve_cmd_from_root_supports_exiftool_dir_linux_subdir_and_file() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("exiftool");
        let linux_dir = root.join("linux");
        std::fs::create_dir_all(&linux_dir).unwrap();
        let script = linux_dir.join("exiftool");
        std::fs::write(&script, "#!/usr/bin/env perl\n").unwrap();

        // 传入 exiftool/ 目录
        let (prog, args) = ExifToolProvider::resolve_cmd_from_root(&root).unwrap();
        assert_eq!(prog, PathBuf::from("perl"));
        assert_eq!(args, vec![script.to_string_lossy().into_owned()]);

        // 直接传入 exiftool/linux/ 目录也兼容
        let (prog2, args2) = ExifToolProvider::resolve_cmd_from_root(&linux_dir).unwrap();
        assert_eq!(prog2, PathBuf::from("perl"));
        assert_eq!(args2, vec![script.to_string_lossy().into_owned()]);

        // 直接传入脚本文件路径
        let (prog3, args3) = ExifToolProvider::resolve_cmd_from_root(&script).unwrap();
        assert_eq!(prog3, script);
        assert!(args3.is_empty());
    }
}
