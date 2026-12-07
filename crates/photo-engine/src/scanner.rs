use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use thiserror::Error;
use walkdir::WalkDir;

use photo_domain::{Capture, FilterCriteria, ImageFormat, SourceFile};
use crate::exif::CaptureDate;

#[derive(Error, Debug)]
pub enum ScanError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

/// 流式导入扫描产出的单文件快照（一次遍历拿全文件大小、mtime、快速拍摄日、符号链接与 XMP sidecar）。
#[derive(Debug, Clone)]
pub struct ScannedImportFile {
    pub path: PathBuf,
    pub file_name: String,
    pub size: u64,
    pub format: ImageFormat,
    pub mtime_secs: i64,
    pub capture_date: Option<CaptureDate>,
    pub is_symlink: bool,
    pub xmp_sidecar: Option<PathBuf>,
}

/// 同目录查找与照片关联的 `.xmp` sidecar（支持 `<stem>.xmp` / `<stem>.XMP` / `<filename>.xmp` / `<filename>.XMP`）。
pub fn find_xmp_sidecar(photo: &Path) -> Option<PathBuf> {
    let parent = photo.parent()?;
    let stem = photo.file_stem()?.to_string_lossy();
    let file_name = photo.file_name()?.to_string_lossy();
    for cand_name in [
        format!("{stem}.xmp"),
        format!("{stem}.XMP"),
        format!("{file_name}.xmp"),
        format!("{file_name}.XMP"),
    ] {
        let cand = parent.join(cand_name);
        if std::fs::symlink_metadata(&cand)
            .map(|m| m.file_type().is_file())
            .unwrap_or(false)
        {
            return Some(cand);
        }
    }
    None
}

/// 可取消的流式导入目录扫描：
/// - 用 `WalkDir::filter_entry` 在目录层直接剪枝 `.pt/` 缓存目录；
/// - 逐文件检查 `cancel`，取消后立刻停止遍历；
/// - 不跟随符号链接读头（仅标记 `is_symlink = true` 交由上层跳过或提示）；
/// - 顺手关联同目录 `.xmp` sidecar 并通过 64KB 头部快读提取 `capture_date`（失败回退 `mtime`）；
/// - 每累积 `batch_size` 条立即回调 `on_batch`，实现千张卡秒出首屏。
pub fn scan_import_streaming(
    root: &Path,
    recursive: bool,
    cancel: &AtomicBool,
    batch_size: usize,
    mut on_batch: impl FnMut(Vec<ScannedImportFile>),
) -> Result<usize, ScanError> {
    // 先校验根目录可读，尽早暴露权限/不存在错误
    let _ = std::fs::read_dir(root)?;
    let batch_cap = batch_size.max(1);
    let mut batch = Vec::with_capacity(batch_cap);
    let mut total = 0usize;

    let mut walker = WalkDir::new(root);
    if !recursive {
        walker = walker.max_depth(1);
    }

    let iter = walker
        .into_iter()
        .filter_entry(|entry| entry.depth() == 0 || entry.file_name() != ".pt");

    for entry in iter.filter_map(|e| e.ok()) {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let ft = entry.file_type();
        let is_symlink = ft.is_symlink();
        let path = entry.path();
        if !ft.is_file() && !(is_symlink && path.is_file()) {
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if path.file_stem().is_none() {
            continue;
        }
        let ext_lower = ext.to_lowercase();
        let Some(format) = ImageFormat::from_extension(&ext_lower) else {
            continue;
        };
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();

        let (size, mtime_secs) = if is_symlink {
            let meta = std::fs::symlink_metadata(path).ok();
            let sz = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let mt = meta
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            (sz, mt)
        } else {
            let meta = entry.metadata().ok();
            let sz = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let mt = meta
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            (sz, mt)
        };

        let capture_date = if is_symlink {
            None
        } else {
            crate::exif::read_capture_date_fast(path, &format)
                .or_else(|| crate::exif::capture_date_from_mtime(mtime_secs))
        };
        let xmp_sidecar = if is_symlink {
            None
        } else {
            find_xmp_sidecar(path)
        };

        batch.push(ScannedImportFile {
            path: path.to_path_buf(),
            file_name,
            size,
            format,
            mtime_secs,
            capture_date,
            is_symlink,
            xmp_sidecar,
        });
        total += 1;

        if batch.len() >= batch_cap {
            on_batch(std::mem::replace(&mut batch, Vec::with_capacity(batch_cap)));
        }
    }

    if !batch.is_empty() && !cancel.load(Ordering::Relaxed) {
        on_batch(batch);
    }

    Ok(total)
}

/// 扫描选项（默认全关 = 与历史行为一致）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanOptions {
    /// 跳过 RAW：可用性判据在调用方（见 `removable::drive_of_path`）——
    /// 可移动设备（SD 卡 / CF / CFexpress / 读卡器）上默认打开，避免在慢卡上
    /// 为「多只是 JPG 备份」的 RAW 付解码与缩略图代价（用户口径：卡上只预览 JPG）。
    pub skip_raw: bool,
}

