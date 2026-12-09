use std::collections::HashSet;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use thiserror::Error;

use crate::adjustments::Rgb16Image;
use photo_domain::{ImageFormat, SourceFile};

use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Error, Debug)]
pub enum ThumbnailError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Image decode/encode error: {0}")]
    Image(#[from] image::ImageError),
    #[error("RAW extraction error: {0}")]
    Raw(String),
    /// 源文件为空（0 字节）。单独一个变体，是为了让调用方给出「文件是空的」这种
    /// 可行动的提示——避免空壳文件进入 RAW / 常规图解码器产生难懂的底层 I/O 或格式错误。
    #[error("源文件为空（0 字节），可能是复制或传输中断")]
    EmptyFile,
    #[error("Cancelled")]
    Cancelled,
}
/// 缩略图缓存管理器
#[derive(Clone)]
pub struct ThumbnailCache {
    cache_dir: PathBuf,
}

/// 集中式缩略图缓存默认容量上限（2 GiB），由后台 LRU 自动修剪维持。
pub const DEFAULT_THUMB_CACHE_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// 集中式缩略图缓存默认过期天数（30 天）。
pub const DEFAULT_THUMB_CACHE_MAX_AGE_DAYS: u64 = 30;

/// 缩略图缓存目录裁剪统计。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PruneStats {
    pub removed_files: usize,
    pub freed_bytes: u64,
}

/// 将导入审阅阶段已生成的缩略图（或母版）从 `src_cache` 衔接至目标目录 `dst_cache`（`.pt/thumbs`）：
/// - 目标键已存在、源缓存不存在或源缓存为空（0 字节）时返回 `Ok(false)`，绝不提前创建目标目录；
/// - 优先同卷硬链接（零拷贝），跨卷回退读取后原子落盘，避免导入后打开目标目录二次全量解码。
pub fn carry_over_cached_thumb(
    src_cache: &ThumbnailCache,
    dst_cache: &ThumbnailCache,
    src: &SourceFile,
    dst: &SourceFile,
    size: u32,
    variant: &str,
) -> std::io::Result<bool> {
    let src_path = src_cache.expected_path(src, size, variant);
    let Ok(meta) = std::fs::metadata(&src_path) else {
        return Ok(false);
    };
    if !meta.is_file() || meta.len() == 0 {
        return Ok(false);
    }
    let dst_path = dst_cache.expected_path(dst, size, variant);
    if dst_path.exists() {
        return Ok(false);
    }
    if let Some(parent) = dst_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::hard_link(&src_path, &dst_path).is_ok() {
        return Ok(true);
    }
    let bytes = std::fs::read(&src_path)?;
    if bytes.is_empty() {
        return Ok(false);
    }
    write_cache_atomic(&dst_path, &bytes)?;
    Ok(true)
}

/// 判断文件名是否为本模块写入的缩略图缓存文件（非隐藏 `.jpg`）。
fn is_managed_cache_jpg(name: &str) -> bool {
    !name.starts_with('.') && name.ends_with(".jpg")
}

/// 判断文件名是否为 `write_cache_atomic` 残留的临时缓存文件（`.<key>.jpg.<pid>.<seq>.tmp`）。
fn is_managed_cache_tmp(name: &str) -> bool {
    name.starts_with('.') && name.ends_with(".tmp") && name.contains(".jpg.")
}

/// 按过期天数与总容量上限安全修剪缓存目录（用于 `config_dir/import-thumbs` 防无限膨胀）：
/// - **严格白名单**：仅处理非隐藏 `.jpg` 缓存文件及缓存写入残留 `.tmp`，绝不触碰 `data.db`/`config.toml` 等其他文件；
/// 1. 超过 `max_age_days` 的 `.jpg` 缓存（以及超龄 1 小时的缓存 `.tmp`）先清理；
/// 2. 剩余 `.jpg` 缓存按 `mtime` 从旧到新删除，直到总字节数 `<= max_bytes`。
pub fn prune_cache_dir(
    dir: &Path,
    max_bytes: u64,
    max_age_days: u64,
) -> std::io::Result<PruneStats> {
    if !dir.is_dir() {
        return Ok(PruneStats::default());
    }
    let now = std::time::SystemTime::now();
    let max_age = std::time::Duration::from_secs(max_age_days.saturating_mul(86_400));
    let tmp_stale_age = std::time::Duration::from_secs(3600);
    let mut stats = PruneStats::default();
    let mut kept: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total_bytes = 0u64;

    for entry in std::fs::read_dir(dir)?.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let is_jpg = is_managed_cache_jpg(name);
        let is_tmp = is_managed_cache_tmp(name);
        if !is_jpg && !is_tmp {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let size = meta.len();
        let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        let age = now.duration_since(mtime).unwrap_or_default();
        let expired = (is_tmp && age > tmp_stale_age) || (is_jpg && max_age_days > 0 && age > max_age);
        if expired {
            if std::fs::remove_file(&path).is_ok() {
                stats.removed_files += 1;
                stats.freed_bytes = stats.freed_bytes.saturating_add(size);
            }
            continue;
        }
        if is_jpg {
            total_bytes = total_bytes.saturating_add(size);
            kept.push((path, size, mtime));
        }
    }

    if total_bytes > max_bytes {
        kept.sort_by_key(|(_, _, mtime)| *mtime);
        for (path, size, _) in kept {
            if total_bytes <= max_bytes {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total_bytes = total_bytes.saturating_sub(size);
                stats.removed_files += 1;
                stats.freed_bytes = stats.freed_bytes.saturating_add(size);
            }
        }
    }

    Ok(stats)
}

/// 原子写缓存文件：先写同目录唯一临时文件再 rename 覆盖，避免并发读方
/// （enrich 预生成线程 / ptimg 请求线程）读到只写了一半的 JPEG。
fn write_cache_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("cache");
    let tmp = path.with_file_name(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&tmp, bytes)?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// 0 字节早判：空文件不进解码器。`known_size` 由调用方传入（`SourceFile.file_size`），
/// `None` 时现场 stat（顺带把「文件不存在」变成清晰的 IO 错误）。
/// 返回前打 WARN 而不是 ERROR：文件为空是数据问题（可定位、可清理），不是程序故障。
fn ensure_non_empty(path: &Path, known_size: Option<u64>) -> Result<(), ThumbnailError> {
    let size = match known_size {
        Some(size) => size,
        None => std::fs::metadata(path)?.len(),
    };
    if size == 0 {
        tracing::warn!("源文件为空（0 字节），跳过解码: {}", path.display());
        return Err(ThumbnailError::EmptyFile);
    }
    Ok(())
}

/// 跨平台、跨 Rust 版本 100% 确定性的 FNV-1a 128-bit 折叠哈希器（零外部依赖）。
/// 用于生成磁盘缩略图缓存键，替代不保证跨 rustc 版本稳定的 `DefaultHasher`。
struct StableHasher(u128);

impl StableHasher {
    const OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

    fn new() -> Self {
        Self(Self::OFFSET_BASIS)
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u128::from(b);
            self.0 = self.0.wrapping_mul(Self::PRIME);
        }
    }

    fn write_u8(&mut self, v: u8) {
        self.write_bytes(&[v]);
    }

    fn write_u32(&mut self, v: u32) {
        self.write_bytes(&v.to_le_bytes());
    }

    fn write_u64(&mut self, v: u64) {
        self.write_bytes(&v.to_le_bytes());
    }

    fn write_str(&mut self, s: &str) {
        // 写入长度前缀防止相邻字符串边界拼接碰撞（如 "ab"+"c" vs "a"+"bc"）
        self.write_u64(s.len() as u64);
        self.write_bytes(s.as_bytes());
    }

    fn finish64(self) -> u64 {
        ((self.0 >> 64) as u64) ^ (self.0 as u64)
    }
}

impl ThumbnailCache {
    /// 创建缓存管理器（立即确保缓存目录存在）
    pub fn new(cache_dir: PathBuf) -> Self {
        std::fs::create_dir_all(&cache_dir).ok();
        Self { cache_dir }
    }

    /// 惰性创建缓存管理器（不提前建目录，仅在实际落盘写入或衔接时创建，避免全失败留空 `.pt/thumbs`）
    pub fn lazy(cache_dir: PathBuf) -> Self {
        Self { cache_dir }
    }

    /// 获取缓存目录路径
    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// 纯路径拼接（0 syscall）：返回指定源文件/尺寸/变体的预期缓存路径。
    pub fn expected_path(&self, source: &SourceFile, size: u32, variant: &str) -> PathBuf {
        self.cache_dir.join(self.cache_key(source, size, variant))
    }

    /// 根据已算好的缓存键拼出完整路径（0 syscall）。
    pub fn path_for_key(&self, key: &str) -> PathBuf {
        self.cache_dir.join(key)
    }

    /// 单次 `read_dir` 扫描缓存目录内已落盘的正常 `.jpg` 缓存键（忽略隐藏文件与 `.tmp` 临时文件）。
    pub fn scan_existing_keys(&self) -> HashSet<String> {
        let mut keys = HashSet::new();
        let Ok(entries) = std::fs::read_dir(&self.cache_dir) else {
            return keys;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !name.starts_with('.') && name.ends_with(".jpg") {
                keys.insert(name.to_owned());
            }
        }
        keys
    }

    /// 网格/胶片带快速缩略图入口：优先命中磁盘缓存；未命中时 RAW 先尝试提取相机内嵌 JPEG
    ///（约数十毫秒）并原子落盘，失败再回退完整母版派生；常规图走标准路径。
    pub fn get_or_generate_fast_thumb(
        &self,
        source: &SourceFile,
        size: u32,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, ThumbnailError> {
        ensure_non_empty(&source.path, source.file_size)?;
        let key = self.cache_key(source, size, "std");
        let cache_path = self.cache_dir.join(&key);
        if cache_path.exists() {
            return Ok(std::fs::read(&cache_path)?);
        }
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(ThumbnailError::Cancelled);
        }
        if matches!(source.format, ImageFormat::Raw(_)) {
            if let Ok(bytes) = decode_raw_embedded_thumb(&source.path, size) {
                write_cache_atomic(&cache_path, &bytes)?;
                return Ok(bytes);
            }
            return self.get_or_generate(source, size, cancel);
        }
        self.get_or_generate(source, size, cancel)
    }

