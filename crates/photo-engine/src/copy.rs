//! 「保存到电脑」引擎：把选中的照片（可选带上配对的 RAW）复制到目标目录。
//!
//! 设计要点：
//! - 保留源目录结构：CopyItem.relative 是源文件相对扫描根 root 的路径，
//!   目标路径 = dest_root.join(relative)。
//! - 绝不静默覆盖：目标已有同名文件时，内容相同则跳过；内容不同则改名
//!   name_1.ext（再冲突 _2、_3…），最终提交用 persist_noclobber 兜底，
//!   与他人并发也不会盖掉已存在文件。
//! - 先写临时文件再改名：目标同目录写带 .tmp 后缀的临时文件，成功后再提交；
//!   任何失败/取消都由 NamedTempFile 的 RAII 清理，目标位置不会留半个成品。
//! - 单文件失败不中断整批：失败记进 CopyReport.failed（含错误文本），继续下一个。
//!
//! 说明：build_copy_plan 的 entries 里的 Option<i64> 是拍摄时间戳，第一版不参与
//! 路径组织（签名保留），留给后续「按日期归档」（如 YYYY/MM/DD 子目录）用。

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use thiserror::Error;

/// 复制计划构建/执行错误
#[derive(Error, Debug)]
pub enum CopyError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    /// 源文件不在扫描根 root 之下，无法得到相对路径（拒绝跨目录猜测）
    #[error("源文件不在根目录下: {0}")]
    OutsideRoot(PathBuf),
    /// 源路径没有可用的相对路径（例如等于根目录本身）
    #[error("源路径无效: {0}")]
    InvalidSource(PathBuf),
}

/// 复制条目类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyItemKind {
    /// 主照片（用户选中的那张）
    Primary,
    /// 与主照片配对的同目录同 stem RAW
    RawPair,
}

/// 计划中的一条复制条目
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyItem {
    /// 源文件绝对/实际路径
    pub source: PathBuf,
    /// 源文件相对扫描根 root 的路径，用于在目标目录保留原目录结构
    pub relative: PathBuf,
    /// 主照片还是配对的 RAW
    pub kind: CopyItemKind,
    /// 源文件字节数（构建计划时读取）
    pub size: u64,
}

/// 构建复制计划的选项
#[derive(Debug, Clone)]
pub struct CopyOptions {
    /// 目标根目录
    pub dest_root: PathBuf,
    /// 是否为主照片配对 RAW
    pub pair_raw: bool,
}

/// 复制计划
#[derive(Debug, Clone)]
pub struct CopyPlan {
    /// 全部待复制条目（主照片在前，其 RAW 配对紧随）
    pub items: Vec<CopyItem>,
    /// 全部条目字节数合计
    pub total_bytes: u64,
    /// 目标已存在同名文件、且大小不同（执行时会改名 _1，绝不覆盖）的数量。
    /// 与 skipped_same 互斥：大小相同的那部分计入 skipped_same。
    pub conflicts: usize,
    /// 目标已存在同名文件、且大小相同（快速判为内容相同，执行时会跳过）的数量
    pub skipped_same: usize,
    /// 目标根目录。
    ///
    /// 冻结接口里 execute_copy_plan 只接收 &CopyPlan，没有目标目录参数，
    /// 因此目标根必须随计划携带，否则执行阶段无从得知写到哪里。
    pub dest_root: PathBuf,
}

/// 复制进度（每个条目处理结束后回调一次）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyProgress {
    /// 已处理条目数（成功复制 + 跳过 + 失败）
    pub done: usize,
    /// 计划条目总数
    pub total: usize,
    /// 已实际写入的字节数（跳过/失败不计）
    pub bytes_done: u64,
    /// 当前条目文件名（不含目录）
    pub current: String,
}