impl ScanOptions {
    /// 跳过 RAW 的扫描选项
    pub fn skipping_raw() -> Self {
        Self { skip_raw: true }
    }
}

/// 扫描目录，每个图片文件各自成为一个 Capture（JPG 与 RAW 不再堆叠）
///
/// `filter` — 仅保留签名（供调用方传当前筛选条件），扫描期不做任何筛选：
/// 识别状态等元数据在扫描后才从 folder_db 读取，全部筛选由 app 层
/// `apply_filter_and_sort` 在 CaptureMeta 层面执行。
/// `on_progress` — 可选进度回调，接收 0-100 表示扫描+归并的百分比
pub fn scan_directory(
    dir: &Path,
    _filter: &FilterCriteria,
    on_progress: Option<Box<dyn Fn(u32) + Send>>,
) -> Result<Vec<Capture>, ScanError> {
    scan_with_depth(dir, _filter, on_progress, Some(1), ScanOptions::default())
}

/// 单层扫描 + 选项（`scan_directory` 的可配版本）
pub fn scan_directory_with(
    dir: &Path,
    filter: &FilterCriteria,
    on_progress: Option<Box<dyn Fn(u32) + Send>>,
    options: ScanOptions,
) -> Result<Vec<Capture>, ScanError> {
    scan_with_depth(dir, filter, on_progress, Some(1), options)
}

/// 递归扫描目录（含全部子目录，不限深度）：与 `scan_directory` 同一套逻辑——
/// 每个图片文件一个 Capture、扫描期不筛选，仅 walkdir 深度不同。
/// 子目录照片的相对路径键（`sub/bird.jpg`）由 app 层
/// `strip_prefix` + 正斜杠归一化生成，folder_db 的 rel 键天然兼容分隔符
/// （upsert/get 均做 `\` → `/` 归一化，见 folder_db.rs）。
pub fn scan_directory_recursive(
    dir: &Path,
    _filter: &FilterCriteria,
    on_progress: Option<Box<dyn Fn(u32) + Send>>,
) -> Result<Vec<Capture>, ScanError> {
    scan_with_depth(dir, _filter, on_progress, None, ScanOptions::default())
}

/// 递归扫描 + 选项（`scan_directory_recursive` 的可配版本）
pub fn scan_directory_recursive_with(
    dir: &Path,
    filter: &FilterCriteria,
    on_progress: Option<Box<dyn Fn(u32) + Send>>,
    options: ScanOptions,
) -> Result<Vec<Capture>, ScanError> {
    scan_with_depth(dir, filter, on_progress, None, options)
}