    /// 获取或生成缩略图，返回 JPEG 字节。
    /// `cancel` 为合作式取消令牌：Some 时每次慢操作前检查，已取消则返回 `Cancelled` 错误。
    ///
    /// RAW 走「派生缩略图优先命中 → 母版兜底派生」：std@size 键可能已是快路径内嵌图或
    /// 历史派生写好的小文件（~40KB），命中即返回，跳过 6MB 母版 IO；
    /// 未命中才读母版（half_size 完整解码，按 `u32::MAX` 键落盘）并 DCT 派生落盘。
    /// 同一文件不再按尺寸重复完整解码。
    pub fn get_or_generate(
        &self,
        source: &SourceFile,
        size: u32,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, ThumbnailError> {
        ensure_non_empty(&source.path, source.file_size)?;
        // RAW：派生缩略图先查（440px ~40KB vs 母版 6-20MB）——滚动网格命中即返回，
        // 不再每次读母版。内嵌图与母版派生共用 std@size 键（见 get_or_generate_fast_thumb）
        if matches!(source.format, ImageFormat::Raw(_)) {
            if size != u32::MAX {
                let thumb_key = self.cache_key(source, size, "std");
                let thumb_path = self.cache_dir.join(&thumb_key);
                if thumb_path.exists() {
                    return Ok(std::fs::read(&thumb_path)?);
                }
            }
            // 读母版前检查取消（跳过 6MB IO）
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err(ThumbnailError::Cancelled);
            }
            let master_key = self.cache_key(source, u32::MAX, "std");
            let master_path = self.cache_dir.join(&master_key);
            let master: Vec<u8> = if master_path.exists() {
                std::fs::read(&master_path)?
            } else {
                let bytes = decode_raw_impl(&source.path, u32::MAX, cancel)?;
                write_cache_atomic(&master_path, &bytes)?;
                bytes
            };
            if size == u32::MAX {
                return Ok(master);
            }
            // 派生前检查取消（跳过 DCT）
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err(ThumbnailError::Cancelled);
            }
            // 派生缩略图落盘（440px JPEG ~40KB）：命中即读小文件，无需重新派生
            let thumb_key = self.cache_key(source, size, "std");
            let thumb_path = self.cache_dir.join(&thumb_key);
            let bytes = resize_jpeg(&master, size)?;
            write_cache_atomic(&thumb_path, &bytes)?;
            return Ok(bytes);
        }

        // 常规图：按 size 独立缓存（JPEG DCT 缩放本就快，源文件小）
        // 读缓存前检查取消（跳过 IO）
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(ThumbnailError::Cancelled);
        }
        let cache_key = self.cache_key(source, size, "std");
        let cache_path = self.cache_dir.join(&cache_key);

        if cache_path.exists() {
            return Ok(std::fs::read(&cache_path)?);
        }

        let thumb_bytes = self.generate_image_thumbnail(&source.path, size, cancel)?;
        write_cache_atomic(&cache_path, &thumb_bytes)?;
        Ok(thumb_bytes)
    }

    /// RAW 全尺寸母版（1:1 像素级查看）：AHD 全尺寸解码，独立于 half_size 母版缓存。
    /// 惰性生成（仅在 1:1 查看过才落盘），键带 `full` 变体与 half_size 母版分离。
    pub fn get_or_generate_full(
        &self,
        source: &SourceFile,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, ThumbnailError> {
        let cache_key = self.cache_key(source, u32::MAX, "full");
        let cache_path = self.cache_dir.join(&cache_key);

        if cache_path.exists() {
            return Ok(std::fs::read(&cache_path)?);
        }
        let bytes = decode_raw_full(&source.path, cancel)?;
        write_cache_atomic(&cache_path, &bytes)?;
        Ok(bytes)
    }

    /// 缓存键（`{:016x}.jpg`）：供 phash 近重复检测按同键直接读磁盘缓存（零解码）。
    ///
    /// 使用跨平台、跨 Rust 版本 100% 确定性的 FNV-1a 128-bit 折叠哈希替代 `DefaultHasher`
    /// （`DefaultHasher` 不保证跨 rustc 版本输出一致），路径分隔符统一归一化为 `/`。
    pub fn cache_key(&self, source: &SourceFile, size: u32, variant: &str) -> String {
        // 缓存格式版本：哈希算法切换至确定性稳定哈希（v7），旧缓存自动失效
        const CACHE_VERSION: u8 = 7;
        let path_norm = source.path.to_string_lossy().replace('\\', "/");
        let mut h = StableHasher::new();
        h.write_u8(CACHE_VERSION);
        h.write_str(variant);
        h.write_str(&path_norm);
        h.write_u32(size);
        match source.file_size {
            Some(sz) => {
                h.write_u8(1);
                h.write_u64(sz);
            }
            None => h.write_u8(0),
        }
        format!("{:016x}.jpg", h.finish64())
    }

    /// 常规图片格式：JPEG 走 DCT 降采样快路径，其余全解码
    fn generate_image_thumbnail(
        &self,
        path: &Path,
        size: u32,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, ThumbnailError> {
        // 进入解码前检查取消：排队/被标记的任务立即放弃，不占线程
        //（DCT 解码不可中断，只能在此检查点省时间）
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(ThumbnailError::Cancelled);
        }
        let ext = path.extension().and_then(|e| e.to_str()).map(|e| e.to_lowercase());

        if matches!(ext.as_deref(), Some("jpg" | "jpeg")) {
            let fast = read_file_reusable(path, |raw| decode_jpeg_fast_scaled(raw, size));
            if let Ok(Ok(bytes)) = fast {
                return Ok(bytes);
            }
        }

        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(ThumbnailError::Cancelled);
        }
        let rgb = image::open(path)?.to_rgb8();
        let quality = jpeg_quality_for(size);
        let out = if size == u32::MAX {
            rgb
        } else {
            resize_rgb8(rgb, size)
        };
        encode_rgb8_jpeg(&out, quality)
    }
}



/// RAW 16-bit 解码档位（供调整母版与全尺寸导出共用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawDecodeProfile {
    /// 预览 / 调整母版：2×2 HalfSize 合并（快 ~7×，分辨率减半）
    Preview,
    /// 全尺寸高质量：自动按传感器选择最佳去马赛克（Bayer→AHD，X-Trans→EdgeAware）
    Quality,
}

/// 从 RAW 解码用于预览的图像，返回 JPEG 字节，长边缩放到 `max_size` 以内（`u32::MAX` 表示不缩放）。
/// 在 worker 线程中调用。
///
/// 策略：内嵌 JPEG 足够大（长边 ≥ 2048，如部分全尺寸内嵌预览）时直接使用（快，
/// 且颜色即相机机内口径）；较小内嵌走 FlashRaw `HalfSize` + `Tone::Standard` + 相机白平衡完整解码。
pub fn decode_raw_preview(path: &Path, max_size: u32) -> Result<Vec<u8>, ThumbnailError> {
    decode_raw_impl(path, max_size, None)
}

/// RAW 16-bit 母版解码（HalfSize + 16-bit sRGB + `Tone::Standard` + 相机白平衡，ADR 0007）。
/// 返回 RGB16 缓冲，供参数化调整：**参数变更只重算像素变换，不重复解码**——
/// 16-bit 母版是 slider 拖动实时性的前提。在 worker 线程中调用。
/// 不落磁盘（内存缓冲，随焦点图淘汰，见性能预算 ≤40MB/张）。
pub fn decode_raw_preview16(
    path: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<Rgb16Image, ThumbnailError> {
    decode_raw16(path, RawDecodeProfile::Preview, cancel)
}

/// 按指定档位解码 RAW 为 16-bit RGB 缓冲（sRGB + `Tone::Standard` + 相机白平衡 + 自动旋正）。
/// 供调整母版（`Preview`）与全尺寸导出（`Quality`）共用。
pub fn decode_raw16(
    path: &Path,
    profile: RawDecodeProfile,
    cancel: Option<&AtomicBool>,
) -> Result<Rgb16Image, ThumbnailError> {
    ensure_non_empty(path, None)?;
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(ThumbnailError::Cancelled);
    }
    let raw = flashraw::FlashRaw::open_path(path).map_err(|e| {
        tracing::error!("16-bit RAW 打开失败: {} — {e}", path.display());
        ThumbnailError::Raw(e.to_string())
    })?;
    let frame = raw.decode(flashraw_options_16(profile)).map_err(|e| {
        tracing::error!("16-bit RAW 解码失败: {} — {e}", path.display());
        ThumbnailError::Raw(e.to_string())
    })?;
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(ThumbnailError::Cancelled);
    }
    let width = frame.width();
    let height = frame.height();
    let data = match frame.data {
        flashraw::RawPixelData::U16(v) => v,
        other => {
            return Err(ThumbnailError::Raw(format!(
                "16-bit 解码输出格式异常: {}（期望 U16，实际 {} bytes）",
                path.display(),
                other.byte_len()
            )));
        }
    };
    tracing::info!(
        "16-bit 解码成功: {} ({width}×{height}, {:?}, {:.1}ms)",
        path.display(),
        profile,
        frame.stats.total_ms
    );
    let data_len = data.len();
    Rgb16Image::from_raw(width, height, data).ok_or_else(|| {
        tracing::error!("16-bit 缓冲尺寸不符: {width}×{height} got {data_len}");
        ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "16-bit buffer size mismatch",
        )))
    })
}

/// 内嵌 JPEG 长边达到此值才允许直接当母版（避免把小内嵌放大到预览/全分辨率）。
const EMBEDDED_MASTER_MIN_EDGE: u32 = 2048;

/// RAW 内嵌 JPEG 用于物种识别的最低长边（低于 640px 的缩略图细节不足，回退完整解码）。
const EMBEDDED_RECOGNITION_MIN_EDGE: u32 = 640;