/// 复制结果
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CopyReport {
    /// 实际写出的目标路径（发生冲突时是改名后的 name_1.ext）
    pub copied: Vec<PathBuf>,
    /// 目标已有同名且内容相同、被跳过的目标路径
    pub skipped: Vec<PathBuf>,
    /// 失败条目（目标路径, 错误文本）
    pub failed: Vec<(PathBuf, String)>,
    /// 是否被取消（已复制完的文件保留，不做回滚）
    pub cancelled: bool,
}

/// 目标路径已存在（含悬挂符号链接——绝不覆盖任何已占用的名字）
fn is_occupied(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// 目标路径是常规文件时返回其字节数；目录 / 悬挂符号链接返回 None
fn regular_file_len(path: &Path) -> Option<u64> {
    std::fs::metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len())
}

/// 计算 source 相对 root 的路径；不在 root 下时报错，绝不猜目录
fn relative_to_root(source: &Path, root: &Path) -> Result<PathBuf, CopyError> {
    let relative = source
        .strip_prefix(root)
        .map_err(|_| CopyError::OutsideRoot(source.to_path_buf()))?;
    if relative.as_os_str().is_empty() {
        return Err(CopyError::InvalidSource(source.to_path_buf()));
    }
    Ok(relative.to_path_buf())
}

#[cfg(test)]
thread_local! {
    static RAW_PAIR_READ_DIR_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// 同目录 RAW 配对索引缓存：每个父目录只扫描一次 `read_dir`，
/// 把大目录配对从 O(N×M) 降为 O(N+M)，且先按扩展名过滤并用 `entry.file_type()` 避免多余 stat。
struct RawPairCache {
    dirs: HashMap<PathBuf, HashMap<OsString, Vec<PathBuf>>>,
}

impl RawPairCache {
    fn new() -> Self {
        Self {
            dirs: HashMap::new(),
        }
    }

    /// 在同一目录（绝不跨目录）查找与 source 同 stem 的 RAW 文件。
    ///
    /// RAW 扩展名白名单复用 photo_domain::ImageFormat::is_raw_extension，不另写一份。
    /// 同目录有多个候选时按路径排序取第一个，结果确定；source 自身不算配对对象。
    fn find_pair(&mut self, source: &Path) -> Option<PathBuf> {
        let parent = source.parent()?;
        let stem = source.file_stem()?;
        if !self.dirs.contains_key(parent) {
            #[cfg(test)]
            RAW_PAIR_READ_DIR_CALLS.with(|c| c.set(c.get() + 1));
            let mut by_stem: HashMap<OsString, Vec<PathBuf>> = HashMap::new();
            if let Ok(read_dir) = std::fs::read_dir(parent) {
                for entry in read_dir.flatten() {
                    let path = entry.path();
                    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
                    if !photo_domain::ImageFormat::is_raw_extension(ext) {
                        continue;
                    }
                    let is_file = match entry.file_type() {
                        Ok(ft) if ft.is_file() => true,
                        Ok(ft) if ft.is_symlink() => path.is_file(),
                        Ok(_) => false,
                        Err(_) => path.is_file(),
                    };
                    if !is_file {
                        continue;
                    }
                    if let Some(raw_stem) = path.file_stem() {
                        by_stem.entry(raw_stem.to_os_string()).or_default().push(path);
                    }
                }
            }
            for hits in by_stem.values_mut() {
                hits.sort();
            }
            self.dirs.insert(parent.to_path_buf(), by_stem);
        }
        self.dirs
            .get(parent)?
            .get(stem)?
            .iter()
            .find(|p| p.as_path() != source)
            .cloned()
    }
}

/// 构建复制计划：解析相对路径、配对 RAW、统计目标冲突。
pub fn build_copy_plan(
    entries: &[(PathBuf, Option<i64>)],
    root: &Path,
    options: &CopyOptions,
) -> Result<CopyPlan, CopyError> {
    let mut items = Vec::with_capacity(entries.len());
    let mut raw_cache = RawPairCache::new();
    for (source, _timestamp) in entries {
        // 拍摄时间戳第一版不参与路径组织，留给「按日期归档」。
        let relative = relative_to_root(source, root)?;
        let size = std::fs::metadata(source)?.len();
        items.push(CopyItem {
            source: source.clone(),
            relative,
            kind: CopyItemKind::Primary,
            size,
        });
        if options.pair_raw {
            if let Some(raw) = raw_cache.find_pair(source) {
                let raw_relative = relative_to_root(&raw, root)?;
                let raw_size = std::fs::metadata(&raw)?.len();
                items.push(CopyItem {
                    source: raw,
                    relative: raw_relative,
                    kind: CopyItemKind::RawPair,
                    size: raw_size,
                });
            }
        }
    }

    let total_bytes = items.iter().map(|i| i.size).sum();
    let mut conflicts = 0usize;
    let mut skipped_same = 0usize;
    // 目标根目录不存在时，底下不可能有任何同名文件，跳过全部目标 stat。
    if std::fs::symlink_metadata(&options.dest_root).is_ok() {
        for item in &items {
            let dest = options.dest_root.join(&item.relative);
            if let Ok(link_meta) = std::fs::symlink_metadata(&dest) {
                // 用文件大小做快速判断：相同 → 预计跳过；不同（或不是常规文件）→ 冲突改名。
                // 执行阶段再做逐字节完整比对。
                let existing_len = if link_meta.is_file() {
                    Some(link_meta.len())
                } else if link_meta.file_type().is_symlink() {
                    regular_file_len(&dest)
                } else {
                    None
                };
                if existing_len == Some(item.size) {
                    skipped_same += 1;
                } else {
                    conflicts += 1;
                }
            }
        }
    }

    Ok(CopyPlan {
        items,
        total_bytes,
        conflicts,
        skipped_same,
        dest_root: options.dest_root.clone(),
    })
}

/// 单文件写入结果
enum CopyOutcome {
    /// 已写出指定字节数
    Copied(u64),
    /// 复制途中被取消（临时文件由调用方清理）
    Cancelled,
}

/// 分块复制，途中定期检查取消；取消时返回 Cancelled
fn copy_stream(
    reader: &mut std::fs::File,
    writer: &mut std::fs::File,
    cancel: &AtomicBool,
) -> std::io::Result<CopyOutcome> {
    let mut buf = vec![0u8; 256 * 1024];
    let mut written = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(CopyOutcome::Cancelled);
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
        written += n as u64;
    }
    Ok(CopyOutcome::Copied(written))
}