/// scan_directory / scan_directory_recursive 的公共实现：
/// `max_depth` = Some(n) 限定层数（单层扫描 = Some(1)），None = 不限深度（递归）。
/// `options` = 扫描期剔除规则（目前只有 `skip_raw`，可移动设备默认开）。
fn scan_with_depth(
    dir: &Path,
    _filter: &FilterCriteria,
    on_progress: Option<Box<dyn Fn(u32) + Send>>,
    max_depth: Option<usize>,
    options: ScanOptions,
) -> Result<Vec<Capture>, ScanError> {
    let report = |pct: u32| {
        if let Some(ref cb) = on_progress {
            cb(pct);
        }
    };

    // 单轮收集：一次 walkdir，暂存到临时 vec（消除双轮 I/O）
    struct Entry {
        path: PathBuf,
        format: ImageFormat,
        file_size: Option<u64>,
    }

    let mut entries: Vec<Entry> = Vec::new();

    let mut walker = WalkDir::new(dir);
    if let Some(depth) = max_depth {
        walker = walker.max_depth(depth);
    }
    // 在目录层直接剪枝 `.pt/`（避免递归进入 `.pt/thumbs/` 枚举数千缓存缩略图再逐个跳过）
    let iter = walker
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || e.file_name() != ".pt");
    for entry in iter.filter_map(|e| e.ok()) {
        let ft = entry.file_type();
        let path = entry.path();
        // 常规文件直接借用 readdir/FindNextFile 类型零 stat；符号链接再探测目标是否常规文件
        if !ft.is_file() && !(ft.is_symlink() && path.is_file()) {
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if path.file_stem().is_none() {
            continue;
        };

        let ext_lower = ext.to_lowercase();
        if !ImageFormat::is_viewable(&ext_lower) {
            continue;
        }
        let Some(format) = ImageFormat::from_extension(&ext_lower) else {
            continue;
        };
        // 可移动设备上默认跳过 RAW（卡上 RAW 解码/缩略图慢，且多只是 JPG 的备份）：
        // 在收集阶段就剔除，后面的 EXIF / 缩略图 / folder_db / 识别都不会碰这些文件
        if options.skip_raw && matches!(format, ImageFormat::Raw(_)) {
            continue;
        }

        // 从目录项元数据获取文件大小（NTFS 目录项已缓存，零额外开销）
        let file_size = entry.metadata().ok().map(|m| m.len());

        entries.push(Entry {
            path: path.to_path_buf(),
            format,
            file_size,
        });
    }

    let total = entries.len() as u32;
    if total == 0 {
        report(100);
        return Ok(vec![]);
    }
    report(0);

    // 每文件一个 Capture，转换并报告进度
    let mut captures: Vec<Capture> = entries
        .into_iter()
        .enumerate()
        .map(|(i, e)| {
            let display_name = e
                .path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            report(((i + 1) as f64 / total as f64 * 100.0).min(100.0) as u32);
            Capture {
                base_name: display_name,
                source_files: vec![SourceFile {
                    path: e.path,
                    format: e.format,
                    file_size: e.file_size,
                }],
                primary_index: 0,
            }
        })
        .collect();

    report(100);

    // 按完整文件名小写排序：同名 JPG/RAW 相邻且顺序确定（jpg < nef）
    captures.sort_by_key(|c| {
        c.source_files[c.primary_index]
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_lowercase()
    });

    Ok(captures)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn create_test_files(dir: &TempDir, files: &[&str]) {
        for f in files {
            let path = dir.path().join(f);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&path, b"dummy").unwrap();
        }
    }

    #[test]
    fn test_jpeg_raw_split() {
        let dir = TempDir::new().unwrap();
        create_test_files(&dir, &["DSC_0001.jpg", "DSC_0001.NEF"]);

        let captures = scan_directory(dir.path(), &FilterCriteria::default(), None).unwrap();
        assert_eq!(captures.len(), 2);
        assert!(captures.iter().all(|c| c.source_files.len() == 1));
        // 按文件名排序：jpg 在前，NEF 在后
        assert_eq!(captures[0].source_files[0].format, ImageFormat::Jpeg);
        assert!(matches!(captures[1].source_files[0].format, ImageFormat::Raw(_)));
        assert!(captures.iter().all(|c| c.base_name == "DSC_0001"));
    }

    #[test]
    fn test_recursive_skips_pt_cache_dir() {
        let dir = TempDir::new().unwrap();
        create_test_files(&dir, &["IMG_1.jpg", ".pt/thumbs/abc.jpg"]);

        let caps =
            scan_directory_recursive(dir.path(), &FilterCriteria::default(), None).unwrap();
        assert_eq!(caps.len(), 1, ".pt 缓存目录下的 JPEG 不应成为 Capture");
        assert_eq!(caps[0].base_name, "IMG_1");
    }

    #[test]
    fn test_case_insensitive_extensions_split() {
        let dir = TempDir::new().unwrap();
        create_test_files(&dir, &["photo.JPG", "Photo.NEF"]);

        let captures = scan_directory(dir.path(), &FilterCriteria::default(), None).unwrap();
        assert_eq!(captures.len(), 2);
    }

    #[test]
    fn test_jpeg_only() {
        let dir = TempDir::new().unwrap();
        create_test_files(&dir, &["solo.jpg"]);

        let captures = scan_directory(dir.path(), &FilterCriteria::default(), None).unwrap();
        assert_eq!(captures.len(), 1);
        assert_eq!(captures[0].source_files.len(), 1);
    }

    #[test]
    fn test_raw_only() {
        let dir = TempDir::new().unwrap();
        create_test_files(&dir, &["raw_only.NEF"]);

        let captures = scan_directory(dir.path(), &FilterCriteria::default(), None).unwrap();
        assert_eq!(captures.len(), 1);
        assert!(matches!(
            captures[0].source_files[captures[0].primary_index].format,
            ImageFormat::Raw(_)
        ));
    }

    #[test]
    fn test_same_stem_multiple_formats_split() {
        let dir = TempDir::new().unwrap();
        create_test_files(&dir, &["img.jpg", "img.NEF", "img.DNG"]);

        let captures = scan_directory(dir.path(), &FilterCriteria::default(), None).unwrap();
        assert_eq!(captures.len(), 3);
        // 同名三格式按文件名小写排序（dng < jpg < nef），顺序确定
        let names: Vec<String> = captures
            .iter()
            .map(|c| c.source_files[0].path.file_name().unwrap().to_str().unwrap().to_string())
            .collect();
        assert_eq!(names, vec!["img.DNG", "img.jpg", "img.NEF"]);
    }

    // ── 可移动设备（SD/CF 卡）上的默认跳过 RAW ──

    #[test]
    fn test_skip_raw_drops_raw_keeps_jpeg() {
        let dir = TempDir::new().unwrap();
        create_test_files(&dir, &["DSC_0001.jpg", "DSC_0001.NEF", "DSC_0002.CR3", "solo.png"]);

        let opts = ScanOptions::skipping_raw();
        let single =
            scan_directory_with(dir.path(), &FilterCriteria::default(), None, opts).unwrap();
        assert_eq!(single.len(), 2, "卡上只应留下非 RAW");
        assert!(
            single
                .iter()
                .all(|c| !matches!(c.source_files[0].format, ImageFormat::Raw(_)))
        );

        // 递归入口同一条规则
        let recursive =
            scan_directory_recursive_with(dir.path(), &FilterCriteria::default(), None, opts)
                .unwrap();
        assert_eq!(recursive.len(), 2);

        // 默认选项不启用这条规则（固定盘行为不变）
        let all = scan_directory(dir.path(), &FilterCriteria::default(), None).unwrap();
        assert_eq!(all.len(), 4);
    }

    #[test]
    fn test_skip_raw_keeps_subdirectory_jpegs() {
        let dir = TempDir::new().unwrap();
        create_test_files(&dir, &["DCIM/100/a.jpg", "DCIM/100/a.NEF"]);

        let caps = scan_directory_recursive_with(
            dir.path(),
            &FilterCriteria::default(),
            None,
            ScanOptions::skipping_raw(),
        )
        .unwrap();
        assert_eq!(caps.len(), 1, "子目录里的 JPG 要留下、同名 RAW 剔除");
        assert_eq!(caps[0].base_name, "a");
        assert_eq!(caps[0].source_files[0].format, ImageFormat::Jpeg);
    }

    #[test]
    fn test_xmp_files_ignored() {
        let dir = TempDir::new().unwrap();
        create_test_files(&dir, &["img.jpg", "img.NEF", "img.xmp"]);

        let captures = scan_directory(dir.path(), &FilterCriteria::default(), None).unwrap();
        // .xmp 非 viewable 扩展名被忽略
        assert_eq!(captures.len(), 2);
        for c in &captures {
            assert!(!c.source_files[0].path.extension().unwrap().to_str().unwrap().eq_ignore_ascii_case("xmp"));
        }
    }

    #[test]
    fn test_video_capture() {
        let dir = TempDir::new().unwrap();
        create_test_files(&dir, &["img.jpg", "img.mp4", "clip.mov"]);

        let captures = scan_directory(dir.path(), &FilterCriteria::default(), None).unwrap();
        assert_eq!(captures.len(), 3, "视频也应生成 Capture（网格显示徽标）");
        assert!(
            captures
                .iter()
                .any(|c| matches!(c.source_files[0].format, ImageFormat::Other)),
            "应包含视频格式 Capture"
        );
    }

    #[test]
    fn test_multiple_captures() {
        let dir = TempDir::new().unwrap();
        create_test_files(&dir, &["a.jpg", "a.NEF", "b.jpg", "b.CR2", "c.jpg"]);

        let captures = scan_directory(dir.path(), &FilterCriteria::default(), None).unwrap();
        // 每文件一个 Capture：a.jpg/a.NEF/b.jpg/b.CR2/c.jpg 共 5 个
        assert_eq!(captures.len(), 5);
    }

    #[test]
    fn test_recursive_nested_dirs() {
        let dir = TempDir::new().unwrap();
        create_test_files(
            &dir,
            &[
                "a.jpg",
                "sub/b.jpg",
                "sub/deep/c.jpg",
                "sub/deep/clip.mov",
                "sub/skip.xmp",
            ],
        );

        // 单层扫描：只含根目录直属文件（xmp 非 viewable 忽略）
        let flat = scan_directory(dir.path(), &FilterCriteria::default(), None).unwrap();
        assert_eq!(flat.len(), 1);
        assert_eq!(flat[0].source_files[0].path.file_name().unwrap(), "a.jpg");

        // 递归扫描：全部子目录内的图片/视频都进（xmp 仍忽略）
        let nested = scan_directory_recursive(dir.path(), &FilterCriteria::default(), None).unwrap();
        assert_eq!(nested.len(), 4, "a.jpg/b.jpg/c.jpg/clip.mov，xmp 应被忽略");
        let names: Vec<&str> = nested
            .iter()
            .map(|c| c.source_files[0].path.file_name().unwrap().to_str().unwrap())
            .collect();
        assert!(names.contains(&"a.jpg"));
        assert!(names.contains(&"b.jpg"));
        assert!(names.contains(&"c.jpg"));
        assert!(names.contains(&"clip.mov"));
    }

    #[test]
    fn test_recursive_rel_path_keys() {
        let dir = TempDir::new().unwrap();
        create_test_files(
            &dir,
            &["a.jpg", "sub/b.jpg", "sub/deep/c.jpg", "sub/deep/clip.mov"],
        );

        let nested = scan_directory_recursive(dir.path(), &FilterCriteria::default(), None).unwrap();
        // 含子目录时 rel 路径键（strip_prefix + 正斜杠）必须正确：
        // folder_db 的 recognition/adjustments 表以此作主键，子目录分隔符天然兼容
        let mut rels: Vec<String> = nested
            .iter()
            .map(|c| {
                c.source_files[c.primary_index]
                    .path
                    .strip_prefix(dir.path())
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        rels.sort();
        assert_eq!(rels, vec!["a.jpg", "sub/b.jpg", "sub/deep/c.jpg", "sub/deep/clip.mov"]);
    }

    #[test]
    fn test_scan_import_streaming_batches_sidecar_prune_and_cancel() {
        let dir = TempDir::new().unwrap();
        create_test_files(
            &dir,
            &[
                "a.jpg",
                "a.xmp",
                "sub/b.jpg",
                "sub/c.NEF",
                ".pt/thumbs/cached.jpg",
            ],
        );

        let cancel = AtomicBool::new(false);
        let mut batches = Vec::new();
        let total = scan_import_streaming(dir.path(), true, &cancel, 2, |batch| {
            batches.push(batch);
        })
        .unwrap();
        assert_eq!(total, 3, ".pt 缓存与 .xmp 本体均不应算作照片条目");
        assert_eq!(batches.len(), 2, "3 张按 batch_size=2 应分 2 批推送");
        let all: Vec<_> = batches.into_iter().flatten().collect();
        let a = all.iter().find(|f| f.file_name == "a.jpg").unwrap();
        assert_eq!(a.xmp_sidecar, Some(dir.path().join("a.xmp")));
        assert!(a.capture_date.is_some());
        assert!(!a.is_symlink);

        // 取消时立刻终止
        let cancelled = AtomicBool::new(true);
        let mut got = 0usize;
        let stopped = scan_import_streaming(dir.path(), true, &cancelled, 1, |b| got += b.len())
            .unwrap();
        assert_eq!(stopped, 0);
        assert_eq!(got, 0);
    }
}