/// 识别专用文件快速解码：按格式分流、应用 EXIF Orientation 旋正，并等比缩放到长边 ≤ `max_side`。
///
/// - `ImageFormat::Other`：非图片格式，返回明确错误；
/// - 0 字节早判：`ensure_non_empty` 返回 `ThumbnailError::EmptyFile`；
/// - `ImageFormat::Jpeg`：复用的线程读缓冲读入内存后走 `decode_bytes_for_recognition`（zune-jpeg / DCT 快路径 + EXIF 旋正）；
/// - `ImageFormat::Raw(_)`：严禁盲调 `image::open`（TIFF-based RAW 会被误解为 160×120 小缩略图）。
///   先提取内嵌 JPEG，长边 ≥ 640 直接走 `decode_bytes_for_recognition`；否则回退 `decode_raw_preview(path, u32::MAX)` 再解码；
/// - 其他常规格式（PNG/WebP/TIFF/BMP/GIF/HEIF）：`ImageReader` 打开并读取/应用 `ImageDecoder::orientation()`，再快速缩放。
pub fn decode_image_for_recognition(
    path: &Path,
    format: &ImageFormat,
    max_side: u32,
) -> Result<image::DynamicImage, ThumbnailError> {
    if format.is_other() {
        return Err(ThumbnailError::Image(image::ImageError::Unsupported(
            image::error::UnsupportedError::from_format_and_kind(
                image::error::ImageFormatHint::Unknown,
                image::error::UnsupportedErrorKind::GenericFeature(
                    "非图片格式不支持识别解码".to_string(),
                ),
            ),
        )));
    }
    ensure_non_empty(path, None)?;
    match format {
        ImageFormat::Jpeg => {
            read_file_reusable(path, |raw| decode_bytes_for_recognition(raw, max_side))?
        }
        ImageFormat::Raw(_) => {
            if let Ok(raw) = flashraw::FlashRaw::open_path(path)
                && let Some((preview, bytes)) = largest_jpeg_preview(&raw)
            {
                let long_edge = embedded_preview_long_edge(preview, bytes);
                if long_edge >= EMBEDDED_RECOGNITION_MIN_EDGE {
                    return decode_bytes_for_recognition(bytes, max_side);
                }
                tracing::debug!(
                    "RAW 内嵌缩略图不满足识别要求（long_edge={long_edge}px），回退完整预览解码: {}",
                    path.display()
                );
            }
            let preview_bytes = decode_raw_preview(path, u32::MAX)?;
            decode_bytes_for_recognition(&preview_bytes, max_side)
        }
        ImageFormat::Png
        | ImageFormat::Tiff
        | ImageFormat::WebP
        | ImageFormat::Bmp
        | ImageFormat::Gif
        | ImageFormat::Heif => {
            let reader = image::ImageReader::open(path)?.with_guessed_format()?;
            decode_reader_for_recognition(reader, max_side)
        }
        ImageFormat::Other => unreachable!(),
    }
}

/// 识别专用内存字节快速解码：应用 EXIF Orientation 旋正并等比缩放到长边 ≤ `max_side`。
///
/// - 空字节返回 `ThumbnailError::EmptyFile`；
/// - JPEG 走 `zune-jpeg`（含 EXIF APP1 Orientation 提取，大倍率缩放优先 `jpeg-decoder` DCT 降采样 + `zune-jpeg` SIMD 回退），
///   使用 `resize_rgb8`（整数盒滤 + Triangle/CatmullRom，不用慢速 Lanczos3）缩放后再旋正；
/// - 其他格式走 `ImageReader` + `ImageDecoder::orientation()` + `DynamicImage::apply_orientation()`。
pub fn decode_bytes_for_recognition(
    bytes: &[u8],
    max_side: u32,
) -> Result<image::DynamicImage, ThumbnailError> {
    if bytes.is_empty() {
        return Err(ThumbnailError::EmptyFile);
    }
    if bytes.starts_with(&[0xFF, 0xD8])
        && let Ok(img) = decode_jpeg_for_recognition(bytes, max_side)
    {
        return Ok(img);
    }
    let reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    decode_reader_for_recognition(reader, max_side)
}

/// 通用 `ImageReader` 识别解码：读 EXIF Orientation、缩放到长边 ≤ `max_side` 并旋正像素。
fn decode_reader_for_recognition<R: std::io::BufRead + std::io::Seek>(
    reader: image::ImageReader<R>,
    max_side: u32,
) -> Result<image::DynamicImage, ThumbnailError> {
    use image::ImageDecoder;
    use image::metadata::Orientation;

    let mut decoder = reader.into_decoder()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let img = image::DynamicImage::from_decoder(decoder)?;
    let mut resized = resize_dynamic_for_recognition(img, max_side);
    resized.apply_orientation(orientation);
    Ok(resized)
}

/// 将 `DynamicImage` 等比缩放到长边 ≤ `max_side`（RGB8 走整数盒滤预降采样，其余走 Triangle/CatmullRom）。
fn resize_dynamic_for_recognition(
    img: image::DynamicImage,
    max_side: u32,
) -> image::DynamicImage {
    let long_edge = img.width().max(img.height());
    if long_edge <= max_side {
        return img;
    }
    match img {
        image::DynamicImage::ImageRgb8(rgb) => {
            image::DynamicImage::ImageRgb8(resize_rgb8(rgb, max_side))
        }
        other => other.resize(max_side, max_side, resize_filter_for(max_side)),
    }
}

/// JPEG 识别快路径：
/// 1. `zune-jpeg` 解析头部拿尺寸与 EXIF APP1 Orientation；
/// 2. 缩放比 ≥ 2× 优先 `jpeg-decoder` DCT 降采样（跳过大部分 IDCT），否则（或 DCT 失败）由 `zune-jpeg` SIMD 解码为 RGB8；
/// 3. `resize_rgb8` 缩到长边 ≤ `max_side`（CatmullRom / Triangle）；
/// 4. 在缩放后的图上应用 EXIF Orientation 旋正（等比缩放与 90° 旋转/翻转可交换，像素量小得多）。
fn decode_jpeg_for_recognition(
    bytes: &[u8],
    max_side: u32,
) -> Result<image::DynamicImage, ThumbnailError> {
    use image::metadata::Orientation;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;

    let options = DecoderOptions::default()
        .set_strict_mode(false)
        .jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(Cursor::new(bytes), options);
    decoder.decode_headers().map_err(|e| {
        ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            e.to_string(),
        )))
    })?;
    let info = decoder.info().ok_or_else(|| {
        ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "missing JPEG info after zune-jpeg header decode",
        )))
    })?;
    let orientation = decoder
        .exif()
        .and_then(|exif| Orientation::from_exif_chunk(exif))
        .unwrap_or(Orientation::NoTransforms);

    let long_edge = u32::from(info.width.max(info.height));
    let rgb = if long_edge >= max_side.saturating_mul(2) {
        decode_jpeg_dct_rgb8(bytes, max_side)
            .or_else(|_| decode_zune_rgb8(&mut decoder, info.width, info.height))?
    } else {
        decode_zune_rgb8(&mut decoder, info.width, info.height)?
    };

    let resized = resize_rgb8(rgb, max_side);
    let mut dyn_img = image::DynamicImage::ImageRgb8(resized);
    dyn_img.apply_orientation(orientation);
    Ok(dyn_img)
}

/// 用已解析头部的 `zune-jpeg` 解码器产出 RGB8 图像。
fn decode_zune_rgb8(
    decoder: &mut zune_jpeg::JpegDecoder<Cursor<&[u8]>>,
    width: u16,
    height: u16,
) -> Result<image::RgbImage, ThumbnailError> {
    let pixels = decoder.decode().map_err(|e| {
        ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            e.to_string(),
        )))
    })?;
    image::RgbImage::from_raw(u32::from(width), u32::from(height), pixels).ok_or_else(|| {
        ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "zune-jpeg buffer size mismatch",
        )))
    })
}

/// 内存 JPEG 的 `jpeg-decoder` DCT 降采样解码，产出 RGB8（仅用于缩放比 ≥ 2× 的大 JPEG）。
fn decode_jpeg_dct_rgb8(bytes: &[u8], max_side: u32) -> Result<image::RgbImage, ThumbnailError> {
    use jpeg_decoder::Decoder;

    let mut decoder = Decoder::new(Cursor::new(bytes));
    decoder.read_info().map_err(|e| {
        ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            e.to_string(),
        )))
    })?;
    let info = decoder.info().ok_or_else(|| {
        ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "missing JPEG info after read_info",
        )))
    })?;
    let long_edge = u32::from(info.width.max(info.height));
    let (out_w, out_h) = if long_edge <= max_side {
        (info.width, info.height)
    } else {
        let ratio = max_side as f64 / long_edge as f64;
        let req_w = ((info.width as f64 * ratio).ceil() as u32).clamp(1, u16::MAX as u32) as u16;
        let req_h = ((info.height as f64 * ratio).ceil() as u32).clamp(1, u16::MAX as u32) as u16;
        decoder.scale(req_w, req_h).map_err(|e| {
            ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                e.to_string(),
            )))
        })?
    };
    let pixels = decoder.decode().map_err(|e| {
        ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            e.to_string(),
        )))
    })?;
    let expected = (u32::from(out_w) * u32::from(out_h) * 3) as usize;
    if pixels.len() != expected {
        return Err(ThumbnailError::Image(image::ImageError::IoError(
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("JPEG buffer size mismatch: {} != {}", pixels.len(), expected),
            ),
        )));
    }
    image::RgbImage::from_raw(u32::from(out_w), u32::from(out_h), pixels).ok_or_else(|| {
        ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "JPEG decode produced invalid buffer",
        )))
    })
}

/// 显示/分析用 8-bit RAW 预览选项：HalfSize（2×2 合并）+ `Tone::Auto`（即 `Standard`）+ 相机白平衡。
/// 与全尺寸 / 16-bit 调整母版共用同一相机曝光偏移与 S-曲线，fit ↔ 1:1 亮度色彩完全一致。
fn display_preview_options() -> flashraw::DecodeOptions {
    flashraw::DecodeOptions {
        demosaic: flashraw::Demosaic::HalfSize,
        ..flashraw::DecodeOptions::new(flashraw::OutputFormat::Rgba8)
    }
}

/// 1:1 全尺寸 8-bit RAW 解码选项：`Demosaic::Auto`（Bayer→AHD，X-Trans→EdgeAware）+ `Tone::Standard` + 相机白平衡。
fn full_quality_options_8() -> flashraw::DecodeOptions {
    flashraw::DecodeOptions {
        demosaic: flashraw::Demosaic::Auto,
        ..flashraw::DecodeOptions::new(flashraw::OutputFormat::Rgba8)
    }
}

/// 16-bit RAW 解码选项（供调整母版与全尺寸导出共用）。
fn flashraw_options_16(profile: RawDecodeProfile) -> flashraw::DecodeOptions {
    let demosaic = match profile {
        RawDecodeProfile::Preview => flashraw::Demosaic::HalfSize,
        RawDecodeProfile::Quality => flashraw::Demosaic::Auto,
    };
    flashraw::DecodeOptions {
        demosaic,
        ..flashraw::DecodeOptions::new(flashraw::OutputFormat::Rgb16)
    }
}