/// 把 reader 尽量填满 buf，返回实际读到的字节数（0 = EOF）
fn read_up_to(reader: &mut std::fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// 完整内容比对：先比大小，再分块逐字节比。任一文件不是常规文件或读失败返回错误。
pub(crate) fn files_equal(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (ma, mb) = (std::fs::metadata(a)?, std::fs::metadata(b)?);
    if !ma.is_file() || !mb.is_file() || ma.len() != mb.len() {
        return Ok(false);
    }
    let mut fa = std::fs::File::open(a)?;
    let mut fb = std::fs::File::open(b)?;
    let mut ba = vec![0u8; 64 * 1024];
    let mut bb = vec![0u8; 64 * 1024];
    loop {
        let na = read_up_to(&mut fa, &mut ba)?;
        let nb = read_up_to(&mut fb, &mut bb)?;
        if na != nb {
            return Ok(false);
        }
        if na == 0 {
            return Ok(true);
        }
        if ba[..na] != bb[..nb] {
            return Ok(false);
        }
    }
}

/// 目标已存在时挑选不冲突的改名路径：stem_1.ext、stem_2.ext…
pub(crate) fn unique_dest(dest: &Path) -> PathBuf {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let stem = dest
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let ext = dest.extension().map(|e| e.to_string_lossy().into_owned());
    let mut n = 1u32;
    loop {
        let name = match &ext {
            Some(e) => format!("{stem}_{n}.{e}"),
            None => format!("{stem}_{n}"),
        };
        let candidate = parent.join(name);
        if !is_occupied(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// 复制单个文件到最终路径：
/// - 父目录不存在则创建；
/// - 先写目标同目录的 .tmp 临时文件，成功后再改名（persist_noclobber 绝不覆盖）；
/// - 复制途中取消 / 出错时临时文件由 RAII 删除。
fn write_one(
    source: &Path,
    dest: &Path,
    cancel: &AtomicBool,
) -> Result<CopyOutcome, CopyError> {
    let mut src = std::fs::File::open(source)?;
    let metadata = src.metadata()?;
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;

    let mut staging = tempfile::Builder::new()
        .prefix(".pt-copy-")
        .suffix(".tmp")
        .tempfile_in(parent)?;
    let copied = match copy_stream(&mut src, staging.as_file_mut(), cancel)? {
        CopyOutcome::Copied(n) => n,
        CopyOutcome::Cancelled => return Ok(CopyOutcome::Cancelled),
    };
    // 源文件复制期间被截断/替换时不要提交半个不一致的副本
    if copied != metadata.len() || src.metadata()?.len() != metadata.len() {
        return Err(CopyError::Io(std::io::Error::new(
            ErrorKind::InvalidData,
            "复制期间源文件大小发生变化",
        )));
    }
    // 尽量保留权限；Windows 的 persist 会清 READONLY，跳过（与 ops.rs 同口径）。
    #[cfg(not(windows))]
    staging.as_file().set_permissions(metadata.permissions())?;
    staging.as_file().sync_all()?;
    staging
        .persist_noclobber(dest)
        .map_err(|e| CopyError::Io(e.error))?;
    Ok(CopyOutcome::Copied(copied))
}

/// 执行复制计划。单文件失败不中断整批；cancel 置位时停止，已复制的文件保留。
///
/// 进度回调在每个条目处理结束（成功复制 / 跳过 / 失败）后调用一次，done 为已处理条目数；
/// 被取消的那一条不再回调。
pub fn execute_copy_plan<F: FnMut(&CopyProgress)>(
    plan: &CopyPlan,
    cancel: &AtomicBool,
    mut progress: F,
) -> CopyReport {
    let mut report = CopyReport::default();
    let total = plan.items.len();
    let mut done = 0usize;
    let mut bytes_done = 0u64;

    for item in &plan.items {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        let dest = plan.dest_root.join(&item.relative);
        let current = item
            .source
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();

        let target = if is_occupied(&dest) {
            match files_equal(&item.source, &dest) {
                Ok(true) => {
                    // 内容完全相同 → 跳过，绝不重写
                    report.skipped.push(dest);
                    done += 1;
                    progress(&CopyProgress { done, total, bytes_done, current });
                    continue;
                }
                // 内容不同（或目标不是可读常规文件）→ 改名，绝不覆盖
                Ok(false) | Err(_) => unique_dest(&dest),
            }
        } else {
            dest
        };

        match write_one(&item.source, &target, cancel) {
            Ok(CopyOutcome::Copied(n)) => {
                report.copied.push(target);
                bytes_done += n;
            }
            Ok(CopyOutcome::Cancelled) => {
                report.cancelled = true;
                break;
            }
            Err(e) => {
                report.failed.push((target, e.to_string()));
            }
        }
        done += 1;
        progress(&CopyProgress { done, total, bytes_done, current });
    }

    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    /// 写文件（自动建父目录）
    fn write_file(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, bytes).unwrap();
    }

    fn read_file(path: &Path) -> Vec<u8> {
        std::fs::read(path).unwrap()
    }

    fn options(dest_root: &Path, pair_raw: bool) -> CopyOptions {
        CopyOptions {
            dest_root: dest_root.to_path_buf(),
            pair_raw,
        }
    }

    /// 统计目录下的 .tmp 残留（非递归，测试目标目录都是平的）
    fn count_tmp_files(dir: &Path) -> usize {
        std::fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| e.path().extension().map(|x| x == "tmp").unwrap_or(false))
                    .count()
            })
            .unwrap_or(0)
    }

    #[test]
    fn test_build_copy_plan_pairs_raw_in_same_dir() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let jpg = root.join("a.jpg");
        let raw = root.join("a.NEF");
        write_file(&jpg, b"jpeg");
        write_file(&raw, b"raw-data-1234");

        let plan = build_copy_plan(&[(jpg.clone(), None)], root, &options(&root.join("out"), true))
            .unwrap();

        assert_eq!(plan.items.len(), 2);
        assert_eq!(plan.items[0].kind, CopyItemKind::Primary);
        assert_eq!(plan.items[0].source, jpg);
        assert_eq!(plan.items[0].relative, PathBuf::from("a.jpg"));
        assert_eq!(plan.items[1].kind, CopyItemKind::RawPair);
        assert_eq!(plan.items[1].source, raw);
        assert_eq!(plan.items[1].relative, PathBuf::from("a.NEF"));
        assert_eq!(plan.total_bytes, 4 + "raw-data-1234".len() as u64);
    }

    #[test]
    fn test_build_copy_plan_no_raw_pair_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("a.jpg"), b"jpeg");

        let plan = build_copy_plan(
            &[(root.join("a.jpg"), None)],
            root,
            &options(&root.join("out"), true),
        )
        .unwrap();

        assert_eq!(plan.items.len(), 1);
        assert_eq!(plan.items[0].kind, CopyItemKind::Primary);
    }

    #[test]
    fn test_build_copy_plan_ignores_raw_in_other_dir() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let jpg = root.join("a.jpg");
        write_file(&jpg, b"jpeg");
        // 同 stem 的 RAW 在子目录里：绝不跨目录猜
        write_file(&root.join("sub").join("a.NEF"), b"raw");

        let plan = build_copy_plan(&[(jpg, None)], root, &options(&root.join("out"), true)).unwrap();

        assert_eq!(plan.items.len(), 1);
        assert_eq!(plan.items[0].kind, CopyItemKind::Primary);
    }

    #[test]
    fn test_build_copy_plan_does_not_pair_raw_to_itself() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let raw = root.join("a.NEF");
        write_file(&raw, b"raw");

        let plan = build_copy_plan(&[(raw, None)], root, &options(&root.join("out"), true)).unwrap();

        assert_eq!(plan.items.len(), 1);
        assert_eq!(plan.items[0].kind, CopyItemKind::Primary);
    }

    #[test]
    fn test_build_copy_plan_relative_preserves_subdir() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let nested = root.join("sub").join("a.jpg");
        write_file(&nested, b"jpeg");

        let plan = build_copy_plan(&[(nested, None)], root, &options(&root.join("out"), false))
            .unwrap();

        assert_eq!(plan.items[0].relative, PathBuf::from("sub/a.jpg"));
    }

    #[test]
    fn test_build_copy_plan_rejects_source_outside_root() {
        let root_dir = tempfile::tempdir().unwrap();
        let other_dir = tempfile::tempdir().unwrap();
        let outside = other_dir.path().join("a.jpg");
        write_file(&outside, b"jpeg");

        let err = build_copy_plan(
            &[(outside.clone(), None)],
            root_dir.path(),
            &options(&root_dir.path().join("out"), false),
        )
        .unwrap_err();

        assert!(matches!(err, CopyError::OutsideRoot(p) if p == outside));
    }

    #[test]
    fn test_build_copy_plan_marks_same_size_as_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("a.jpg"), b"hello");
        // 目标同名、大小相同（内容不同）→ 计划里按大小快速判为跳过
        write_file(&root.join("out").join("a.jpg"), b"world");

        let plan = build_copy_plan(
            &[(root.join("a.jpg"), None)],
            root,
            &options(&root.join("out"), false),
        )
        .unwrap();

        assert_eq!(plan.skipped_same, 1);
        assert_eq!(plan.conflicts, 0);
    }

    #[test]
    fn test_build_copy_plan_marks_different_size_as_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("a.jpg"), b"hello");
        write_file(&root.join("out").join("a.jpg"), b"hi");

        let plan = build_copy_plan(
            &[(root.join("a.jpg"), None)],
            root,
            &options(&root.join("out"), false),
        )
        .unwrap();

        assert_eq!(plan.conflicts, 1);
        assert_eq!(plan.skipped_same, 0);
    }

    #[test]
    fn test_build_copy_plan_ignores_timestamp() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("a.jpg"), b"jpeg");

        let with_ts = build_copy_plan(
            &[(root.join("a.jpg"), Some(1_700_000_000))],
            root,
            &options(&root.join("out"), false),
        )
        .unwrap();
        let without_ts = build_copy_plan(
            &[(root.join("a.jpg"), None)],
            root,
            &options(&root.join("out"), false),
        )
        .unwrap();

        assert_eq!(with_ts.items, without_ts.items);
        assert_eq!(with_ts.total_bytes, without_ts.total_bytes);
    }

    #[test]
    fn test_execute_copy_plan_copies_and_creates_parent_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("sub").join("a.jpg"), b"jpeg-bytes");
        let dest_root = root.join("out");

        let plan = build_copy_plan(
            &[(root.join("sub").join("a.jpg"), None)],
            root,
            &options(&dest_root, false),
        )
        .unwrap();
        let report = execute_copy_plan(&plan, &AtomicBool::new(false), |_p| {});

        let dest = dest_root.join("sub").join("a.jpg");
        assert_eq!(report.copied, vec![dest.clone()]);
        assert!(report.skipped.is_empty());
        assert!(report.failed.is_empty());
        assert!(!report.cancelled);
        assert_eq!(read_file(&dest), b"jpeg-bytes");
        assert_eq!(count_tmp_files(dest.parent().unwrap()), 0);
    }

    #[test]
    fn test_execute_copy_plan_skips_identical_destination() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("a.jpg"), b"same-bytes");
        let dest_root = root.join("out");
        let dest = dest_root.join("a.jpg");
        write_file(&dest, b"same-bytes");

        let plan = build_copy_plan(
            &[(root.join("a.jpg"), None)],
            root,
            &options(&dest_root, false),
        )
        .unwrap();
        assert_eq!(plan.skipped_same, 1);

        let report = execute_copy_plan(&plan, &AtomicBool::new(false), |_p| {});

        assert_eq!(report.skipped, vec![dest.clone()]);
        assert!(report.copied.is_empty());
        assert!(!report.cancelled);
        // 原文件一字未动
        assert_eq!(read_file(&dest), b"same-bytes");
    }

    #[test]
    fn test_execute_copy_plan_renames_on_content_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("a.jpg"), b"new-data");
        let dest_root = root.join("out");
        let old_dest = dest_root.join("a.jpg");
        write_file(&old_dest, b"old");

        let plan = build_copy_plan(
            &[(root.join("a.jpg"), None)],
            root,
            &options(&dest_root, false),
        )
        .unwrap();
        let report = execute_copy_plan(&plan, &AtomicBool::new(false), |_p| {});

        assert_eq!(report.copied.len(), 1);
        assert_eq!(report.copied[0].file_name().unwrap(), "a_1.jpg");
        // 同名旧文件字节不变
        assert_eq!(read_file(&old_dest), b"old");
        assert_eq!(read_file(&report.copied[0]), b"new-data");
    }

    #[test]
    fn test_execute_copy_plan_full_compare_beats_size_hint() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("a.jpg"), b"AAAA");
        let dest_root = root.join("out");
        let old_dest = dest_root.join("a.jpg");
        write_file(&old_dest, b"BBBB");

        let plan = build_copy_plan(
            &[(root.join("a.jpg"), None)],
            root,
            &options(&dest_root, false),
        )
        .unwrap();
        // 大小相同 → 计划按快速判断计入 skipped_same
        assert_eq!(plan.skipped_same, 1);

        let report = execute_copy_plan(&plan, &AtomicBool::new(false), |_p| {});

        // 但执行时完整比对发现内容不同 → 改名复制，绝不覆盖
        assert!(report.skipped.is_empty());
        assert_eq!(report.copied.len(), 1);
        assert_eq!(report.copied[0].file_name().unwrap(), "a_1.jpg");
        assert_eq!(read_file(&old_dest), b"BBBB");
    }

    #[test]
    fn test_execute_copy_plan_bumps_suffix_for_repeated_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("a.jpg"), b"new");
        let dest_root = root.join("out");
        write_file(&dest_root.join("a.jpg"), b"one");
        write_file(&dest_root.join("a_1.jpg"), b"two");

        let plan = build_copy_plan(
            &[(root.join("a.jpg"), None)],
            root,
            &options(&dest_root, false),
        )
        .unwrap();
        let report = execute_copy_plan(&plan, &AtomicBool::new(false), |_p| {});

        assert_eq!(report.copied.len(), 1);
        assert_eq!(report.copied[0].file_name().unwrap(), "a_2.jpg");
        assert_eq!(read_file(&dest_root.join("a.jpg")), b"one");
        assert_eq!(read_file(&dest_root.join("a_1.jpg")), b"two");
        assert_eq!(read_file(&report.copied[0]), b"new");
    }

    #[test]
    fn test_execute_copy_plan_progress_reports_each_item() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for name in ["a.jpg", "b.jpg", "c.jpg"] {
            write_file(&root.join(name), name.as_bytes());
        }
        let entries: Vec<(PathBuf, Option<i64>)> = ["a.jpg", "b.jpg", "c.jpg"]
            .iter()
            .map(|n| (root.join(n), None))
            .collect();
        let plan = build_copy_plan(&entries, root, &options(&root.join("out"), false)).unwrap();

        let mut seen: Vec<(usize, usize, u64, String)> = Vec::new();
        let report = execute_copy_plan(&plan, &AtomicBool::new(false), |p| {
            seen.push((p.done, p.total, p.bytes_done, p.current.clone()));
        });

        assert_eq!(report.copied.len(), 3);
        assert_eq!(seen.len(), 3, "每个条目结束都应回调一次");
        // done 递增、total 恒定
        assert_eq!(seen.iter().map(|s| s.0).collect::<Vec<_>>(), vec![1, 2, 3]);
        assert!(seen.iter().all(|s| s.1 == 3));
        // bytes_done 单调不减，末次等于全部字节
        assert!(seen.windows(2).all(|w| w[0].2 <= w[1].2));
        assert_eq!(seen.last().unwrap().2, plan.total_bytes);
        // current 是各自文件名
        assert_eq!(
            seen.iter().map(|s| s.3.as_str()).collect::<Vec<_>>(),
            vec!["a.jpg", "b.jpg", "c.jpg"]
        );
    }

    #[test]
    fn test_execute_copy_plan_cancel_before_start_marks_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("a.jpg"), b"jpeg");
        let dest_root = root.join("out");
        let plan = build_copy_plan(
            &[(root.join("a.jpg"), None)],
            root,
            &options(&dest_root, false),
        )
        .unwrap();

        let cancel = AtomicBool::new(true);
        let report = execute_copy_plan(&plan, &cancel, |_p| {});

        assert!(report.cancelled);
        assert!(report.copied.is_empty());
        assert!(report.skipped.is_empty());
        assert!(report.failed.is_empty());
        assert!(!dest_root.exists(), "取消前一个文件都不该写出");
    }

    #[test]
    fn test_execute_copy_plan_cancel_between_items_keeps_copied() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("a.jpg"), b"aaaa");
        write_file(&root.join("b.jpg"), b"bbbb");
        let entries: Vec<(PathBuf, Option<i64>)> =
            vec![(root.join("a.jpg"), None), (root.join("b.jpg"), None)];
        let dest_root = root.join("out");
        let plan = build_copy_plan(&entries, root, &options(&dest_root, false)).unwrap();

        let cancel = AtomicBool::new(false);
        let report = execute_copy_plan(&plan, &cancel, |p| {
            if p.done == 1 {
                cancel.store(true, Ordering::Relaxed);
            }
        });

        assert!(report.cancelled);
        // 第一个文件已完成，保留不回滚
        assert_eq!(report.copied.len(), 1);
        assert_eq!(report.copied[0].file_name().unwrap(), "a.jpg");
        assert!(report.copied[0].exists());
        // 第二个文件没动
        assert!(!dest_root.join("b.jpg").exists());
        assert_eq!(count_tmp_files(&dest_root), 0, "取消后不留临时文件");
    }

    #[test]
    fn test_execute_copy_plan_records_failure_and_continues() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("a.jpg"), b"aaaa");
        write_file(&root.join("b.jpg"), b"bbbb");
        let entries: Vec<(PathBuf, Option<i64>)> =
            vec![(root.join("a.jpg"), None), (root.join("b.jpg"), None)];
        let dest_root = root.join("out");
        let plan = build_copy_plan(&entries, root, &options(&dest_root, false)).unwrap();

        // 计划已建好后再让第一个源失踪：执行应记失败并继续复制第二个
        std::fs::remove_file(root.join("a.jpg")).unwrap();

        let report = execute_copy_plan(&plan, &AtomicBool::new(false), |_p| {});

        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].0, dest_root.join("a.jpg"));
        assert!(!report.failed[0].1.is_empty());
        assert_eq!(report.copied, vec![dest_root.join("b.jpg")]);
        assert_eq!(read_file(&dest_root.join("b.jpg")), b"bbbb");
        assert_eq!(count_tmp_files(&dest_root), 0, "失败后不留临时文件");
    }

    #[test]
    fn test_build_copy_plan_scans_each_parent_dir_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let sub_a = root.join("108_PANA");
        let sub_b = root.join("109_PANA");
        let mut entries = Vec::new();
        for (sub, count) in [(&sub_a, 80usize), (&sub_b, 40usize)] {
            for i in 0..count {
                let jpg = sub.join(format!("P{i:04}.JPG"));
                let raw = sub.join(format!("P{i:04}.RW2"));
                write_file(&jpg, b"jpg!");
                write_file(&raw, b"raw-data");
                entries.push((jpg, None));
            }
        }
        // 多候选同 stem 时保持按路径字典序确定性选取（ARW < RW2）
        write_file(&sub_a.join("P0000.ARW"), b"arw");

        let dest_root = root.join("out");
        RAW_PAIR_READ_DIR_CALLS.with(|c| c.set(0));
        let plan = build_copy_plan(&entries, root, &options(&dest_root, true)).unwrap();
        let dir_scans = RAW_PAIR_READ_DIR_CALLS.with(|c| c.get());

        assert_eq!(plan.items.len(), 240, "120 组 JPG+RAW 共 240 个文件");
        let p0000_raw = plan
            .items
            .iter()
            .find(|it| it.kind == CopyItemKind::RawPair && it.source.starts_with(&sub_a))
            .unwrap();
        assert_eq!(p0000_raw.source, sub_a.join("P0000.ARW"));
        assert_eq!(
            dir_scans, 2,
            "2 个父目录各只需扫描 1 次，避免 O(N×M) 目录遍历，实际扫描 {dir_scans} 次"
        );
    }
}