/// 从已打开的 RAW 文件中筛选尺寸最大的 JPEG 内嵌预览（零拷贝返回字节切片）。
fn largest_jpeg_preview<'a>(
    raw: &'a flashraw::FlashRaw<'a>,
) -> Option<(&'a flashraw::PreviewInfo, &'a [u8])> {
    let best = raw
        .previews()
        .iter()
        .filter(|p| p.encoding == flashraw::PreviewEncoding::Jpeg && p.length > 0)
        .max_by_key(|p| (u64::from(p.width) * u64::from(p.height), p.length))?;
    let bytes = raw.preview_bytes(best).ok()?;
    if bytes.is_empty() {
        return None;
    }
    Some((best, bytes))
}

/// 内嵌 JPEG 预览长边：优先取容器声明的宽高，若为 0 则从 JPEG 头部解析真实尺寸，
/// 避免个别容器未在 IFD 填写内嵌尺寸时漏掉「大内嵌直接当母版」的快路径。
fn embedded_preview_long_edge(preview: &flashraw::PreviewInfo, bytes: &[u8]) -> u32 {
    let declared = preview.width.max(preview.height);
    if declared > 0 {
        return declared;
    }
    jpeg_dimensions(bytes)
        .map(|(w, h)| w.max(h))
        .unwrap_or(0)
}

/// RAW 解码共用实现。`cancel` 为合作式取消令牌：完整解码（慢操作）前检查一次。
fn decode_raw_impl(path: &Path, size: u32, cancel: Option<&AtomicBool>) -> Result<Vec<u8>, ThumbnailError> {
    ensure_non_empty(path, None)?;
    let raw = flashraw::FlashRaw::open_path(path).map_err(|e| {
        tracing::error!("RAW 打开失败: {} — {e}", path.display());
        ThumbnailError::Raw(e.to_string())
    })?;
    // 快路径：内嵌 JPEG 长边 ≥ 2048（大内嵌，如部分全尺寸预览）直接用，省完整解码。
    // 较小内嵌（如 1920/640/160px）统一走 FlashRaw HalfSize 完整解码。
    if let Some((preview, bytes)) = largest_jpeg_preview(&raw) {
        let long_edge = embedded_preview_long_edge(preview, bytes);
        if long_edge >= EMBEDDED_MASTER_MIN_EDGE {
            return resize_jpeg(bytes, size);
        }
        tracing::debug!(
            "内嵌缩略图过小（长边 {long_edge}px），走完整解码: {}",
            path.display()
        );
    } else {
        tracing::debug!("无 JPEG 内嵌缩略图，走完整解码: {}", path.display());
    }
    // 完整 RAW 解码（HalfSize 预览选项：2×2 合并 + Standard 色调）前检查取消
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(ThumbnailError::Cancelled);
    }
    let frame = raw.decode(display_preview_options()).map_err(|e| {
        tracing::error!("完整解码失败: {} — {e}", path.display());
        ThumbnailError::Raw(e.to_string())
    })?;
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(ThumbnailError::Cancelled);
    }
    let rgba = frame.as_u8().ok_or_else(|| {
        ThumbnailError::Raw(format!("RAW 解码输出非 RGBA8: {}", path.display()))
    })?;
    tracing::info!(
        "完整解码成功: {} ({}×{}, {:.1}ms)",
        path.display(),
        frame.width(),
        frame.height(),
        frame.stats.total_ms
    );
    encode_rgba8_to_jpeg(rgba, frame.width(), frame.height(), size)
}

/// 直接提取 RAW 相机内嵌 JPEG 的原始字节（零解码、零缩放、零重编码，约 1–3ms）。
/// 优先取容器内面积最大的 JPEG 预览，供「复制 RAW 图片到剪贴板」等需要机内直出图字节的场景使用。
pub fn extract_raw_embedded_jpeg(path: &Path) -> Result<Vec<u8>, ThumbnailError> {
    ensure_non_empty(path, None)?;
    let raw = flashraw::FlashRaw::open_path(path).map_err(|e| ThumbnailError::Raw(e.to_string()))?;
    let (_, bytes) = largest_jpeg_preview(&raw)
        .ok_or_else(|| ThumbnailError::Raw("RAW 无 JPEG 内嵌预览".into()))?;
    Ok(bytes.to_vec())
}

/// 从 RAW 提取内嵌缩略图（相机写入的 JPEG，约 1–3ms 零解包提取）。
/// 用作网格缩略图快路径，失败由调用方回退完整解码。在 worker 线程中调用。
pub fn decode_raw_embedded_thumb(path: &Path, size: u32) -> Result<Vec<u8>, ThumbnailError> {
    ensure_non_empty(path, None)?;
    let raw = flashraw::FlashRaw::open_path(path).map_err(|e| ThumbnailError::Raw(e.to_string()))?;
    let (_, bytes) = largest_jpeg_preview(&raw)
        .ok_or_else(|| ThumbnailError::Raw("RAW 无 JPEG 内嵌缩略图".into()))?;
    // 内嵌小图通常小于目标尺寸：resize_jpeg 小图原样返回（不放大，保持原尺寸占位）
    resize_jpeg(bytes, size)
}

/// RAW 全尺寸解码（1:1 像素级查看）：`Demosaic::Auto`（AHD/EdgeAware）+ 8-bit sRGB + `Tone::Standard`，不缩放。
/// 配合磁盘缓存与取消令牌，在 worker 线程中调用。
fn decode_raw_full(path: &Path, cancel: Option<&AtomicBool>) -> Result<Vec<u8>, ThumbnailError> {
    ensure_non_empty(path, None)?;
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(ThumbnailError::Cancelled);
    }
    let raw = flashraw::FlashRaw::open_path(path).map_err(|e| {
        tracing::error!("全尺寸 RAW 打开失败: {} — {e}", path.display());
        ThumbnailError::Raw(e.to_string())
    })?;
    let frame = raw.decode(full_quality_options_8()).map_err(|e| {
        tracing::error!("全尺寸解码失败: {} — {e}", path.display());
        ThumbnailError::Raw(e.to_string())
    })?;
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(ThumbnailError::Cancelled);
    }
    let rgba = frame.as_u8().ok_or_else(|| {
        ThumbnailError::Raw(format!("全尺寸解码输出非 RGBA8: {}", path.display()))
    })?;
    tracing::info!(
        "全尺寸解码成功: {} ({}×{}, {:.1}ms)",
        path.display(),
        frame.width(),
        frame.height(),
        frame.stats.total_ms
    );
    encode_rgba8_to_jpeg(rgba, frame.width(), frame.height(), u32::MAX)
}

/// 按目标尺寸选缩放滤波器：缩略图用 Triangle（快），预览/大图用 CatmullRom（兼顾速度与细节）。
fn resize_filter_for(size: u32) -> image::imageops::FilterType {
    if size <= 640 {
        image::imageops::FilterType::Triangle
    } else {
        image::imageops::FilterType::CatmullRom
    }
}

/// 按目标尺寸选 JPEG 编码质量：缩略图 82，预览/母版 88。
fn jpeg_quality_for(size: u32) -> u8 {
    if size <= 640 { 82 } else { 88 }
}

/// 将 RGB8 图像按指定质量直接编码为 JPEG（无 DynamicImage / RGBA8 往返）。
fn encode_rgb8_jpeg(img: &image::RgbImage, quality: u8) -> Result<Vec<u8>, ThumbnailError> {
    let cap = (img.width() as usize * img.height() as usize / 8).clamp(4096, 256 * 1024);
    let mut buf = Vec::with_capacity(cap);
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality);
    encoder.encode(
        img.as_raw(),
        img.width(),
        img.height(),
        image::ExtendedColorType::Rgb8,
    )?;
    Ok(buf)
}

/// 只解析 JPEG 头部取尺寸（不解码像素）。
pub fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut decoder = zune_jpeg::JpegDecoder::new(Cursor::new(bytes));
    decoder.decode_headers().ok()?;
    let info = decoder.info()?;
    Some((info.width as u32, info.height as u32))
}

/// 从磁盘文件只解析 JPEG 头部取尺寸（不解码像素、不读整文件）。
pub fn read_jpeg_dimensions(path: &Path) -> Option<(u32, u32)> {
    let file = std::fs::File::open(path).ok()?;
    let mut decoder = zune_jpeg::JpegDecoder::new(std::io::BufReader::new(file));
    decoder.decode_headers().ok()?;
    let info = decoder.info()?;
    Some((info.width as u32, info.height as u32))
}

/// 将 RGB8 图像按 4×4 整数盒滤降至 1/4（单趟跳过中间 1/2 缓冲分配与读写）。
fn quarter_rgb8(src: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
    let out_w = (w / 4).max(1);
    let out_h = (h / 4).max(1);
    let row_stride = w as usize * 3;
    let span = out_w as usize * 12;
    let mut dst = vec![0u8; out_w as usize * out_h as usize * 3];
    for oy in 0..out_h as usize {
        let base = oy * 4 * row_stride;
        let r0 = &src[base..base + span];
        let r1 = &src[base + row_stride..base + row_stride + span];
        let r2 = &src[base + 2 * row_stride..base + 2 * row_stride + span];
        let r3 = &src[base + 3 * row_stride..base + 3 * row_stride + span];
        let out_row = &mut dst[oy * out_w as usize * 3..(oy + 1) * out_w as usize * 3];
        for (ox, out_px) in out_row.chunks_exact_mut(3).enumerate() {
            let off = ox * 12;
            for c in 0..3 {
                let sum = u16::from(r0[off + c])
                    + u16::from(r0[off + 3 + c])
                    + u16::from(r0[off + 6 + c])
                    + u16::from(r0[off + 9 + c])
                    + u16::from(r1[off + c])
                    + u16::from(r1[off + 3 + c])
                    + u16::from(r1[off + 6 + c])
                    + u16::from(r1[off + 9 + c])
                    + u16::from(r2[off + c])
                    + u16::from(r2[off + 3 + c])
                    + u16::from(r2[off + 6 + c])
                    + u16::from(r2[off + 9 + c])
                    + u16::from(r3[off + c])
                    + u16::from(r3[off + 3 + c])
                    + u16::from(r3[off + 6 + c])
                    + u16::from(r3[off + 9 + c]);
                out_px[c] = ((sum + 8) >> 4) as u8;
            }
        }
    }
    (dst, out_w, out_h)
}

/// 将 RGB8 图像按 2×2 整数盒滤减半（纯整数无浮点，供大图缩略图预降采样加速）。
fn halve_rgb8(src: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
    let out_w = (w / 2).max(1);
    let out_h = (h / 2).max(1);
    let row_stride = w as usize * 3;
    let span = out_w as usize * 6;
    let mut dst = vec![0u8; out_w as usize * out_h as usize * 3];
    for oy in 0..out_h as usize {
        let r0 = &src[(oy * 2) * row_stride..(oy * 2) * row_stride + span];
        let r1 = &src[(oy * 2 + 1) * row_stride..(oy * 2 + 1) * row_stride + span];
        let out_row = &mut dst[oy * out_w as usize * 3..(oy + 1) * out_w as usize * 3];
        for ((out_px, p0), p1) in out_row
            .chunks_exact_mut(3)
            .zip(r0.chunks_exact(6))
            .zip(r1.chunks_exact(6))
        {
            out_px[0] = ((u16::from(p0[0]) + u16::from(p0[3]) + u16::from(p1[0]) + u16::from(p1[3]) + 2) >> 2) as u8;
            out_px[1] = ((u16::from(p0[1]) + u16::from(p0[4]) + u16::from(p1[1]) + u16::from(p1[4]) + 2) >> 2) as u8;
            out_px[2] = ((u16::from(p0[2]) + u16::from(p0[5]) + u16::from(p1[2]) + u16::from(p1[5]) + 2) >> 2) as u8;
        }
    }
    (dst, out_w, out_h)
}

/// 复用每线程读缓冲，避免多线程高频读大 JPEG 时反复 `mmap`/`munmap` 触发内核 `mmap_lock` 与 TLB shootdown。
fn read_file_reusable<T>(path: &Path, f: impl FnOnce(&[u8]) -> T) -> std::io::Result<T> {
    use std::cell::RefCell;
    use std::io::Read;
    const MAX_RETAINED_CAP: usize = 16 * 1024 * 1024;
    const SHRINK_TARGET_CAP: usize = 4 * 1024 * 1024;

    thread_local! {
        static READ_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    }

    READ_BUF.with(|cell| {
        let mut buf = cell.borrow_mut();
        buf.clear();
        let mut file = std::fs::File::open(path)?;
        if let Ok(meta) = file.metadata() {
            let len = meta.len() as usize;
            if buf.capacity() < len {
                buf.reserve(len);
            }
        }
        file.read_to_end(&mut buf)?;
        let res = f(&buf);
        if buf.capacity() > MAX_RETAINED_CAP {
            buf.clear();
            buf.shrink_to(SHRINK_TARGET_CAP);
        }
        Ok(res)
    })
}

/// 定点双线性 RGB8 缩放（8.8 定点数，零浮点内循环、单趟无中间缓冲），
/// 用于缩略图（`size <= 640`）收尾缩放，速度比通用浮点 `imageops::resize` 快一个量级。
fn resize_rgb8_bilinear(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> image::RgbImage {
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let stride = sw * 3;
    let max_x = (sw - 1) as f64;
    let max_y = (sh - 1) as f64;
    let scale_x = src_w as f64 / dst_w as f64;
    let scale_y = src_h as f64 / dst_h as f64;

    let mut x_table = Vec::with_capacity(dw);
    for ox in 0..dw {
        let sx = ((ox as f64 + 0.5) * scale_x - 0.5).clamp(0.0, max_x);
        let x0 = sx.floor() as usize;
        let x1 = (x0 + 1).min(sw - 1);
        let wx = ((sx - x0 as f64) * 256.0).round() as u32;
        x_table.push((x0 * 3, x1 * 3, 256 - wx, wx));
    }

    let mut dst = vec![0u8; dw * dh * 3];
    for oy in 0..dh {
        let sy = ((oy as f64 + 0.5) * scale_y - 0.5).clamp(0.0, max_y);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = ((sy - y0 as f64) * 256.0).round() as u32;
        let inv_wy = 256 - wy;

        let row0 = &src[y0 * stride..(y0 + 1) * stride];
        let row1 = &src[y1 * stride..(y1 + 1) * stride];
        let out_row = &mut dst[oy * dw * 3..(oy + 1) * dw * 3];

        for (out_px, &(o0, o1, inv_wx, wx)) in out_row.chunks_exact_mut(3).zip(x_table.iter()) {
            let a0 = &row0[o0..o0 + 3];
            let a1 = &row0[o1..o1 + 3];
            let b0 = &row1[o0..o0 + 3];
            let b1 = &row1[o1..o1 + 3];
            for c in 0..3 {
                let top = u32::from(a0[c])
                    .wrapping_mul(inv_wx)
                    .wrapping_add(u32::from(a1[c]).wrapping_mul(wx));
                let bot = u32::from(b0[c])
                    .wrapping_mul(inv_wx)
                    .wrapping_add(u32::from(b1[c]).wrapping_mul(wx));
                out_px[c] = (top
                    .wrapping_mul(inv_wy)
                    .wrapping_add(bot.wrapping_mul(wy))
                    .wrapping_add(32768)
                    >> 16) as u8;
            }
        }
    }

    image::RgbImage::from_raw(dst_w, dst_h, dst)
        .expect("RGB8 bilinear resize preserves dst_w*dst_h*3 invariant")
}

/// 将 RGB8 图像等比缩放到长边 ≤ `size`：大倍率缩小时先做 4×4/2×2 整数盒滤预降采样，
/// 缩略图（`<= 640`）走定点双线性收尾，大图走 `resize_filter_for(size)`（CatmullRom），
/// 全程停留在 RGB8，无 DynamicImage / RGBA8 往返。
fn resize_rgb8(img: image::RgbImage, size: u32) -> image::RgbImage {
    let long_edge = img.width().max(img.height());
    if long_edge <= size {
        return img;
    }
    let ratio = size as f64 / long_edge as f64;
    let nw = ((img.width() as f64 * ratio).round().max(1.0)) as u32;
    let nh = ((img.height() as f64 * ratio).round().max(1.0)) as u32;

    let mut w = img.width();
    let mut h = img.height();
    let mut buf = img.into_raw();
    while w >= 4 * nw && h >= 4 * nh && w >= 4 && h >= 4 {
        (buf, w, h) = quarter_rgb8(&buf, w, h);
    }
    while w >= 2 * nw && h >= 2 * nh && w >= 2 && h >= 2 {
        (buf, w, h) = halve_rgb8(&buf, w, h);
    }

    if w == nw && h == nh {
        return image::RgbImage::from_raw(w, h, buf)
            .expect("RGB8 box downsample preserves w*h*3 invariant");
    }
    if size <= 640 {
        resize_rgb8_bilinear(&buf, w, h, nw, nh)
    } else {
        let reduced = image::RgbImage::from_raw(w, h, buf)
            .expect("RGB8 box downsample preserves w*h*3 invariant");
        image::imageops::resize(&reduced, nw, nh, resize_filter_for(size))
    }
}

/// 内存 JPEG 自适应快路径：
/// - 缩略图（`size <= 640`）或缩放比 ≥ 2×：直走 `jpeg-decoder` 内存 slice DCT 降采样（跳过重复头解析，1/2~1/8 省绝大部分 IDCT/色域转换）
/// - 接近原尺寸预览（`size > 640` 且 `< 2×`）或 DCT 失败：走 `zune-jpeg` SIMD 解码
fn decode_jpeg_fast_scaled(bytes: &[u8], size: u32) -> Result<Vec<u8>, ThumbnailError> {
    if size <= 640 {
        if let Ok(out) = decode_jpeg_scaled_reader(Cursor::new(bytes), size) {
            return Ok(out);
        }
        return decode_jpeg_zune_scaled(bytes, size);
    }
    if let Some((w, h)) = jpeg_dimensions(bytes)
        && w.max(h) >= size.saturating_mul(2)
    {
        if let Ok(out) = decode_jpeg_scaled_reader(Cursor::new(bytes), size) {
            return Ok(out);
        }
        return decode_jpeg_zune_scaled(bytes, size);
    }
    if let Ok(out) = decode_jpeg_zune_scaled(bytes, size) {
        return Ok(out);
    }
    decode_jpeg_scaled_reader(Cursor::new(bytes), size)
}

/// zune-jpeg SIMD 快路径：AVX2/SSE2 解码为 RGB8，再做整数盒滤预降采样 + 精准缩放并直接编码 JPEG。
fn decode_jpeg_zune_scaled(bytes: &[u8], size: u32) -> Result<Vec<u8>, ThumbnailError> {
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;

    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(Cursor::new(bytes), options);
    let pixels = decoder.decode().map_err(|e| {
        ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            e.to_string(),
        )))
    })?;
    let info = decoder.info().ok_or_else(|| {
        ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "missing JPEG info after zune-jpeg decode",
        )))
    })?;
    let img = image::RgbImage::from_raw(u32::from(info.width), u32::from(info.height), pixels)
        .ok_or_else(|| {
            ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "zune-jpeg buffer size mismatch",
            )))
        })?;
    let resized = resize_rgb8(img, size);
    encode_rgb8_jpeg(&resized, jpeg_quality_for(size))
}

/// 将 JPEG 字节缩放到目标尺寸（长边 ≤ size）。
/// 快路径：自适应 DCT 降采样 / zune-jpeg SIMD + RGB8 缩放编码；
/// 失败回退 image 全解码。小于目标时原样返回不重编码。
fn resize_jpeg(jpeg_bytes: &[u8], size: u32) -> Result<Vec<u8>, ThumbnailError> {
    if let Some((w, h)) = jpeg_dimensions(jpeg_bytes) {
        if w.max(h) <= size {
            return Ok(jpeg_bytes.to_vec());
        }
        if let Ok(bytes) = decode_jpeg_fast_scaled(jpeg_bytes, size) {
            return Ok(bytes);
        }
    }
    // 回退：全解码转 RGB8 直接缩放编码（非 JPEG 或前两路径失败时）
    let img = image::load_from_memory(jpeg_bytes)?;
    if img.width().max(img.height()) <= size {
        return Ok(jpeg_bytes.to_vec());
    }
    let resized = resize_rgb8(img.to_rgb8(), size);
    encode_rgb8_jpeg(&resized, jpeg_quality_for(size))
}

/// JPEG DCT 降采样解码为 RGB8 像素（长边 ≤ size，只解需要的 block，不重编码）。
/// 供直方图/剪切叠加等需要像素而非 JPEG 字节的场景复用（对齐
/// `decode_jpeg_scaled_reader` 的 DCT 因子选择；1/2 因子输出仍超 size 时 Lanczos 收尾）。
pub fn decode_jpeg_rgb8_scaled(path: &Path, size: u32) -> Result<image::RgbImage, ThumbnailError> {
    use jpeg_decoder::Decoder;
    let file = std::fs::File::open(path)?;
    let mut decoder = Decoder::new(std::io::BufReader::new(file));
    decoder
        .read_info()
        .map_err(|e| ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData, e.to_string(),
        ))))?;
    let info = decoder.info().ok_or_else(|| {
        ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData, "missing JPEG info after read_info",
        )))
    })?;
    // 原图长边 ≤ size：不缩放直接全解码（DCT 因子选 1/1 等价，显式短路更省）
    let (out_w, out_h) = if u32::from(info.width.max(info.height)) <= size {
        (info.width, info.height)
    } else {
        let req = size.min(u16::MAX as u32) as u16;
        decoder
            .scale(req, req)
            .map_err(|e| ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
                std::io::ErrorKind::InvalidData, e.to_string(),
            ))))?
    };
    let pixels = decoder
        .decode()
        .map_err(|e| ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData, e.to_string(),
        ))))?;
    let expected = (out_w as u32 * out_h as u32 * 3) as usize;
    if pixels.len() != expected {
        return Err(ThumbnailError::Image(image::ImageError::IoError(
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("JPEG buffer size mismatch: {} != {}", pixels.len(), expected),
            ),
        )));
    }
    let img = image::RgbImage::from_raw(out_w as u32, out_h as u32, pixels).ok_or_else(|| {
        ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "JPEG decode produced invalid buffer",
        )))
    })?;
    // 1/2 因子输出仍超 size（如 4000→2000 但目标 1600）→ Lanczos 收尾
    if img.width().max(img.height()) <= size {
        Ok(img)
    } else {
        let ratio = size as f64 / img.width().max(img.height()) as f64;
        let nw = ((img.width() as f64 * ratio).round().max(1.0)) as u32;
        let nh = ((img.height() as f64 * ratio).round().max(1.0)) as u32;
        Ok(image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Lanczos3))
    }
}

/// jpeg-decoder DCT 降采样解码：从任意 reader 解码并缩放到长边 ≤ size，输出 JPEG 字节。
/// 按原图长宽比算出目标宽高传给 scale，让 DCT 因子（1/8~1/1）尽可能选到更小的降采样挡位；
/// 输出仍超 size 时直接在 RgbImage 上缩放并用指定质量编码（无 RGBA8 往返）。
fn decode_jpeg_scaled_reader<R: std::io::BufRead + std::io::Seek>(
    reader: R,
    size: u32,
) -> Result<Vec<u8>, ThumbnailError> {
    use jpeg_decoder::Decoder;

    let mut decoder = Decoder::new(reader);
    decoder
        .read_info()
        .map_err(|e| ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData, e.to_string(),
        ))))?;
    let info = decoder.info().ok_or_else(|| {
        ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData, "missing JPEG info after read_info",
        )))
    })?;

    // 按长宽比请求目标尺寸：避免 3:2/16:9 图因短边未达 size 而被迫跳回高一档 DCT 因子
    let long_edge = u32::from(info.width.max(info.height));
    let (out_w, out_h) = if long_edge <= size {
        (info.width, info.height)
    } else {
        let ratio = size as f64 / long_edge as f64;
        let req_w = ((info.width as f64 * ratio).ceil() as u32).clamp(1, u16::MAX as u32) as u16;
        let req_h = ((info.height as f64 * ratio).ceil() as u32).clamp(1, u16::MAX as u32) as u16;
        decoder
            .scale(req_w, req_h)
            .map_err(|e| ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
                std::io::ErrorKind::InvalidData, e.to_string(),
            ))))?
    };

    let pixels = decoder
        .decode()
        .map_err(|e| ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData, e.to_string(),
        ))))?;
    let expected = (out_w as u32 * out_h as u32 * 3) as usize;
    if pixels.len() != expected {
        return Err(ThumbnailError::Image(image::ImageError::IoError(
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("JPEG buffer size mismatch: {} != {}", pixels.len(), expected),
            ),
        )));
    }

    let img = image::RgbImage::from_raw(out_w as u32, out_h as u32, pixels).ok_or_else(|| {
        ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "JPEG decode produced invalid buffer",
        )))
    })?;
    let resized = resize_rgb8(img, size);
    encode_rgb8_jpeg(&resized, jpeg_quality_for(size))
}

/// 将 FlashRaw 解码出的 RGBA8 帧剥离 alpha 通道后编码为 JPEG，缩放到目标尺寸（`u32::MAX` = 不缩放）。
fn encode_rgba8_to_jpeg(
    rgba: &[u8],
    width: u32,
    height: u32,
    size: u32,
) -> Result<Vec<u8>, ThumbnailError> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .unwrap_or(0);
    if rgba.len() != expected {
        tracing::error!(
            "RGBA8 buffer size mismatch: expected {expected} bytes ({width}×{height}), got {}",
            rgba.len()
        );
        return Err(ThumbnailError::Image(image::ImageError::IoError(
            std::io::Error::new(std::io::ErrorKind::InvalidData, "RGBA8 buffer size mismatch"),
        )));
    }
    let mut rgb_bytes = Vec::with_capacity((width as usize) * (height as usize) * 3);
    for px in rgba.chunks_exact(4) {
        rgb_bytes.extend_from_slice(&px[..3]);
    }
    let rgb = image::RgbImage::from_raw(width, height, rgb_bytes).ok_or_else(|| {
        ThumbnailError::Image(image::ImageError::IoError(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "RGB8 buffer construction failed",
        )))
    })?;
    let quality = jpeg_quality_for(size);
    let out = if size == u32::MAX {
        rgb
    } else {
        resize_rgb8(rgb, size)
    };
    encode_rgb8_jpeg(&out, quality)
}


#[cfg(test)]
mod tests {
    use super::*;
    use photo_domain::SourceFile;
    use tempfile::TempDir;

    fn create_test_jpeg(path: &Path) -> Result<(), image::ImageError> {
        let img = image::RgbImage::from_fn(32, 32, |x, y| {
            if (x + y) % 2 == 0 {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([0, 255, 0])
            }
        });
        img.save(path)?;
        Ok(())
    }

    /// 容器未填写内嵌预览宽高（为 0）时，长边必须从 JPEG 头解析，
    /// 否则「内嵌 ≥2048 直接当母版」的快路径会漏判。
    #[test]
    fn test_embedded_preview_long_edge_reads_jpeg_header_when_dims_are_zero() {
        let mut buf = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::new(64, 40))
            .write_to(&mut buf, image::ImageFormat::Jpeg)
            .unwrap();
        let bytes = buf.into_inner();
        let preview = flashraw::PreviewInfo::new(
            0,
            bytes.len() as u64,
            0,
            0,
            flashraw::PreviewEncoding::Jpeg,
            flashraw::Orientation::Normal,
            flashraw::PreviewKind::Preview,
        );
        assert_eq!(embedded_preview_long_edge(&preview, &bytes), 64);
    }

    /// 显示母版与全尺寸/16-bit 统一走 `Tone::Auto`（即 `Standard`）+ 相机白平衡，
    /// 确保预览、1:1 与调整页曝光/色彩口径一致。
    #[test]
    fn test_flashraw_decode_options_consistent_tone_and_wb() {
        let prev = display_preview_options();
        assert_eq!(prev.output, flashraw::OutputFormat::Rgba8);
        assert_eq!(prev.demosaic, flashraw::Demosaic::HalfSize);
        assert_eq!(prev.tone, flashraw::Tone::Auto);
        assert_eq!(prev.white_balance, flashraw::WhiteBalanceMode::AsShot);

        let full = full_quality_options_8();
        assert_eq!(full.output, flashraw::OutputFormat::Rgba8);
        assert_eq!(full.demosaic, flashraw::Demosaic::Auto);
        assert_eq!(full.tone, flashraw::Tone::Auto);
        assert_eq!(full.white_balance, flashraw::WhiteBalanceMode::AsShot);

        let p16 = flashraw_options_16(RawDecodeProfile::Preview);
        assert_eq!(p16.output, flashraw::OutputFormat::Rgb16);
        assert_eq!(p16.demosaic, flashraw::Demosaic::HalfSize);

        let q16 = flashraw_options_16(RawDecodeProfile::Quality);
        assert_eq!(q16.output, flashraw::OutputFormat::Rgb16);
        assert_eq!(q16.demosaic, flashraw::Demosaic::Auto);
    }

    #[test]
    fn test_thumbnail_returns_non_empty_bytes() {
        let cache_dir = TempDir::new().unwrap();
        let img_dir = TempDir::new().unwrap();
        let img_path = img_dir.path().join("test.jpg");
        create_test_jpeg(&img_path).unwrap();

        let cache = ThumbnailCache::new(cache_dir.path().to_path_buf());
        let source = SourceFile {
            path: img_path,
            format: ImageFormat::Jpeg,
            file_size: None,
        };

        let result = cache.get_or_generate(&source, 64, None).unwrap();
        assert!(!result.is_empty(), "thumbnail bytes should not be empty");
    }

    #[test]
    fn test_cache_hit_returns_same_bytes() {
        let cache_dir = TempDir::new().unwrap();
        let img_dir = TempDir::new().unwrap();
        let img_path = img_dir.path().join("test.jpg");
        create_test_jpeg(&img_path).unwrap();

        let cache = ThumbnailCache::new(cache_dir.path().to_path_buf());
        let source = SourceFile {
            path: img_path.clone(),
            format: ImageFormat::Jpeg,
            file_size: None,
        };

        let first = cache.get_or_generate(&source, 64, None).unwrap();
        let second = cache.get_or_generate(&source, 64, None).unwrap();
        assert_eq!(first, second, "cache hit should return identical bytes");
    }

    #[test]
    fn test_different_sizes_produce_different_cache_keys() {
        let cache_dir = TempDir::new().unwrap();
        let img_dir = TempDir::new().unwrap();
        // 大图：两个目标尺寸都需缩放（32×32 会走「原样返回」早退，字节相同）
        let img_path = img_dir.path().join("test.jpg");
        let img = image::RgbImage::from_fn(320, 240, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        img.save(&img_path).unwrap();

        let cache = ThumbnailCache::new(cache_dir.path().to_path_buf());
        let source = SourceFile {
            path: img_path,
            format: ImageFormat::Jpeg,
            file_size: None,
        };

        let small = cache.get_or_generate(&source, 32, None).unwrap();
        let large = cache.get_or_generate(&source, 64, None).unwrap();
        assert_ne!(
            small.len(),
            large.len(),
            "different sizes should differ in byte count"
        );
    }

    #[test]
    fn test_nonexistent_file_returns_error() {
        let cache_dir = TempDir::new().unwrap();
        let cache = ThumbnailCache::new(cache_dir.path().to_path_buf());
        let source = SourceFile {
            path: PathBuf::from("/nonexistent/path.jpg"),
            format: ImageFormat::Jpeg,
            file_size: None,
        };

        let result = cache.get_or_generate(&source, 64, None);
        assert!(result.is_err(), "should error on nonexistent file");
    }

    /// 空文件早判：0 字节 RAW 文件不进入 FlashRaw 解码器，直接返回可行动的 `EmptyFile`。
    #[test]
    fn test_empty_raw_file_reports_empty() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("empty.rw2");
        std::fs::write(&path, b"").unwrap();
        let err = decode_raw_preview(&path, 440).unwrap_err();
        assert!(
            matches!(err, ThumbnailError::EmptyFile),
            "0 字节 RAW 应报 EmptyFile，实际 {err:?}"
        );
    }

    /// 常规图空文件同样早判：不进 image 解码器（那里的错误只会说「格式不支持」）。
    /// 覆盖两种入口：调用方已知 file_size（SourceFile）与未知（现场 stat）。
    #[test]
    fn test_empty_jpeg_reports_empty() {
        let cache_dir = TempDir::new().unwrap();
        let img_dir = TempDir::new().unwrap();
        let cache = ThumbnailCache::new(cache_dir.path().to_path_buf());

        for known_size in [Some(0u64), None] {
            let path = img_dir.path().join(format!("empty_{known_size:?}.jpg"));
            std::fs::write(&path, b"").unwrap();
            let source = SourceFile {
                path,
                format: ImageFormat::Jpeg,
                file_size: known_size,
            };
            let err = cache.get_or_generate(&source, 440, None).unwrap_err();
            assert!(
                matches!(err, ThumbnailError::EmptyFile),
                "0 字节 JPEG（file_size={known_size:?}）应报 EmptyFile，实际 {err:?}"
            );
        }
    }

    #[test]
    fn test_jpeg_scaled_decode_odd_dimensions_no_shear() {
        // 回归：原 decode_jpeg_scaled 用请求尺寸而非解码器实际尺寸建图，
        // 尺寸不整除时行宽错位导致画面沿对角线剪切。用行均匀图检测：
        // 每行颜色仅由 y 决定，若行宽错位则行内出现巨大色差。
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("odd.jpg");
        let img = image::RgbImage::from_fn(1001, 667, |_x, y| {
            let v = (y % 256) as u8;
            image::Rgb([v, 255 - v, 128])
        });
        img.save(&path).unwrap();

        let cache = ThumbnailCache::new(dir.path().join("thumbs"));
        let source = SourceFile {
            path,
            format: ImageFormat::Jpeg,
            file_size: None,
        };
        let bytes = cache.get_or_generate(&source, 128, None).unwrap();
        let out = image::load_from_memory(&bytes).unwrap().to_rgb8();
        for row in out.rows() {
            let mut row = row;
            let first = *row.next().unwrap();
            for p in row {
                for c in 0..3 {
                    let diff = (p[c] as i16 - first[c] as i16).abs();
                    assert!(diff <= 24, "行内色差 {diff} 过大，疑似解码错位");
                }
            }
        }
    }

    #[test]
    fn test_cache_write_atomic_no_tmp_left() {
        let dir = tempfile::TempDir::new().unwrap();
        let p = dir.path().join("x.jpg");
        write_cache_atomic(&p, b"abc").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"abc");
        let leftovers: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "不应残留临时文件: {leftovers:?}");

        // 覆盖写：rename 原子替换旧内容
        write_cache_atomic(&p, b"defg").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"defg");
    }

    #[test]
    fn test_cache_key_includes_file_size() {
        // 同名文件被覆盖（大小变化）时必须生成不同缓存键，否则命中陈旧缓存
        let cache = ThumbnailCache::new(PathBuf::from("/unused"));
        let mk = |file_size: Option<u64>| SourceFile {
            path: PathBuf::from("/photos/a.NEF"),
            format: ImageFormat::Raw("NEF".into()),
            file_size,
        };
        let k1 = cache.cache_key(&mk(Some(100)), 1600, "std");
        let k2 = cache.cache_key(&mk(Some(200)), 1600, "std");
        let k3 = cache.cache_key(&mk(Some(100)), 1600, "std");
        let k4 = cache.cache_key(&mk(None), 1600, "std");
        assert_ne!(k1, k2, "文件大小不同应产生不同键");
        assert_eq!(k1, k3, "相同输入应产生相同键");
        assert_ne!(k1, k4, "有无文件大小应产生不同键");
    }

    #[test]
    fn test_resize_jpeg_memory_fast_path() {
        // 内存中的大图 JPEG：走 zune DCT 降采样，输出长边 ≤ 目标且仍是 JPEG
        let img = image::RgbImage::from_fn(3200, 2400, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        let mut buf = Cursor::new(Vec::new());
        img.write_to(&mut buf, image::ImageFormat::Jpeg).unwrap();
        let src = buf.into_inner();

        let out = resize_jpeg(&src, 1600).unwrap();
        assert_eq!(&out[..2], &[0xFF, 0xD8], "应为 JPEG 头");
        let decoded = image::load_from_memory(&out).unwrap();
        assert!(
            decoded.width().max(decoded.height()) <= 1600,
            "长边应 ≤ 1600，实际 {}×{}",
            decoded.width(),
            decoded.height()
        );

        // 小图不重复编码，原样返回
        let small = resize_jpeg(&out, 1600).unwrap();
        assert_eq!(small, out, "小于目标尺寸应原样返回字节");
    }

    #[test]
    fn test_scan_then_generate_thumbnails_pipeline() {
        // 复现应用主链路：扫描目录 → 取 primary → 生成缩略图
        let dir = TempDir::new().unwrap();
        for i in 0..3 {
            let img = image::RgbImage::from_fn(800, 600, |x, y| {
                image::Rgb([(x % 256) as u8, (y % 256) as u8, (i * 60) as u8])
            });
            img.save(dir.path().join(format!("photo_{i}.jpg"))).unwrap();
        }

        let captures = crate::scanner::scan_directory(
            dir.path(),
            &photo_domain::FilterCriteria::default(),
            None,
        )
        .unwrap();
        assert_eq!(captures.len(), 3, "扫描应找到 3 个 capture");

        let cache = ThumbnailCache::new(dir.path().join("thumbs"));
        for capture in &captures {
            let primary = &capture.source_files[capture.primary_index];
            let bytes = cache.get_or_generate(primary, 220, None).unwrap();
            assert!(bytes.len() > 100, "缩略图字节数异常：{}", bytes.len());
            assert_eq!(&bytes[..2], &[0xFF, 0xD8], "应为 JPEG 头");
        }
    }

    #[test]
    fn test_scan_existing_keys_ignores_tmp_files() {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("0123456789abcdef.jpg"), b"a").unwrap();
        std::fs::write(dir.path().join("fedcba9876543210.jpg"), b"b").unwrap();
        std::fs::write(dir.path().join(".0123456789abcdef.jpg.1234.0.tmp"), b"tmp").unwrap();
        std::fs::write(dir.path().join(".hidden.jpg"), b"hidden").unwrap();
        std::fs::write(dir.path().join("other.tmp"), b"other").unwrap();
        std::fs::write(dir.path().join("readme.txt"), b"txt").unwrap();

        let cache = ThumbnailCache::new(dir.path().to_path_buf());
        let keys = cache.scan_existing_keys();
        assert_eq!(keys.len(), 2, "仅应收集正常 .jpg 缓存键: {keys:?}");
        assert!(keys.contains("0123456789abcdef.jpg"));
        assert!(keys.contains("fedcba9876543210.jpg"));
        assert_eq!(
            cache.path_for_key("0123456789abcdef.jpg"),
            dir.path().join("0123456789abcdef.jpg")
        );
    }

    #[test]
    fn test_get_or_generate_fast_thumb_atomic_and_reuses_cache() {
        let cache_dir = TempDir::new().unwrap();
        let img_dir = TempDir::new().unwrap();
        let img_path = img_dir.path().join("sample.jpg");
        let img = image::RgbImage::from_fn(640, 480, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 64])
        });
        img.save(&img_path).unwrap();
        let file_size = std::fs::metadata(&img_path).unwrap().len();

        let cache = ThumbnailCache::new(cache_dir.path().to_path_buf());
        let source = SourceFile {
            path: img_path,
            format: ImageFormat::Jpeg,
            file_size: Some(file_size),
        };

        // 未命中且已取消：直接返回 Cancelled 且不落盘
        let cancelled = AtomicBool::new(true);
        let err = cache
            .get_or_generate_fast_thumb(&source, 220, Some(&cancelled))
            .unwrap_err();
        assert!(matches!(err, ThumbnailError::Cancelled));

        let expected = cache.expected_path(&source, 220, "std");
        assert!(!expected.exists(), "取消后不应写入缓存文件");

        // 首次生成：原子写盘、无 .tmp 残留、输出合法 JPEG 且长边 ≤ 220
        let first = cache.get_or_generate_fast_thumb(&source, 220, None).unwrap();
        assert_eq!(&first[..2], &[0xFF, 0xD8]);
        let (w, h) = jpeg_dimensions(&first).expect("应能解析生成缩略图尺寸");
        assert!(w.max(h) <= 220, "长边应 ≤ 220，实际 {w}×{h}");
        assert!(expected.exists(), "预期缓存路径应存在");
        assert_eq!(cache.scan_existing_keys().len(), 1);

        let leftovers: Vec<String> = std::fs::read_dir(cache_dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "不应残留临时文件: {leftovers:?}");

        // 命中缓存：即使 cancel 为 true 也直接复用缓存字节
        let second = cache
            .get_or_generate_fast_thumb(&source, 220, Some(&cancelled))
            .unwrap();
        assert_eq!(first, second, "二次调用应直接复用磁盘缓存");
    }

    #[test]
    fn test_jpeg_dimensions_and_read_jpeg_dimensions() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("rect.jpg");
        let img = image::RgbImage::from_fn(321, 197, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 200])
        });
        let bytes = encode_rgb8_jpeg(&img, 85).unwrap();
        std::fs::write(&path, &bytes).unwrap();

        assert_eq!(jpeg_dimensions(&bytes), Some((321, 197)));
        assert_eq!(read_jpeg_dimensions(&path), Some((321, 197)));

        // 非法数据与不存在文件均返回 None
        assert_eq!(jpeg_dimensions(b"not a jpeg"), None);
        let bad_path = dir.path().join("bad.jpg");
        std::fs::write(&bad_path, b"not a jpeg").unwrap();
        assert_eq!(read_jpeg_dimensions(&bad_path), None);
        assert_eq!(read_jpeg_dimensions(&dir.path().join("missing.jpg")), None);
    }

    /// 往合法 JPEG 字节流 SOI（0xFF 0xD8）后注入带指定 Orientation 值的最小 EXIF APP1 段。
    fn inject_exif_orientation(jpeg: &[u8], orientation: u16) -> Vec<u8> {
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8], "输入必须以 JPEG SOI 开头");
        let orient_le = orientation.to_le_bytes();
        // APP1 payload = "Exif\0\0" (6) + TIFF header (8) + IFD0 count (2) + 1 entry (12) + next IFD (4) = 32 字节
        // APP1 segment length field 包含自身 2 字节 = 34 (0x0022)
        let app1: [u8; 36] = [
            0xFF, 0xE1, 0x00, 0x22, // APP1 marker + length 34
            b'E', b'x', b'i', b'f', 0x00, 0x00, // Exif header
            b'I', b'I', 0x2A, 0x00, 0x08, 0x00, 0x00, 0x00, // Little-endian TIFF header, IFD0 @ 8
            0x01, 0x00, // 1 IFD entry
            0x12, 0x01, // Tag 0x0112 (Orientation)
            0x03, 0x00, // Type SHORT (3)
            0x01, 0x00, 0x00, 0x00, // Count = 1
            orient_le[0], orient_le[1], 0x00, 0x00, // Value
            0x00, 0x00, 0x00, 0x00, // Next IFD = 0
        ];
        let mut out = Vec::with_capacity(jpeg.len() + app1.len());
        out.extend_from_slice(&jpeg[..2]);
        out.extend_from_slice(&app1);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    #[test]
    fn test_decode_for_recognition_scales_down_and_rejects_empty_and_other() {
        // 0 字节内存报错
        let err = decode_bytes_for_recognition(b"", 2048).unwrap_err();
        assert!(matches!(err, ThumbnailError::EmptyFile));

        let dir = TempDir::new().unwrap();
        // 0 字节文件报错
        let empty_jpg = dir.path().join("empty.jpg");
        std::fs::write(&empty_jpg, b"").unwrap();
        let err = decode_image_for_recognition(&empty_jpg, &ImageFormat::Jpeg, 2048).unwrap_err();
        assert!(matches!(err, ThumbnailError::EmptyFile));

        // ImageFormat::Other 返回明确错误
        let mp4 = dir.path().join("clip.mp4");
        std::fs::write(&mp4, b"not an image").unwrap();
        assert!(decode_image_for_recognition(&mp4, &ImageFormat::Other, 2048).is_err());

        // 超限 JPEG 等比缩放到长边 ≤ max_side
        let large_jpg = dir.path().join("large.jpg");
        let img = image::RgbImage::from_fn(1200, 600, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 96])
        });
        let bytes = encode_rgb8_jpeg(&img, 90).unwrap();
        std::fs::write(&large_jpg, &bytes).unwrap();
        let decoded = decode_image_for_recognition(&large_jpg, &ImageFormat::Jpeg, 400).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (400, 200));

        // 超限 PNG 同样等比缩放
        let large_png = dir.path().join("large.png");
        img.save(&large_png).unwrap();
        let decoded_png = decode_image_for_recognition(&large_png, &ImageFormat::Png, 300).unwrap();
        assert_eq!((decoded_png.width(), decoded_png.height()), (300, 150));
    }

    #[test]
    fn test_decode_bytes_for_recognition_applies_exif_orientation_6() {
        // 合成横向 240×120 图像：左上角象限（x < 120, y < 60）为纯红，其余为纯蓝。
        // 写入 EXIF Orientation = 6（顺时针旋转 90°）：
        // 旋正后应为竖向 120×240，原左上角红色块应落到旋正后的右上角区域（x >= 60, y < 120）。
        let raw_img = image::RgbImage::from_fn(240, 120, |x, y| {
            if x < 120 && y < 60 {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([0, 0, 255])
            }
        });
        let base_jpeg = encode_rgb8_jpeg(&raw_img, 95).unwrap();
        let oriented_jpeg = inject_exif_orientation(&base_jpeg, 6);

        // 1) zune-jpeg SIMD 路径（不触发 DCT 降采样：max_side = 2048）
        let full = decode_bytes_for_recognition(&oriented_jpeg, 2048).unwrap();
        assert_eq!(
            (full.width(), full.height()),
            (120, 240),
            "Orientation=6 旋正后宽高必须互换"
        );
        let rgb = full.to_rgb8();
        let top_right = rgb.get_pixel(90, 40);
        assert!(
            top_right[0] > 200 && top_right[2] < 50,
            "90° CW 旋正后右上角应为红色，实际 {top_right:?}"
        );
        let top_left = rgb.get_pixel(20, 40);
        assert!(
            top_left[2] > 200 && top_left[0] < 50,
            "90° CW 旋正后左上角应为蓝色，实际 {top_left:?}"
        );

        // 2) DCT 降采样 + 旋正路径（long_edge=240 >= 2 * 100）
        let scaled = decode_bytes_for_recognition(&oriented_jpeg, 100).unwrap();
        assert_eq!(
            (scaled.width(), scaled.height()),
            (50, 100),
            "缩放并按 Orientation=6 旋正后应为 50×100"
        );
        let scaled_rgb = scaled.to_rgb8();
        let sr = scaled_rgb.get_pixel(38, 20);
        assert!(
            sr[0] > 200 && sr[2] < 50,
            "DCT 降采样 + 90° CW 旋正后右上角应为红色，实际 {sr:?}"
        );
    }

    #[test]
    fn test_carry_over_cached_thumb_and_prune_cache_dir() {
        use std::time::{Duration, SystemTime};

        let tmp = tempfile::tempdir().unwrap();
        let src_cache = ThumbnailCache::new(tmp.path().join("import-thumbs"));
        let dst_cache = ThumbnailCache::new(tmp.path().join("dest/.pt/thumbs"));

        let src = SourceFile {
            path: tmp.path().join("card/a.jpg"),
            format: ImageFormat::Jpeg,
            file_size: Some(1234),
        };
        let dst = SourceFile {
            path: tmp.path().join("dest/a.jpg"),
            format: ImageFormat::Jpeg,
            file_size: Some(1234),
        };

        let src_thumb_path = src_cache.expected_path(&src, 440, "std");
        std::fs::write(&src_thumb_path, b"cached-jpeg-thumb").unwrap();

        assert!(carry_over_cached_thumb(&src_cache, &dst_cache, &src, &dst, 440, "std").unwrap());
        let dst_thumb_path = dst_cache.expected_path(&dst, 440, "std");
        assert_eq!(std::fs::read(&dst_thumb_path).unwrap(), b"cached-jpeg-thumb");
        // 目标已存在时幂等返回 false
        assert!(!carry_over_cached_thumb(&src_cache, &dst_cache, &src, &dst, 440, "std").unwrap());

        // 裁剪测试：按 mtime 从旧到新删至上限以内，且绝不触碰非 .jpg 关键文件
        let prune_dir = tmp.path().join("prune");
        std::fs::create_dir_all(&prune_dir).unwrap();
        let now = SystemTime::now();
        let protected = ["data.db", "config.toml", "note.txt", ".hidden.jpg", "user.tmp"];
        for name in protected {
            let p = prune_dir.join(name);
            std::fs::write(&p, vec![b'k'; 500]).unwrap();
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(now - Duration::from_secs(60 * 86_400));
        }
        // 超龄缓存 .tmp 应被清理
        let stale_tmp = prune_dir.join(".0000000000000001.jpg.123.0.tmp");
        std::fs::write(&stale_tmp, b"partial").unwrap();
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .open(&stale_tmp)
            .unwrap()
            .set_modified(now - Duration::from_secs(7200));

        for (idx, age_secs) in [(0, 200u64), (1, 100), (2, 10)] {
            let p = prune_dir.join(format!("{idx:016x}.jpg"));
            std::fs::write(&p, vec![b'x'; 100]).unwrap();
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(now - Duration::from_secs(age_secs));
        }
        let stats = prune_cache_dir(&prune_dir, 150, 30).unwrap();
        assert_eq!(stats.removed_files, 3);
        assert_eq!(stats.freed_bytes, 200 + 7);
        assert!(!stale_tmp.exists());
        assert!(!prune_dir.join(format!("{:016x}.jpg", 0)).exists());
        assert!(!prune_dir.join(format!("{:016x}.jpg", 1)).exists());
        assert!(prune_dir.join(format!("{:016x}.jpg", 2)).exists());
        for name in protected {
            assert!(prune_dir.join(name).is_file(), "非缓存文件 {name} 必须完整保留");
        }

        // 0 字节源缓存不衔接且 lazy 目标目录不创建
        let empty_dst_dir = tmp.path().join("never_created/.pt/thumbs");
        let empty_dst_cache = ThumbnailCache::lazy(empty_dst_dir.clone());
        let empty_src = SourceFile {
            path: tmp.path().join("card/empty.jpg"),
            format: ImageFormat::Jpeg,
            file_size: Some(0),
        };
        std::fs::write(src_cache.expected_path(&empty_src, 440, "std"), b"").unwrap();
        assert!(
            !carry_over_cached_thumb(&src_cache, &empty_dst_cache, &empty_src, &dst, 440, "std")
                .unwrap()
        );
        assert!(!empty_dst_dir.exists());
    }

    #[test]
    fn test_stable_cache_key_deterministic_and_separator_invariant() {
        let cache = ThumbnailCache::lazy(PathBuf::from("/unused"));
        let unix = SourceFile {
            path: PathBuf::from("photos/2026/a.jpg"),
            format: ImageFormat::Jpeg,
            file_size: Some(12345),
        };
        let win_sep = SourceFile {
            path: PathBuf::from("photos\\2026\\a.jpg"),
            format: ImageFormat::Jpeg,
            file_size: Some(12345),
        };
        let k1 = cache.cache_key(&unix, 440, "std");
        let k2 = cache.cache_key(&win_sep, 440, "std");
        assert_eq!(k1, k2, "路径分隔符归一化后缓存键必须一致");
        assert_eq!(k1.len(), 20, "缓存键应保持 16 位十六进制 + .jpg");
        assert!(k1.ends_with(".jpg"));
    }
}
