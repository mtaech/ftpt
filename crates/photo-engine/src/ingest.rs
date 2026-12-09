//! 导入引擎：两阶段 `plan_import` → `execute_import_plan`（全同步，绝不向可移动存储卡写 `.pt/`），
//! 同时保留 `ImportOptions` / `execute_import` 兼容入口。
//!
//! 核心保障：
//! - **画面组绑定**：同目录同 stem 的主图 + 配对 RAW + `.xmp` sidecar 共享序号 `{seq}` 与冲突改名后缀 `_1`，绝不拆散；
//! - **三层极速去重**：L1 跨会话账本（零读卡）→ L2 192KB 首中尾采样快哈希 → 目标存在性安全校验（绝不跟随目标符号链接）；
//! - **黄金提交序**：先分块可取消传输文件（保留 `mtime`、清除目标只读位）→ 统一目录 `sync_all` →
//!   只读打开源库（内层优先，绝不写卡 WAL）单事务批量写目标 `.pt/data.db` → 跨盘 Move 校验源身份后再删源（失败记 `UndoOp::Copy`）；
//! - **缓存无缝衔接**：将 `import-thumbs` 已生成的缩略图/母版硬链或原子复制到目标 `.pt/thumbs`。

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use photo_domain::{AdjustParams, ExifMetadata, ImageFormat, Recognition, SourceFile, XmpMetadata};

use crate::{
    exif,
    folder_db::{FolderDb, ImportedMetadataRecord},
    import_ledger::{ImportLedger, LedgerEntry, fast_file_hash},
    ops::{self, OpError, StreamCopyOptions},
    removable,
    template::{
        NameTemplateContext, SubdirRule, render_name_template, render_subdir_path,
        validate_import_template,
    },
    thumbnail::{ThumbnailCache, carry_over_cached_thumb},
    undo::{FileStamp, UndoOp},
};

/// 导入预览母版尺寸常量（与 UI `MASTER_SIZE` 对齐，用于 `import-thumbs` → `.pt/thumbs` 衔接）。
const MASTER_THUMB_SIZE: u32 = 2560;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImportMode {
    #[default]
    Copy,
    Move,
    Add,
}

impl ImportMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Copy => "复制",
            Self::Move => "移动",
            Self::Add => "添加",
        }
    }
}

/// 兼容旧版调用方的简洁导入选项（供 `execute_import` 使用）。
#[derive(Debug, Clone)]
pub struct ImportOptions {
    pub mode: ImportMode,
    pub destination: PathBuf,
    pub preserve_folders: bool,
    pub skip_duplicates: bool,
    pub name_template: String,
}

/// 兼容旧版调用方的导入报告（供 `execute_import` 使用）。
#[derive(Debug, Default)]
pub struct ImportReport {
    pub results: Vec<(PathBuf, Result<Option<PathBuf>, String>)>,
    pub undo_ops: Vec<UndoOp>,
    pub cancelled: bool,
}

/// 新版两阶段导入规划选项（供 `plan_import` → `execute_import_plan` 使用）。
#[derive(Debug, Clone)]
pub struct ImportPlanOptions {
    pub mode: ImportMode,
    pub destination: PathBuf,
    pub subdir_rule: SubdirRule,
    pub name_template: String,
    /// 起始序号（默认 1）
    pub seq_start: u32,
    pub skip_duplicates: bool,
    /// 是否自动联动同目录同 stem 的配对 RAW 与 `.xmp` sidecar
    pub pair_raw_and_xmp: bool,
    /// 可选跨会话导入账本路径（如 `config_dir/import_ledger.db`）
    pub ledger_path: Option<PathBuf>,
    /// 可选导入审阅缩略图缓存目录（如 `config_dir/import-thumbs`），导入后衔接至目标缩略图缓存
    pub import_thumb_cache_dir: Option<PathBuf>,
    /// 可选目标缩略图缓存目录（如集中缓存 `config_dir/thumbs`）；为 `None` 时回退 `dest/.pt/thumbs`
    pub dest_thumb_cache_dir: Option<PathBuf>,
    /// 网格缩略图边长（默认 440）
    pub thumb_size: u32,
}

impl Default for ImportPlanOptions {
    fn default() -> Self {
        Self {
            mode: ImportMode::Copy,
            destination: PathBuf::new(),
            subdir_rule: SubdirRule::PreserveSource,
            name_template: "{name}".to_string(),
            seq_start: 1,
            skip_duplicates: true,
            pair_raw_and_xmp: true,
            ledger_path: None,
            import_thumb_cache_dir: None,
            dest_thumb_cache_dir: None,
            thumb_size: 440,
        }
    }
}

/// 计划条目所属角色（同画面组内共享序号与冲突改名后缀）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlannedFileKind {
    Primary,
    PairedRaw,
    XmpSidecar,
}

/// 去重跳过原因（分层展示给 UI 与日志）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateReason {
    /// L1：跨会话导入账本命中（同卷 + 同相对路径 + 同大小 + 同 mtime，零读卡）
    LedgerL1,
    /// L2：跨会话导入账本命中（同大小 + 192KB 首中尾采样哈希一致）
    LedgerL2Hash,
    /// 目标位置已存在同名且内容相同（同大小 + 192KB 快哈希一致）
    DestinationIdentical,
}

/// 规划阶段为单个文件决定的动作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanAction {
    Transfer {
        /// 无冲突时的理想目标路径（基于 `destination_display`）
        desired: PathBuf,
        /// 解决现有冲突与批次内冲突后的最终目标路径（基于 `destination_display`）
        target: PathBuf,
        /// 是否因目标占用发生了整组 `_N` 冲突改名
        renamed_conflict: bool,
    },
    SkipDuplicate {
        reason: DuplicateReason,
        existing: PathBuf,
    },
    SkipSymlink {
        reason: String,
    },
    Error(String),
}

/// 规划表中的单个文件项。
#[derive(Debug, Clone)]
pub struct PlannedFile {
    pub group_id: usize,
    pub source: PathBuf,
    /// 相对源根的正斜杠路径
    pub rel_path: String,
    pub size: u64,
    pub mtime_secs: i64,
    pub kind: PlannedFileKind,
    pub capture_date: Option<String>,
    /// 规划期间若已计算过 192KB 快哈希则复用，避免执行阶段重复读盘
    pub fast_hash: Option<String>,
    pub action: PlanAction,
}

/// 导入前只读预检计划（供 UI 实时展示数量/空间/去重/冲突与目标路径示例，再原样交给 `execute_import_plan`）。
#[derive(Debug, Clone)]
pub struct ImportPlan {
    pub source_root: PathBuf,
    pub source_canonical: PathBuf,
    pub source_volume_id: String,
    pub is_source_removable: bool,
    pub is_source_read_only: bool,
    /// 目标展示根（词法规范化，保留用户路径上的符号链接形态，用于目标库路径键对齐）
    pub destination_display: PathBuf,
    /// 目标安全根（canonicalize 校验防逃逸）
    pub destination_canonical: PathBuf,
    pub options: ImportPlanOptions,
    pub items: Vec<PlannedFile>,
    pub to_transfer_count: usize,
    pub to_transfer_groups: usize,
    pub duplicate_count: usize,
    pub conflict_count: usize,
    pub skipped_symlink_count: usize,
    pub error_count: usize,
    pub total_bytes: u64,
    pub available_bytes: Option<u64>,
    pub insufficient_space: bool,
    pub sample_destination: Option<PathBuf>,
}

/// 执行期实时进度快照（文件开始前与 256KB 分块传输中均回调）。
#[derive(Debug, Clone)]
pub struct ImportProgress {
    pub done_files: usize,
    pub total_files: usize,
    pub bytes_done: u64,
    pub total_bytes: u64,
    pub current_file: String,
    pub copied: usize,
    pub skipped: usize,
    pub failed: usize,
}

/// 单文件执行结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportFileOutcome {
    Transferred(PathBuf),
    Skipped(DuplicateReason),
    SkippedSymlink(String),
    Failed(String),
}

/// 两阶段导入执行汇总报告。
#[derive(Debug, Default)]
pub struct ImportExecutionReport {
    pub results: Vec<(PathBuf, ImportFileOutcome)>,
    pub undo_ops: Vec<UndoOp>,
    pub copied: usize,
    pub skipped: usize,
    pub failed: usize,
    pub not_undoable: usize,
    pub cancelled: bool,
    pub carried_thumbs: usize,
    pub written_metadata: usize,
    pub bytes_transferred: u64,
}

/// 词法规范化路径（不解析符号链接，仅展开相对路径并清理 `.` / `..`），保持用户展示根与扫描路径一致。
fn lexical_normalize_path(path: &Path) -> Result<PathBuf, String> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(path)
    };
    let mut out = PathBuf::new();
    for comp in absolute.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    Ok(out)
}

/// 解析尚不存在的目标目录（假设 `root_canonical` 已 canonicalize），连同已有祖先的符号链接一起校验。
fn validate_destination_with_canonical_root(
    root_canonical: &Path,
    destination: &Path,
) -> Result<PathBuf, String> {
    if destination.as_os_str().is_empty() {
        return Err("请选择目标目录".into());
    }
    let absolute = if destination.is_absolute() {
        destination.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(destination)
    };
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::ParentDir => {
                resolved.pop();
            }
            Component::CurDir => {}
            _ => resolved.push(component.as_os_str()),
        }
        if resolved.exists() {
            resolved = resolved.canonicalize().map_err(|e| e.to_string())?;
        }
    }
    if resolved.starts_with(root_canonical) {
        return Err("目标不能是来源目录或其子目录，请选择另一处位置".into());
    }
    if resolved.exists() && !resolved.is_dir() {
        return Err("目标不是文件夹".into());
    }
    Ok(resolved)
}

/// 解析尚不存在的目标目录，连同已有祖先的符号链接一起校验。
pub fn validate_destination(root: &Path, destination: &Path) -> Result<PathBuf, String> {
    let root_canonical = root.canonicalize().map_err(|e| e.to_string())?;
    validate_destination_with_canonical_root(&root_canonical, destination)
}

/// 兼容旧版：仅支持 `{name}` 和 `{seq}`（无日期上下文时不把缺失 EXIF 冒充拍摄日期）。
pub fn output_name(source: &Path, template: &str, seq: u32) -> Result<String, String> {
    if template.trim().is_empty() {
        return Err("命名模板不能为空".into());
    }
    let rest = template.replace("{name}", "").replace("{seq}", "");
    if rest.contains(['{', '}']) {
        return Err("命名模板仅支持 {name} 和 {seq}".into());
    }
    let stem = source
        .file_stem()
        .ok_or("源文件没有名称")?
        .to_string_lossy()
        .into_owned();
    let name = render_name_template(
        template,
        &NameTemplateContext {
            name: stem,
            seq,
            ..Default::default()
        },
    );
    if name.is_empty() || name == "." || name == ".." {
        return Err("命名模板没有生成有效文件名".into());
    }
    Ok(match source.extension() {
        Some(ext) => format!("{name}.{}", ext.to_string_lossy()),
        None => name,
    })
}

/// 新版完整模板输出文件名：支持 `{name}/{seq}/{seq:N}/{date}/{date_dash}/{year}/{month}/{day}/{time}/{camera}`，
/// 经 `validate_import_template` 校验与 `sanitize_filename`（含 Windows 保留名与长度上限清洗）。
pub fn output_name_with_context(
    source: &Path,
    template: &str,
    ctx: &NameTemplateContext,
) -> Result<String, String> {
    validate_import_template(template)?;
    let rendered = render_name_template(template, ctx);
    if rendered.is_empty() || rendered == "." || rendered == ".." {
        return Err("命名模板没有生成有效文件名".into());
    }
    Ok(match source.extension() {
        Some(ext) => format!("{rendered}.{}", ext.to_string_lossy()),
        None => rendered,
    })
}

/// 安全比较源与目标是否为相同内容（绝不跟随目标处的符号链接！）：
/// 先用 `symlink_metadata` 拒绝符号链接/目录，再比文件大小，再比 192KB 首中尾采样快哈希。
fn files_identical_no_symlink(
    source: &Path,
    source_size: u64,
    cached_src_hash: &mut Option<String>,
    dest: &Path,
) -> Result<bool, String> {
    let Ok(dst_lmeta) = std::fs::symlink_metadata(dest) else {
        return Ok(false);
    };
    // 绝不跟随目标符号链接，也绝不把目录判成重复文件
    if dst_lmeta.file_type().is_symlink() || !dst_lmeta.file_type().is_file() {
        return Ok(false);
    }
    if dst_lmeta.len() != source_size {
        return Ok(false);
    }
    let src_hash = match cached_src_hash.as_deref() {
        Some(h) => h.to_string(),
        None => {
            let h = fast_file_hash(source).map_err(|e| e.to_string())?;
            *cached_src_hash = Some(h.clone());
            h
        }
    };
    let dst_hash = fast_file_hash(dest).map_err(|e| e.to_string())?;
    Ok(src_hash == dst_hash)
}

/// 判断两个路径是否位于同一文件系统（Unix 比较最近存在祖先的 `dev()`；同盘 Move 无需额外磁盘空间）。
fn is_same_filesystem(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let find_existing = |p: &Path| -> Option<PathBuf> {
            let mut cur = Some(p);
            while let Some(c) = cur {
                if c.exists() {
                    return Some(c.to_path_buf());
                }
                cur = c.parent();
            }
            None
        };
        if let (Some(ea), Some(eb)) = (find_existing(a), find_existing(b))
            && let (Ok(ma), Ok(mb)) = (std::fs::metadata(ea), std::fs::metadata(eb))
        {
            return ma.dev() == mb.dev();
        }
        false
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        false
    }
}

/// 单个源目录的只读元数据全量快照（通过 `FolderDb::open_readonly_in_dir` 一次打开加载，绝不写卡 `.pt/`）。
struct LoadedSourceDb {
    xmp: HashMap<String, XmpMetadata>,
    keywords: HashMap<String, Vec<String>>,
    adjustments: HashMap<String, AdjustParams>,
    recognitions: HashMap<String, Recognition>,
    exif: HashMap<String, ExifMetadata>,
}

/// 跨目录源元数据只读缓存（内层目录优先，同一目录只打开一次）。
#[derive(Default)]
struct ReadonlyMetadataCache {
    dirs: HashMap<PathBuf, Option<LoadedSourceDb>>,
}

impl ReadonlyMetadataCache {
    fn get_or_load(&mut self, dir: &Path) -> Option<&LoadedSourceDb> {
        if !self.dirs.contains_key(dir) {
            let loaded = FolderDb::open_readonly_in_dir(dir)
                .ok()
                .flatten()
                .map(|db| {
                    let xmp = db.all_xmp_meta().unwrap_or_default();
                    let keywords = db.all_keywords().unwrap_or_default();
                    let adjustments = db.all_adjustments().unwrap_or_default();
                    let recognitions = db
                        .all_recognitions()
                        .unwrap_or_default()
                        .into_iter()
                        .collect();
                    let exif = db
                        .all_exif()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(k, row)| (k, row.exif))
                        .collect();
                    LoadedSourceDb {
                        xmp,
                        keywords,
                        adjustments,
                        recognitions,
                        exif,
                    }
                });
            self.dirs.insert(dir.to_path_buf(), loaded);
        }
        self.dirs.get(dir).and_then(|o| o.as_ref())
    }

    /// 自底向上（严格内层优先）收集单张照片在源目录下的全部元数据，绝不覆盖内层已命中的字段。
    ///
    /// 使用规划期已确定的 `source_rel_path` + `(source_root, source_canonical_root)` 构造源路径与祖先层级，
    /// **完全不依赖 `source.canonicalize()`**，避免同盘 `Move` 已移走源文件后无法定位相对/符号链接源库。
    fn collect_for_source(
        &mut self,
        source_root: &Path,
        source_canonical_root: &Path,
        source_raw: &Path,
        source_rel_path: &str,
        dest_display_root: &Path,
        dest_display_path: &Path,
    ) -> Option<ImportedMetadataRecord> {
        let mut xmp: Option<XmpMetadata> = None;
        let mut adjustments: Option<AdjustParams> = None;
        let mut recognition: Option<Recognition> = None;
        let mut keywords: Option<Vec<String>> = None;
        let mut exif: Option<ExifMetadata> = None;

        let rel_path_buf = PathBuf::from(source_rel_path);
        let src_logical = source_root.join(&rel_path_buf);
        let src_canon = source_canonical_root.join(&rel_path_buf);

        let raw_str = source_raw.to_string_lossy().to_string();
        let logical_str = src_logical.to_string_lossy().to_string();
        let canon_str = src_canon.to_string_lossy().to_string();

        // 按目录深度严格从最内层（文件直接父目录）逐级爬到源根，避免外层库先于内层被命中
        let mut levels: Vec<PathBuf> = Vec::new();
        let mut cur_rel = rel_path_buf.parent();
        while let Some(r) = cur_rel {
            levels.push(r.to_path_buf());
            if r.as_os_str().is_empty() {
                break;
            }
            cur_rel = r.parent();
        }
        if levels.is_empty() {
            levels.push(PathBuf::new());
        }

        let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
        for level in levels {
            // 同深度优先逻辑源路径目录，再尝试 canonical 源路径目录（两者可能指向同一目录或不同形态）
            let dir_logical = if level.as_os_str().is_empty() {
                source_root.to_path_buf()
            } else {
                source_root.join(&level)
            };
            let dir_canon = if level.as_os_str().is_empty() {
                source_canonical_root.to_path_buf()
            } else {
                source_canonical_root.join(&level)
            };
            let rel_in_dir = rel_path_buf
                .strip_prefix(&level)
                .ok()
                .map(|r| r.to_string_lossy().replace('\\', "/"));

            for dir in [dir_logical, dir_canon] {
                if !visited_dirs.insert(dir.clone()) {
                    continue;
                }
                let Some(loaded) = self.get_or_load(&dir) else {
                    continue;
                };
                if xmp.is_none() {
                    xmp = rel_in_dir
                        .as_deref()
                        .and_then(|rel| loaded.xmp.get(rel))
                        .or_else(|| loaded.xmp.get(&logical_str))
                        .or_else(|| loaded.xmp.get(&canon_str))
                        .or_else(|| loaded.xmp.get(&raw_str))
                        .cloned();
                }
                if keywords.is_none() {
                    keywords = rel_in_dir
                        .as_deref()
                        .and_then(|rel| loaded.keywords.get(rel))
                        .or_else(|| loaded.keywords.get(&logical_str))
                        .or_else(|| loaded.keywords.get(&canon_str))
                        .or_else(|| loaded.keywords.get(&raw_str))
                        .cloned();
                }
                if exif.is_none() {
                    exif = rel_in_dir
                        .as_deref()
                        .and_then(|rel| loaded.exif.get(rel))
                        .or_else(|| loaded.exif.get(&logical_str))
                        .or_else(|| loaded.exif.get(&canon_str))
                        .or_else(|| loaded.exif.get(&raw_str))
                        .cloned();
                }
                if let Some(ref r) = rel_in_dir {
                    if adjustments.is_none() {
                        adjustments = loaded.adjustments.get(r).cloned();
                    }
                    if recognition.is_none() {
                        recognition = loaded.recognitions.get(r).cloned();
                    }
                }
            }
        }

        if xmp.is_none()
            && adjustments.is_none()
            && recognition.is_none()
            && keywords.is_none()
            && exif.is_none()
        {
            return None;
        }

        let dest_rel_path = dest_display_path
            .strip_prefix(dest_display_root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| {
                dest_display_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });

        Some(ImportedMetadataRecord {
            dest_path: dest_display_path.to_path_buf(),
            dest_rel_path,
            xmp,
            adjustments,
            recognition,
            keywords,
            exif,
        })
    }
}

/// 缓存某目录的普通子文件列表，供 RAW / XMP 成对发现复用（避免同目录反复 `read_dir`）。
struct DirSiblingIndex {
    dirs: HashMap<PathBuf, Vec<PathBuf>>,
}

impl DirSiblingIndex {
    fn new() -> Self {
        Self {
            dirs: HashMap::new(),
        }
    }

    fn entries(&mut self, dir: &Path) -> &[PathBuf] {
        self.dirs.entry(dir.to_path_buf()).or_insert_with(|| {
            let mut list: Vec<PathBuf> = std::fs::read_dir(dir)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| {
                    let ft = e.file_type().ok()?;
                    if ft.is_file() && !ft.is_symlink() {
                        Some(e.path())
                    } else {
                        None
                    }
                })
                .collect();
            list.sort();
            list
        })
    }

    /// 查找同目录下与 `stem_lower` / `member_names_lower` 配对的 RAW 与 `.xmp` sidecar。
    fn find_pairs(
        &mut self,
        dir: &Path,
        stem_lower: &str,
        member_names_lower: &HashSet<String>,
    ) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let mut raws = Vec::new();
        let mut xmps = Vec::new();
        for path in self.entries(dir) {
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            let ext_lower = ext.to_ascii_lowercase();
            let path_stem_lower = path
                .file_stem()
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if ext_lower == "xmp" {
                // 支持 `<stem>.xmp` 与 `<photo.ext>.xmp` 两种 sidecar 命名习惯
                if path_stem_lower == stem_lower || member_names_lower.contains(&path_stem_lower) {
                    xmps.push(path.clone());
                }
            } else if path_stem_lower == stem_lower && ImageFormat::is_raw_extension(&ext_lower) {
                raws.push(path.clone());
            }
        }
        (raws, xmps)
    }
}

/// 根据文件相对原 stem 推算输出扩展后缀（保留 `photo.NEF.xmp` 的双扩展形态）。
fn effective_suffix(path: &Path, group_stem_lower: &str) -> String {
    let ext = path.extension().map(|e| e.to_string_lossy().into_owned());
    let Some(ext) = ext else {
        return String::new();
    };
    if ext.eq_ignore_ascii_case("xmp")
        && let Some(stem_os) = path.file_stem()
    {
        let stem_str = stem_os.to_string_lossy();
        if stem_str.to_ascii_lowercase() != group_stem_lower
            && let Some(dot_pos) = stem_str.rfind('.')
        {
            let inner_stem = &stem_str[..dot_pos];
            let inner_ext = &stem_str[dot_pos + 1..];
            if inner_stem.to_ascii_lowercase() == group_stem_lower && !inner_ext.is_empty() {
                return format!(".{inner_ext}.{ext}");
            }
        }
    }
    format!(".{ext}")
}

/// 阶段 1：构建只读导入计划（不写任何文件、不建目标目录、不向源卡写 `.pt/`）。
pub fn plan_import(
    root: &Path,
    sources: &[PathBuf],
    options: &ImportPlanOptions,
    cancel: &AtomicBool,
) -> Result<ImportPlan, String> {
    if options.mode == ImportMode::Add {
        return Err("添加只打开原目录，不执行文件操作".into());
    }
    validate_import_template(&options.name_template)?;

    let source_root = lexical_normalize_path(root)?;
    let source_canonical = root.canonicalize().map_err(|e| e.to_string())?;
    let destination_display = lexical_normalize_path(&options.destination)?;
    let destination_canonical =
        validate_destination_with_canonical_root(&source_canonical, &options.destination)?;

    let drive_info = removable::drive_of_path(&source_canonical);
    let is_source_removable = drive_info.is_some();
    let is_source_read_only = drive_info.as_ref().is_some_and(|d| d.is_read_only);
    let source_volume_id = drive_info
        .and_then(|d| d.volume_id)
        .or_else(|| removable::volume_id_of_path(&source_canonical))
        .unwrap_or_else(|| format!("path:{}", source_canonical.to_string_lossy()));

    // 可选打开跨会话导入账本并一次性预加载当前卷 L1 映射与已知大小集合（新卡零无谓 L2 读盘）
    let ledger = options
        .ledger_path
        .as_deref()
        .and_then(|p| ImportLedger::open(p).ok());
    let (l1_map, known_l2_sizes) = if options.skip_duplicates {
        let l1 = ledger
            .as_ref()
            .and_then(|l| l.load_volume_l1_map(&source_volume_id).ok())
            .unwrap_or_default();
        let sizes = ledger
            .as_ref()
            .and_then(|l| l.load_known_file_sizes().ok())
            .unwrap_or_default();
        (l1, sizes)
    } else {
        (HashMap::new(), HashSet::new())
    };

    // 第一步：去重并按 `(parent_dir, stem_lower)` 聚合画面组；单条符号链接/错误按条目记录，不中止整批
    struct RawMember {
        source: PathBuf,
        rel_path: String,
        size: u64,
        mtime_secs: i64,
        kind: PlannedFileKind,
    }
    struct GroupBucket {
        group_id: usize,
        parent_dir: PathBuf,
        rel_dir: PathBuf,
        stem: String,
        stem_lower: String,
        members: Vec<RawMember>,
    }

    let mut seen_canonical: HashSet<PathBuf> = HashSet::new();
    let mut group_index: HashMap<(PathBuf, String), usize> = HashMap::new();
    let mut groups: Vec<GroupBucket> = Vec::new();
    let mut standalone_items: Vec<PlannedFile> = Vec::new();

    for source in sources {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let lmeta = match std::fs::symlink_metadata(source) {
            Ok(m) => m,
            Err(e) => {
                standalone_items.push(PlannedFile {
                    group_id: usize::MAX,
                    source: source.clone(),
                    rel_path: String::new(),
                    size: 0,
                    mtime_secs: 0,
                    kind: PlannedFileKind::Primary,
                    capture_date: None,
                    fast_hash: None,
                    action: PlanAction::Error(format!("无法读取源文件：{e}")),
                });
                continue;
            }
        };
        if lmeta.file_type().is_symlink() {
            standalone_items.push(PlannedFile {
                group_id: usize::MAX,
                source: source.clone(),
                rel_path: String::new(),
                size: 0,
                mtime_secs: 0,
                kind: PlannedFileKind::Primary,
                capture_date: None,
                fast_hash: None,
                action: PlanAction::SkipSymlink {
                    reason: "来源照片是符号链接，已跳过".into(),
                },
            });
            continue;
        }
        if !lmeta.file_type().is_file() {
            standalone_items.push(PlannedFile {
                group_id: usize::MAX,
                source: source.clone(),
                rel_path: String::new(),
                size: 0,
                mtime_secs: 0,
                kind: PlannedFileKind::Primary,
                capture_date: None,
                fast_hash: None,
                action: PlanAction::Error(format!("不是文件：{}", source.display())),
            });
            continue;
        }
        let canonical = match source.canonicalize() {
            Ok(c) => c,
            Err(e) => {
                standalone_items.push(PlannedFile {
                    group_id: usize::MAX,
                    source: source.clone(),
                    rel_path: String::new(),
                    size: lmeta.len(),
                    mtime_secs: 0,
                    kind: PlannedFileKind::Primary,
                    capture_date: None,
                    fast_hash: None,
                    action: PlanAction::Error(e.to_string()),
                });
                continue;
            }
        };
        let Ok(relative) = canonical.strip_prefix(&source_canonical) else {
            standalone_items.push(PlannedFile {
                group_id: usize::MAX,
                source: source.clone(),
                rel_path: String::new(),
                size: lmeta.len(),
                mtime_secs: 0,
                kind: PlannedFileKind::Primary,
                capture_date: None,
                fast_hash: None,
                action: PlanAction::Error("源文件不在来源目录内".into()),
            });
            continue;
        };
        let rel_dir = relative
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let rel_path = relative.to_string_lossy().replace('\\', "/");
        if !seen_canonical.insert(canonical) {
            continue;
        }

        let parent_dir = source
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| source_root.clone());
        let stem = source
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "photo".into());
        let stem_lower = stem.to_ascii_lowercase();
        let mtime_secs = lmeta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        let key = (rel_dir.clone(), stem_lower.clone());
        let gid = match group_index.get(&key).copied() {
            Some(existing) => existing,
            None => {
                let id = groups.len();
                group_index.insert(key, id);
                groups.push(GroupBucket {
                    group_id: id,
                    parent_dir,
                    rel_dir,
                    stem,
                    stem_lower,
                    members: Vec::new(),
                });
                id
            }
        };
        groups[gid].members.push(RawMember {
            source: source.clone(),
            rel_path,
            size: lmeta.len(),
            mtime_secs,
            kind: PlannedFileKind::Primary,
        });
    }

    // 第二步：自动配对同目录同 stem 的 RAW 与 `.xmp` sidecar
    if options.pair_raw_and_xmp {
        let mut sibling_index = DirSiblingIndex::new();
        for group in &mut groups {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let mut member_names_lower: HashSet<String> = group
                .members
                .iter()
                .filter_map(|m| {
                    m.source
                        .file_name()
                        .map(|n| n.to_string_lossy().to_ascii_lowercase())
                })
                .collect();
            let (raws, mut xmps) =
                sibling_index.find_pairs(&group.parent_dir, &group.stem_lower, &member_names_lower);
            for raw in raws {
                if let Ok(canon) = raw.canonicalize()
                    && let Ok(rel) = canon.strip_prefix(&source_canonical)
                {
                    let rel_path = rel.to_string_lossy().replace('\\', "/");
                    if seen_canonical.insert(canon)
                        && let Ok(meta) = std::fs::symlink_metadata(&raw)
                        && !meta.file_type().is_symlink()
                        && meta.file_type().is_file()
                    {
                        if let Some(n) = raw.file_name() {
                            member_names_lower.insert(n.to_string_lossy().to_ascii_lowercase());
                        }
                        let mtime_secs = meta
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or(0);
                        group.members.push(RawMember {
                            source: raw,
                            rel_path,
                            size: meta.len(),
                            mtime_secs,
                            kind: PlannedFileKind::PairedRaw,
                        });
                    }
                }
            }
            // 新配对进来的 RAW 也可能有 `<raw.ext>.xmp`
            let (_, extra_xmps) =
                sibling_index.find_pairs(&group.parent_dir, &group.stem_lower, &member_names_lower);
            xmps.extend(extra_xmps);
            for xmp in xmps {
                if let Ok(canon) = xmp.canonicalize()
                    && let Ok(rel) = canon.strip_prefix(&source_canonical)
                {
                    let rel_path = rel.to_string_lossy().replace('\\', "/");
                    if seen_canonical.insert(canon)
                        && let Ok(meta) = std::fs::symlink_metadata(&xmp)
                        && !meta.file_type().is_symlink()
                        && meta.file_type().is_file()
                    {
                        let mtime_secs = meta
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or(0);
                        group.members.push(RawMember {
                            source: xmp,
                            rel_path,
                            size: meta.len(),
                            mtime_secs,
                            kind: PlannedFileKind::XmpSidecar,
                        });
                    }
                }
            }
        }
    }

    // 第三步：按组分配统一序号、拍摄日期、子目录、分层去重与整组冲突改名后缀
    let mut items: Vec<PlannedFile> = standalone_items;
    let mut validated_subdirs: HashMap<PathBuf, Result<PathBuf, String>> = HashMap::new();
    let mut reserved_targets: HashSet<PathBuf> = HashSet::new();
    let mut seq_counter = options.seq_start.max(1);

    for group in groups {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        // 组拍摄日期：遍历组内全部非 sidecar 成员，优先取真 EXIF（ExifOriginal / CreateDate），
        // 全组均无真 EXIF 时再回退 FileMtime（避免 [CR3, JPG] 中非 TIFF RAW 排前误覆盖 JPG 的真 EXIF 日期）。
        let mut group_exif_date: Option<String> = None;
        let mut group_mtime_date: Option<String> = None;
        for m in group
            .members
            .iter()
            .filter(|m| m.kind != PlannedFileKind::XmpSidecar)
        {
            let fmt = m
                .source
                .extension()
                .and_then(|e| e.to_str())
                .and_then(ImageFormat::from_extension)
                .unwrap_or(ImageFormat::Other);
            if let Some(d) = exif::read_capture_date_fast(&m.source, &fmt) {
                match d.source {
                    exif::CaptureDateSource::ExifOriginal => {
                        group_exif_date = Some(d.date_time);
                        break;
                    }
                    exif::CaptureDateSource::CreateDate => {
                        if group_exif_date.is_none() {
                            group_exif_date = Some(d.date_time);
                        }
                    }
                    exif::CaptureDateSource::FileMtime => {
                        if group_mtime_date.is_none() {
                            group_mtime_date = Some(d.date_time);
                        }
                    }
                }
            } else if group_mtime_date.is_none() {
                group_mtime_date = exif::capture_date_from_mtime(m.mtime_secs).map(|d| d.date_time);
            }
        }
        let group_date: Option<String> = group_exif_date.or(group_mtime_date).or_else(|| {
            group
                .members
                .first()
                .and_then(|m| exif::capture_date_from_mtime(m.mtime_secs).map(|d| d.date_time))
        });

        let rel_subdir =
            render_subdir_path(options.subdir_rule, &group.rel_dir, group_date.as_deref());
        // 每个唯一子目录仅校验一次防符号链接逃逸
        let subdir_check = validated_subdirs
            .entry(rel_subdir.clone())
            .or_insert_with(|| {
                let cand = destination_canonical.join(&rel_subdir);
                let resolved =
                    validate_destination_with_canonical_root(&source_canonical, &cand)?;
                if !resolved.starts_with(&destination_canonical) {
                    return Err("目标子目录的符号链接指向目标之外，已停止导入".into());
                }
                Ok(resolved)
            })
            .clone();

        let subdir_ok = match subdir_check {
            Ok(_) => true,
            Err(err) => {
                // 目标子目录逃逸是安全红线，直接中止规划报错
                return Err(err);
            }
        };
        let _ = subdir_ok;

        let dest_dir_display = if rel_subdir.as_os_str().is_empty() {
            destination_display.clone()
        } else {
            destination_display.join(&rel_subdir)
        };
        let dest_dir_canon = if rel_subdir.as_os_str().is_empty() {
            destination_canonical.clone()
        } else {
            destination_canonical.join(&rel_subdir)
        };

        let group_seq = seq_counter;
        seq_counter = seq_counter.saturating_add(1);

        let rendered_stem = render_name_template(
            &options.name_template,
            &NameTemplateContext {
                name: group.stem.clone(),
                date: group_date.clone(),
                seq: group_seq,
                ..Default::default()
            },
        );

        // 先逐成员做去重判定，区分出真正待传输的成员
        struct MemberDraft {
            member: RawMember,
            suffix: String,
            desired_display: PathBuf,
            desired_canon: PathBuf,
            fast_hash: Option<String>,
            skip: Option<(DuplicateReason, PathBuf)>,
        }

        let mut drafts: Vec<MemberDraft> = Vec::with_capacity(group.members.len());
        for member in group.members {
            let suffix = effective_suffix(&member.source, &group.stem_lower);
            let file_name = format!("{rendered_stem}{suffix}");
            let desired_display = dest_dir_display.join(&file_name);
            let desired_canon = dest_dir_canon.join(&file_name);
            let mut fast_hash: Option<String> = None;
            let mut skip: Option<(DuplicateReason, PathBuf)> = None;

            if options.skip_duplicates {
                // L1：跨会话账本 O(1) 零读卡命中
                if let Some(existing) =
                    l1_map.get(&(member.rel_path.clone(), member.size, member.mtime_secs))
                {
                    skip = Some((DuplicateReason::LedgerL1, PathBuf::from(existing)));
                } else {
                    // 目标精确路径存在且同内容（绝不跟随目标符号链接）
                    if std::fs::symlink_metadata(&desired_canon).is_ok()
                        && files_identical_no_symlink(
                            &member.source,
                            member.size,
                            &mut fast_hash,
                            &desired_canon,
                        )
                        .unwrap_or(false)
                    {
                        skip = Some((
                            DuplicateReason::DestinationIdentical,
                            desired_display.clone(),
                        ));
                    } else if let Some(ref db) = ledger
                        && known_l2_sizes.contains(&member.size)
                    {
                        // L2：仅当账本中存在相同文件大小记录时才采样 192KB 快哈希（新卡/空账本零额外读盘）
                        let hash = match fast_hash.as_deref() {
                            Some(h) => Some(h.to_string()),
                            None => fast_file_hash(&member.source).ok(),
                        };
                        if let Some(h) = hash {
                            fast_hash = Some(h.clone());
                            if let Ok(Some(existing)) = db.find_by_fast_hash(member.size, &h) {
                                skip = Some((DuplicateReason::LedgerL2Hash, PathBuf::from(existing)));
                            }
                        }
                    }
                }
            }

            drafts.push(MemberDraft {
                member,
                suffix,
                desired_display,
                desired_canon,
                fast_hash,
                skip,
            });
        }

        // 整组冲突探测：若组内任一待传输文件被目标盘或同批次前序项占用，整组统一递增相同 `_N` 后缀
        let mut suffix_index: Option<u32> = None;
        let has_conflict = drafts.iter().any(|d| {
            d.skip.is_none()
                && (std::fs::symlink_metadata(&d.desired_canon).is_ok()
                    || reserved_targets.contains(&d.desired_canon))
        });
        if has_conflict {
            let mut n = 1u32;
            loop {
                let all_free = drafts.iter().all(|d| {
                    if d.skip.is_some() {
                        return true;
                    }
                    let cand_name = format!("{rendered_stem}_{n}{}", d.suffix);
                    let cand_canon = dest_dir_canon.join(&cand_name);
                    std::fs::symlink_metadata(&cand_canon).is_err()
                        && !reserved_targets.contains(&cand_canon)
                });
                if all_free {
                    suffix_index = Some(n);
                    break;
                }
                n = n.saturating_add(1);
            }
        }

        for draft in drafts {
            let action = match draft.skip {
                Some((reason, existing)) => PlanAction::SkipDuplicate { reason, existing },
                None => {
                    let (target_display, target_canon, renamed_conflict) = match suffix_index {
                        Some(n) => {
                            let name = format!("{rendered_stem}_{n}{}", draft.suffix);
                            (dest_dir_display.join(&name), dest_dir_canon.join(&name), true)
                        }
                        None => (draft.desired_display.clone(), draft.desired_canon.clone(), false),
                    };
                    reserved_targets.insert(target_canon);
                    PlanAction::Transfer {
                        desired: draft.desired_display,
                        target: target_display,
                        renamed_conflict,
                    }
                }
            };
            items.push(PlannedFile {
                group_id: group.group_id,
                source: draft.member.source,
                rel_path: draft.member.rel_path,
                size: draft.member.size,
                mtime_secs: draft.member.mtime_secs,
                kind: draft.member.kind,
                capture_date: group_date.clone(),
                fast_hash: draft.fast_hash,
                action,
            });
        }
    }

    // 汇总统计与磁盘空间预检
    let mut to_transfer_count = 0usize;
    let mut transfer_groups: HashSet<usize> = HashSet::new();
    let mut duplicate_count = 0usize;
    let mut conflict_count = 0usize;
    let mut skipped_symlink_count = 0usize;
    let mut error_count = 0usize;
    let mut total_bytes = 0u64;
    let mut sample_destination: Option<PathBuf> = None;

    for item in &items {
        match &item.action {
            PlanAction::Transfer {
                target,
                renamed_conflict,
                ..
            } => {
                to_transfer_count += 1;
                transfer_groups.insert(item.group_id);
                if *renamed_conflict {
                    conflict_count += 1;
                }
                total_bytes = total_bytes.saturating_add(item.size);
                if sample_destination.is_none() && item.kind != PlannedFileKind::XmpSidecar {
                    sample_destination = Some(target.clone());
                }
            }
            PlanAction::SkipDuplicate { .. } => duplicate_count += 1,
            PlanAction::SkipSymlink { .. } => skipped_symlink_count += 1,
            PlanAction::Error(_) => error_count += 1,
        }
    }
    let to_transfer_groups = transfer_groups.len();
    if sample_destination.is_none() {
        sample_destination = items.iter().find_map(|item| match &item.action {
            PlanAction::Transfer { target, .. } => Some(target.clone()),
            _ => None,
        });
    }

    let available_bytes = removable::available_disk_space(&destination_canonical).ok();
    let same_fs_move = options.mode == ImportMode::Move
        && is_same_filesystem(&source_canonical, &destination_canonical);
    let insufficient_space = !same_fs_move
        && available_bytes.is_some_and(|avail| total_bytes > avail);

    Ok(ImportPlan {
        source_root,
        source_canonical,
        source_volume_id,
        is_source_removable,
        is_source_read_only,
        destination_display,
        destination_canonical,
        options: options.clone(),
        items,
        to_transfer_count,
        to_transfer_groups,
        duplicate_count,
        conflict_count,
        skipped_symlink_count,
        error_count,
        total_bytes,
        available_bytes,
        insufficient_space,
        sample_destination,
    })
}

/// 并发传输阶段单文件结果。
enum TransferStageResult {
    Copied {
        target: PathBuf,
        bytes: u64,
    },
    MovedSameFs {
        target: PathBuf,
        bytes: u64,
    },
    /// 跨盘 Move 副本已安全落盘（已 `sync_all`），待元数据入库后再删源。
    CrossDeviceStaged {
        target: PathBuf,
        bytes: u64,
        original_stamp: FileStamp,
    },
    /// 副本已落盘但后置收尾失败（如目录同步失败），可安全记 `UndoOp::Copy`，绝不删源。
    CopyFinalizeFailed {
        target: PathBuf,
        error: String,
    },
    /// 副本已落盘但复制期间源已变化，不可删源也不可记 `UndoOp::Copy`。
    SourceChangedAfterCopy {
        error: String,
    },
    Cancelled,
    Failed(String),
}

enum WorkerEvent {
    Started(String),
    Chunk(u64),
    Finished {
        item_index: usize,
        stage: TransferStageResult,
    },
}

/// 阶段 2：执行导入计划（受控并发 + 分块可取消 + 黄金提交序 + 批量元数据/账本 + 缩略图衔接）。
pub fn execute_import_plan(
    plan: &ImportPlan,
    cancel: &AtomicBool,
    progress: impl FnMut(&ImportProgress),
) -> Result<ImportExecutionReport, String> {
    execute_import_plan_with_hooks(
        plan,
        cancel,
        progress,
        |src, target, mode, c, on_chunk| transfer_single_item(src, target, mode, c, on_chunk),
        |src, target, stamp| ops::remove_verified_source(src, target, stamp),
    )
}

fn execute_import_plan_with_hooks(
    plan: &ImportPlan,
    cancel: &AtomicBool,
    mut progress: impl FnMut(&ImportProgress),
    transfer_fn: impl Fn(&Path, &Path, ImportMode, &AtomicBool, &mut dyn FnMut(u64)) -> TransferStageResult
        + Sync,
    remove_src_fn: impl Fn(&Path, &Path, &FileStamp) -> Result<(), OpError>,
) -> Result<ImportExecutionReport, String> {
    if plan.options.mode == ImportMode::Add {
        return Err("添加只打开原目录，不执行文件操作".into());
    }

    let mut report = ImportExecutionReport::default();
    let total_files = plan.items.len();
    let total_bytes = plan.total_bytes;

    // 预先收集可传输任务索引；跳过/错误项直接记账
    let mut transfer_indices: Vec<usize> = Vec::new();
    let mut outcomes: Vec<Option<ImportFileOutcome>> = vec![None; plan.items.len()];
    let mut done_files = 0usize;
    let mut skipped_count = 0usize;
    let mut failed_count = 0usize;

    for (idx, item) in plan.items.iter().enumerate() {
        match &item.action {
            PlanAction::Transfer { .. } => transfer_indices.push(idx),
            PlanAction::SkipDuplicate { reason, .. } => {
                outcomes[idx] = Some(ImportFileOutcome::Skipped(*reason));
                done_files += 1;
                skipped_count += 1;
            }
            PlanAction::SkipSymlink { reason } => {
                outcomes[idx] = Some(ImportFileOutcome::SkippedSymlink(reason.clone()));
                done_files += 1;
                skipped_count += 1;
            }
            PlanAction::Error(err) => {
                outcomes[idx] = Some(ImportFileOutcome::Failed(err.clone()));
                done_files += 1;
                failed_count += 1;
            }
        }
    }

    if cancel.load(Ordering::Relaxed) {
        report.cancelled = true;
        for (idx, item) in plan.items.iter().enumerate() {
            if let Some(out) = outcomes[idx].take() {
                report.results.push((item.source.clone(), out));
            }
        }
        report.skipped = skipped_count;
        report.failed = failed_count;
        return Ok(report);
    }

    // 1. 受控并发文件传输（可移动源限 1 并发避随机读抖动；本地源 2..=4 并发）
    let workers = if plan.is_source_removable {
        1
    } else {
        std::thread::available_parallelism()
            .map(|n| (n.get() / 2).clamp(2, 4))
            .unwrap_or(2)
    }
    .min(transfer_indices.len().max(1));

    let next_cursor = AtomicUsize::new(0);
    let mut stage_results: HashMap<usize, TransferStageResult> =
        HashMap::with_capacity(transfer_indices.len());
    let mut bytes_done = 0u64;
    let mut copied_so_far = 0usize;

    if !transfer_indices.is_empty() {
        let (tx, rx) = std::sync::mpsc::channel::<WorkerEvent>();
        std::thread::scope(|scope| {
            for _ in 0..workers {
                let tx = tx.clone();
                let next_cursor = &next_cursor;
                let transfer_indices = &transfer_indices;
                let transfer_fn = &transfer_fn;
                scope.spawn(move || {
                    loop {
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let pos = next_cursor.fetch_add(1, Ordering::Relaxed);
                        let Some(&item_index) = transfer_indices.get(pos) else {
                            break;
                        };
                        let item = &plan.items[item_index];
                        let PlanAction::Transfer { ref target, .. } = item.action else {
                            continue;
                        };
                        let name = item
                            .source
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let _ = tx.send(WorkerEvent::Started(name));

                        let mut on_chunk = |chunk: u64| {
                            let _ = tx.send(WorkerEvent::Chunk(chunk));
                        };
                        let stage =
                            transfer_fn(&item.source, target, plan.options.mode, cancel, &mut on_chunk);
                        let is_cancelled = matches!(stage, TransferStageResult::Cancelled);
                        let _ = tx.send(WorkerEvent::Finished { item_index, stage });
                        if is_cancelled {
                            break;
                        }
                    }
                });
            }
            drop(tx);

            let mut current_file = String::new();
            for event in rx {
                match event {
                    WorkerEvent::Started(name) => {
                        current_file = name;
                        progress(&ImportProgress {
                            done_files,
                            total_files,
                            bytes_done,
                            total_bytes,
                            current_file: current_file.clone(),
                            copied: copied_so_far,
                            skipped: skipped_count,
                            failed: failed_count,
                        });
                    }
                    WorkerEvent::Chunk(chunk) => {
                        bytes_done = bytes_done.saturating_add(chunk);
                        progress(&ImportProgress {
                            done_files,
                            total_files,
                            bytes_done,
                            total_bytes,
                            current_file: current_file.clone(),
                            copied: copied_so_far,
                            skipped: skipped_count,
                            failed: failed_count,
                        });
                    }
                    WorkerEvent::Finished { item_index, stage } => {
                        match &stage {
                            TransferStageResult::Copied { .. }
                            | TransferStageResult::MovedSameFs { .. }
                            | TransferStageResult::CrossDeviceStaged { .. } => {
                                done_files += 1;
                                copied_so_far += 1;
                            }
                            TransferStageResult::Cancelled => {
                                report.cancelled = true;
                            }
                            TransferStageResult::CopyFinalizeFailed { .. }
                            | TransferStageResult::SourceChangedAfterCopy { .. }
                            | TransferStageResult::Failed(_) => {
                                done_files += 1;
                                failed_count += 1;
                            }
                        }
                        stage_results.insert(item_index, stage);
                        progress(&ImportProgress {
                            done_files,
                            total_files,
                            bytes_done,
                            total_bytes,
                            current_file: current_file.clone(),
                            copied: copied_so_far,
                            skipped: skipped_count,
                            failed: failed_count,
                        });
                    }
                }
            }
        });
    }

    if cancel.load(Ordering::Relaxed) && stage_results.len() < transfer_indices.len() {
        report.cancelled = true;
    }

    // 2. 统一对成功写入涉及的目标父目录做一次目录元数据刷盘（替代每文件一次 dir fsync）
    let mut touched_dirs: HashSet<PathBuf> = HashSet::new();
    for stage in stage_results.values() {
        let target = match stage {
            TransferStageResult::Copied { target, .. }
            | TransferStageResult::MovedSameFs { target, .. }
            | TransferStageResult::CrossDeviceStaged { target, .. } => Some(target),
            _ => None,
        };
        if let Some(parent) = target.and_then(|p| p.parent())
            && touched_dirs.insert(parent.to_path_buf())
        {
            let _ = ops::sync_directory(parent);
        }
    }

    // 3. 只读收集源库元数据（绝不写卡 `.pt/`）并在存在实际元数据时单事务批量写入目标 `.pt/data.db`
    let mut meta_cache = ReadonlyMetadataCache::default();
    let mut meta_records: Vec<ImportedMetadataRecord> = Vec::new();
    for &idx in &transfer_indices {
        let item = &plan.items[idx];
        if item.kind == PlannedFileKind::XmpSidecar {
            continue;
        }
        let target = match stage_results.get(&idx) {
            Some(
                TransferStageResult::Copied { target, .. }
                | TransferStageResult::MovedSameFs { target, .. }
                | TransferStageResult::CrossDeviceStaged { target, .. },
            ) => target,
            _ => continue,
        };
        if let Some(rec) = meta_cache.collect_for_source(
            &plan.source_root,
            &plan.source_canonical,
            &item.source,
            &item.rel_path,
            &plan.destination_display,
            target,
        ) {
            meta_records.push(rec);
        }
    }

    let mut metadata_write_error: Option<String> = None;
    if !meta_records.is_empty() {
        match FolderDb::open_in_dir(&plan.destination_display)
            .and_then(|db| db.write_imported_metadata_batch(&meta_records))
        {
            Ok(written) => report.written_metadata = written,
            Err(e) => {
                metadata_write_error = Some(format!("无法写入目标元数据，跨盘源文件已保留：{e}"));
            }
        }
    }

    // 4. 跨盘 Move 在副本落盘 + 元数据写入成功后验证源身份并删源；同时组装最终结果、UndoOp、账本与缩略图衔接
    // 使用 lazy 构造：全失败/零传输/源缩略图缺失时绝不创建空 `dest/.pt/thumbs`
    let mut ledger_entries: Vec<LedgerEntry> = Vec::new();
    let src_thumb_cache = plan
        .options
        .import_thumb_cache_dir
        .as_ref()
        .map(|d| ThumbnailCache::lazy(d.clone()));
    let dst_thumb_cache = src_thumb_cache.as_ref().map(|_| {
        let dst_dir = plan
            .options
            .dest_thumb_cache_dir
            .clone()
            .unwrap_or_else(|| plan.destination_display.join(".pt").join("thumbs"));
        ThumbnailCache::lazy(dst_dir)
    });

    for idx in transfer_indices {
        let item = &plan.items[idx];
        let Some(stage) = stage_results.remove(&idx) else {
            continue;
        };
        match stage {
            TransferStageResult::Copied { target, bytes } => {
                report.copied += 1;
                report.bytes_transferred = report.bytes_transferred.saturating_add(bytes);
                report.undo_ops.push(UndoOp::Copy {
                    from: item.source.clone(),
                    to: target.clone(),
                });
                if let (Some(sc), Some(dc)) = (&src_thumb_cache, &dst_thumb_cache) {
                    report.carried_thumbs += carry_over_pair_thumbs(
                        sc,
                        dc,
                        &item.source,
                        &target,
                        item.size,
                        plan.options.thumb_size,
                    );
                }
                if plan.options.ledger_path.is_some() {
                    let hash = item
                        .fast_hash
                        .clone()
                        .or_else(|| fast_file_hash(&target).ok());
                    ledger_entries.push(LedgerEntry {
                        volume_id: plan.source_volume_id.clone(),
                        src_rel_path: item.rel_path.clone(),
                        file_size: item.size,
                        mtime_secs: item.mtime_secs,
                        fast_hash: hash,
                        dest_path: target.to_string_lossy().into_owned(),
                    });
                }
                outcomes[idx] = Some(ImportFileOutcome::Transferred(target));
            }
            TransferStageResult::MovedSameFs { target, bytes } => {
                report.copied += 1;
                report.bytes_transferred = report.bytes_transferred.saturating_add(bytes);
                report.undo_ops.push(UndoOp::Move {
                    from: item.source.clone(),
                    to: target.clone(),
                });
                if let (Some(sc), Some(dc)) = (&src_thumb_cache, &dst_thumb_cache) {
                    report.carried_thumbs += carry_over_pair_thumbs(
                        sc,
                        dc,
                        &item.source,
                        &target,
                        item.size,
                        plan.options.thumb_size,
                    );
                }
                if plan.options.ledger_path.is_some() {
                    let hash = item
                        .fast_hash
                        .clone()
                        .or_else(|| fast_file_hash(&target).ok());
                    ledger_entries.push(LedgerEntry {
                        volume_id: plan.source_volume_id.clone(),
                        src_rel_path: item.rel_path.clone(),
                        file_size: item.size,
                        mtime_secs: item.mtime_secs,
                        fast_hash: hash,
                        dest_path: target.to_string_lossy().into_owned(),
                    });
                }
                outcomes[idx] = Some(ImportFileOutcome::Transferred(target));
            }
            TransferStageResult::CrossDeviceStaged {
                target,
                bytes,
                original_stamp,
            } => {
                // 若目标库写元数据失败，绝不删除跨盘源文件，保留目标副本并记 UndoOp::Copy
                if let Some(ref meta_err) = metadata_write_error {
                    report.failed += 1;
                    report.undo_ops.push(UndoOp::Copy {
                        from: item.source.clone(),
                        to: target,
                    });
                    outcomes[idx] = Some(ImportFileOutcome::Failed(meta_err.clone()));
                    continue;
                }
                match remove_src_fn(&item.source, &target, &original_stamp) {
                    Ok(()) => {
                        report.copied += 1;
                        report.bytes_transferred = report.bytes_transferred.saturating_add(bytes);
                        report.undo_ops.push(UndoOp::Move {
                            from: item.source.clone(),
                            to: target.clone(),
                        });
                        if let (Some(sc), Some(dc)) = (&src_thumb_cache, &dst_thumb_cache) {
                            report.carried_thumbs += carry_over_pair_thumbs(
                                sc,
                                dc,
                                &item.source,
                                &target,
                                item.size,
                                plan.options.thumb_size,
                            );
                        }
                        if plan.options.ledger_path.is_some() {
                            let hash = item
                                .fast_hash
                                .clone()
                                .or_else(|| fast_file_hash(&target).ok());
                            ledger_entries.push(LedgerEntry {
                                volume_id: plan.source_volume_id.clone(),
                                src_rel_path: item.rel_path.clone(),
                                file_size: item.size,
                                mtime_secs: item.mtime_secs,
                                fast_hash: hash,
                                dest_path: target.to_string_lossy().into_owned(),
                            });
                        }
                        outcomes[idx] = Some(ImportFileOutcome::Transferred(target));
                    }
                    Err(e @ OpError::SourceRemovalFailed { .. }) => {
                        // 副本已完整落盘、源未删 → 必须记 UndoOp::Copy（不能假装 Move 成功或漏记撤销）
                        report.failed += 1;
                        report.undo_ops.push(UndoOp::Copy {
                            from: item.source.clone(),
                            to: target,
                        });
                        outcomes[idx] = Some(ImportFileOutcome::Failed(e.to_string()));
                    }
                    Err(e @ OpError::SourceChangedAfterCopy { .. }) => {
                        // 源已变，副本可能是旧图唯一副本，禁止提供 Copy 删除撤销
                        report.failed += 1;
                        report.not_undoable += 1;
                        outcomes[idx] = Some(ImportFileOutcome::Failed(e.to_string()));
                    }
                    Err(e) => {
                        report.failed += 1;
                        outcomes[idx] = Some(ImportFileOutcome::Failed(e.to_string()));
                    }
                }
            }
            TransferStageResult::CopyFinalizeFailed { target, error } => {
                report.failed += 1;
                report.undo_ops.push(UndoOp::Copy {
                    from: item.source.clone(),
                    to: target,
                });
                outcomes[idx] = Some(ImportFileOutcome::Failed(error));
            }
            TransferStageResult::SourceChangedAfterCopy { error } => {
                report.failed += 1;
                report.not_undoable += 1;
                outcomes[idx] = Some(ImportFileOutcome::Failed(error));
            }
            TransferStageResult::Cancelled => {
                report.cancelled = true;
            }
            TransferStageResult::Failed(err) => {
                report.failed += 1;
                outcomes[idx] = Some(ImportFileOutcome::Failed(err));
            }
        }
    }

    // 5. 批量写跨会话账本（尽力而为，不覆写已成功的文件结果）
    if !ledger_entries.is_empty()
        && let Some(ref ledger_path) = plan.options.ledger_path
        && let Ok(ledger) = ImportLedger::open(ledger_path)
    {
        let _ = ledger.record_batch(&ledger_entries);
    }

    report.skipped = skipped_count;
    report.failed += failed_count.saturating_sub(report.failed);
    // 重新精确核算结果列表与计数，保证严格一致
    let mut final_copied = 0usize;
    let mut final_skipped = 0usize;
    let mut final_failed = 0usize;
    for (idx, item) in plan.items.iter().enumerate() {
        if let Some(outcome) = outcomes[idx].take() {
            match &outcome {
                ImportFileOutcome::Transferred(_) => final_copied += 1,
                ImportFileOutcome::Skipped(_) | ImportFileOutcome::SkippedSymlink(_) => {
                    final_skipped += 1
                }
                ImportFileOutcome::Failed(_) => final_failed += 1,
            }
            report.results.push((item.source.clone(), outcome));
        }
    }
    report.copied = final_copied;
    report.skipped = final_skipped;
    report.failed = final_failed;

    Ok(report)
}

/// 衔接单张图片在 `import-thumbs` 中已生成的 440px 网格缩略图与 2560px 母版（若存在）。
fn carry_over_pair_thumbs(
    src_cache: &ThumbnailCache,
    dst_cache: &ThumbnailCache,
    src_path: &Path,
    dst_path: &Path,
    file_size: u64,
    thumb_size: u32,
) -> usize {
    let Some(format) = src_path
        .extension()
        .and_then(|e| e.to_str())
        .and_then(ImageFormat::from_extension)
    else {
        return 0;
    };
    if format.is_other() {
        return 0;
    }
    let is_raw = matches!(format, ImageFormat::Raw(_));
    let src_sf = SourceFile {
        path: src_path.to_path_buf(),
        format: format.clone(),
        file_size: Some(file_size),
    };
    let dst_sf = SourceFile {
        path: dst_path.to_path_buf(),
        format,
        file_size: Some(file_size),
    };
    let mut count = 0usize;
    if carry_over_cached_thumb(src_cache, dst_cache, &src_sf, &dst_sf, thumb_size, "std")
        .unwrap_or(false)
    {
        count += 1;
    }
    if carry_over_cached_thumb(
        src_cache,
        dst_cache,
        &src_sf,
        &dst_sf,
        MASTER_THUMB_SIZE,
        "std",
    )
    .unwrap_or(false)
    {
        count += 1;
    }
    if is_raw
        && carry_over_cached_thumb(src_cache, dst_cache, &src_sf, &dst_sf, u32::MAX, "std")
            .unwrap_or(false)
    {
        count += 1;
    }
    count
}

fn transfer_single_item(
    source: &Path,
    target: &Path,
    mode: ImportMode,
    cancel: &AtomicBool,
    mut on_chunk: impl FnMut(u64),
) -> TransferStageResult {
    if cancel.load(Ordering::Relaxed) {
        return TransferStageResult::Cancelled;
    }
    match mode {
        ImportMode::Copy => match ops::copy_file_streaming(
            source,
            target,
            StreamCopyOptions {
                overwrite: false,
                sync_file: false,
                sync_parent_dir: false,
                clear_readonly_on_dest: true,
            },
            cancel,
            on_chunk,
        ) {
            Ok(bytes) => TransferStageResult::Copied {
                target: target.to_path_buf(),
                bytes,
            },
            Err(OpError::Cancelled) => TransferStageResult::Cancelled,
            Err(e @ OpError::CopyFinalizeFailed { .. }) => TransferStageResult::CopyFinalizeFailed {
                target: target.to_path_buf(),
                error: e.to_string(),
            },
            Err(e @ OpError::SourceChangedAfterCopy { .. }) => {
                TransferStageResult::SourceChangedAfterCopy {
                    error: e.to_string(),
                }
            }
            Err(e) => TransferStageResult::Failed(e.to_string()),
        },
        ImportMode::Move => {
            let original_stamp = match FileStamp::read(source) {
                Ok(s) => s,
                Err(e) => return TransferStageResult::Failed(e.to_string()),
            };
            let src_len = std::fs::metadata(source).map(|m| m.len()).unwrap_or(0);
            match ops::try_rename_no_replace(source, target) {
                Ok(()) => {
                    if let Ok(meta) = std::fs::metadata(target) {
                        let mut perms = meta.permissions();
                        if ops::make_owner_writable(&mut perms) {
                            let _ = std::fs::set_permissions(target, perms);
                        }
                    }
                    if src_len > 0 {
                        on_chunk(src_len);
                    }
                    TransferStageResult::MovedSameFs {
                        target: target.to_path_buf(),
                        bytes: src_len,
                    }
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::CrossesDevices | std::io::ErrorKind::Unsupported
                    ) =>
                {
                    match ops::copy_file_streaming(
                        source,
                        target,
                        StreamCopyOptions {
                            overwrite: false,
                            sync_file: true,
                            sync_parent_dir: false,
                            clear_readonly_on_dest: true,
                        },
                        cancel,
                        on_chunk,
                    ) {
                        Ok(bytes) => TransferStageResult::CrossDeviceStaged {
                            target: target.to_path_buf(),
                            bytes,
                            original_stamp,
                        },
                        Err(OpError::Cancelled) => TransferStageResult::Cancelled,
                        Err(e @ OpError::CopyFinalizeFailed { .. }) => {
                            TransferStageResult::CopyFinalizeFailed {
                                target: target.to_path_buf(),
                                error: e.to_string(),
                            }
                        }
                        Err(e @ OpError::SourceChangedAfterCopy { .. }) => {
                            TransferStageResult::SourceChangedAfterCopy {
                                error: e.to_string(),
                            }
                        }
                        Err(e) => TransferStageResult::Failed(e.to_string()),
                    }
                }
                Err(err) => TransferStageResult::Failed(err.to_string()),
            }
        }
        ImportMode::Add => unreachable!(),
    }
}

/// 兼容旧版入口：保持原有参数、校验语义与返回结构，内部改用安全只读源库、
/// 分块可取消复制（保留 mtime）、无符号链接跟踪去重与正确元数据提交序。
pub fn execute_import(
    root: &Path,
    sources: &[PathBuf],
    options: &ImportOptions,
    cancel: &AtomicBool,
    mut progress: impl FnMut(usize, usize, &Path),
) -> Result<ImportReport, String> {
    if options.mode == ImportMode::Add {
        return Err("添加只打开原目录，不执行文件操作".into());
    }
    let source_root = lexical_normalize_path(root)?;
    let root_canonical = root.canonicalize().map_err(|e| e.to_string())?;
    let dest_display = lexical_normalize_path(&options.destination)?;
    let dest_canonical =
        validate_destination_with_canonical_root(&root_canonical, &options.destination)?;

    let mut seen = HashSet::new();
    let mut validated_subdirs: HashMap<PathBuf, PathBuf> = HashMap::new();
    let mut planned: Vec<(PathBuf, String, PathBuf, PathBuf)> = Vec::new();
    for source in sources {
        if std::fs::symlink_metadata(source)
            .map_err(|e| e.to_string())?
            .file_type()
            .is_symlink()
        {
            return Err(format!(
                "来源照片是符号链接，请选择实际照片：{}",
                source.display()
            ));
        }
        let canonical = source.canonicalize().map_err(|e| e.to_string())?;
        if !source.is_file() {
            return Err(format!("不是文件：{}", source.display()));
        }
        let relative = canonical
            .strip_prefix(&root_canonical)
            .map_err(|_| "源文件不在来源目录内")?;
        let rel_path = relative.to_string_lossy().replace('\\', "/");
        let parent_rel = if options.preserve_folders {
            relative.parent().unwrap_or(Path::new("")).to_path_buf()
        } else {
            PathBuf::new()
        };
        if !seen.insert(canonical) {
            continue;
        }
        let name = output_name(source, &options.name_template, planned.len() as u32 + 1)?;
        let parent_canon = if let Some(cached) = validated_subdirs.get(&parent_rel) {
            cached.clone()
        } else {
            let p = validate_destination_with_canonical_root(
                &root_canonical,
                &dest_canonical.join(&parent_rel),
            )?;
            if !p.starts_with(&dest_canonical) {
                return Err("目标子目录的符号链接指向目标之外，已停止导入".into());
            }
            validated_subdirs.insert(parent_rel.clone(), p.clone());
            p
        };
        let parent_display = if parent_rel.as_os_str().is_empty() {
            dest_display.clone()
        } else {
            dest_display.join(&parent_rel)
        };
        planned.push((
            source.clone(),
            rel_path,
            parent_display.join(&name),
            parent_canon.join(name),
        ));
    }

    let mut report = ImportReport::default();
    let mut meta_cache = ReadonlyMetadataCache::default();
    let mut pending_meta: Vec<ImportedMetadataRecord> = Vec::new();
    let mut cross_device_staged: Vec<(usize, PathBuf, PathBuf, FileStamp)> = Vec::new();
    let mut touched_dirs: HashSet<PathBuf> = HashSet::new();

    for (source, rel_path, desired_display, desired_canon) in &planned {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        let result = (|| -> Result<Option<PathBuf>, String> {
            let occupied = std::fs::symlink_metadata(desired_canon).is_ok();
            if occupied && options.skip_duplicates {
                let src_size = std::fs::symlink_metadata(source)
                    .map_err(|e| e.to_string())?
                    .len();
                let mut hash = None;
                if files_identical_no_symlink(source, src_size, &mut hash, desired_canon)
                    .unwrap_or(false)
                {
                    return Ok(None); // 跳过绝不删源，尤其是移动模式。
                }
            }
            let target_display = if occupied {
                crate::copy::unique_dest(desired_display)
            } else {
                desired_display.clone()
            };
            if let Some(parent) = target_display.parent() {
                touched_dirs.insert(parent.to_path_buf());
            }
            match transfer_single_item(source, &target_display, options.mode, cancel, |_| {}) {
                TransferStageResult::Copied { target, .. } => {
                    if let Some(rec) = meta_cache.collect_for_source(
                        &source_root,
                        &root_canonical,
                        source,
                        rel_path,
                        &dest_display,
                        &target,
                    ) {
                        pending_meta.push(rec);
                    }
                    report.undo_ops.push(UndoOp::Copy {
                        from: source.clone(),
                        to: target.clone(),
                    });
                    Ok(Some(target))
                }
                TransferStageResult::MovedSameFs { target, .. } => {
                    if let Some(rec) = meta_cache.collect_for_source(
                        &source_root,
                        &root_canonical,
                        source,
                        rel_path,
                        &dest_display,
                        &target,
                    ) {
                        pending_meta.push(rec);
                    }
                    report.undo_ops.push(UndoOp::Move {
                        from: source.clone(),
                        to: target.clone(),
                    });
                    Ok(Some(target))
                }
                TransferStageResult::CrossDeviceStaged {
                    target,
                    original_stamp,
                    ..
                } => {
                    if let Some(rec) = meta_cache.collect_for_source(
                        &source_root,
                        &root_canonical,
                        source,
                        rel_path,
                        &dest_display,
                        &target,
                    ) {
                        pending_meta.push(rec);
                    }
                    let res_idx = report.results.len();
                    cross_device_staged.push((res_idx, source.clone(), target.clone(), original_stamp));
                    Ok(Some(target))
                }
                TransferStageResult::CopyFinalizeFailed { target, error } => {
                    report.undo_ops.push(UndoOp::Copy {
                        from: source.clone(),
                        to: target,
                    });
                    Err(error)
                }
                TransferStageResult::SourceChangedAfterCopy { error } => Err(error),
                TransferStageResult::Cancelled => {
                    report.cancelled = true;
                    Err("操作已取消".into())
                }
                TransferStageResult::Failed(e) => Err(e),
            }
        })();
        if report.cancelled && matches!(&result, Err(e) if e == "操作已取消") {
            break;
        }
        report.results.push((source.clone(), result));
        progress(report.results.len(), planned.len(), source);
    }

    for dir in touched_dirs {
        let _ = ops::sync_directory(&dir);
    }

    let meta_err = if !pending_meta.is_empty() {
        FolderDb::open_in_dir(&dest_display)
            .and_then(|db| db.write_imported_metadata_batch(&pending_meta))
            .err()
            .map(|e| format!("无法保存元数据，源文件未动：{e}"))
    } else {
        None
    };

    for (res_idx, source, target, original_stamp) in cross_device_staged {
        if let Some(ref e) = meta_err {
            report.undo_ops.push(UndoOp::Copy {
                from: source,
                to: target,
            });
            report.results[res_idx].1 = Err(e.clone());
            continue;
        }
        match ops::remove_verified_source(&source, &target, &original_stamp) {
            Ok(()) => {
                report.undo_ops.push(UndoOp::Move {
                    from: source,
                    to: target,
                });
            }
            Err(e @ OpError::SourceRemovalFailed { .. }) => {
                report.undo_ops.push(UndoOp::Copy {
                    from: source,
                    to: target,
                });
                report.results[res_idx].1 = Err(e.to_string());
            }
            Err(e) => {
                report.results[res_idx].1 = Err(e.to_string());
            }
        }
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn options(dest: &Path, mode: ImportMode) -> ImportOptions {
        ImportOptions {
            mode,
            destination: dest.into(),
            preserve_folders: true,
            skip_duplicates: true,
            name_template: "{name}".into(),
        }
    }

    #[test]
    fn test_import_copy_move_conflicts_and_duplicates() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("card");
        let dest = temp.path().join("computer");
        std::fs::create_dir_all(root.join("DCIM")).unwrap();
        let source = root.join("DCIM/a.jpg");
        std::fs::write(&source, b"new photo").unwrap();
        let cancel = AtomicBool::new(false);
        let report = execute_import(
            &root,
            &[source.clone(), source.clone()],
            &options(&dest, ImportMode::Copy),
            &cancel,
            |_, _, _| {},
        )
        .unwrap();
        assert_eq!(report.results.len(), 1);
        assert_eq!(
            std::fs::read(dest.join("DCIM/a.jpg")).unwrap(),
            b"new photo"
        );
        assert!(source.exists());
        let report = execute_import(
            &root,
            &[source.clone()],
            &options(&dest, ImportMode::Move),
            &cancel,
            |_, _, _| {},
        )
        .unwrap();
        assert_eq!(report.results[0].1.as_ref().unwrap(), &None);
        assert!(source.exists(), "跳过重复时绝不能删除源文件");
        std::fs::write(dest.join("DCIM/a.jpg"), b"old photo").unwrap();
        let report = execute_import(
            &root,
            &[source.clone()],
            &options(&dest, ImportMode::Move),
            &cancel,
            |_, _, _| {},
        )
        .unwrap();
        assert!(!source.exists());
        assert_eq!(
            std::fs::read(dest.join("DCIM/a.jpg")).unwrap(),
            b"old photo"
        );
        assert_eq!(
            std::fs::read(dest.join("DCIM/a_1.jpg")).unwrap(),
            b"new photo"
        );
        assert_eq!(report.undo_ops.len(), 1);
    }

    #[test]
    fn test_import_validation_and_cancellation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("card");
        std::fs::create_dir(&root).unwrap();
        let source = root.join("a.jpg");
        std::fs::write(&source, b"photo").unwrap();
        assert!(validate_destination(&root, &root.join("nested/../output")).is_err());
        assert!(output_name(&source, "{date}", 1).is_err());
        assert_eq!(
            output_name(&source, "trip_{seq}_{name}", 12).unwrap(),
            "trip_012_a.jpg"
        );
        let dest = temp.path().join("out");
        let report = execute_import(
            &root,
            &[source.clone()],
            &options(&dest, ImportMode::Move),
            &AtomicBool::new(true),
            |_, _, _| {},
        )
        .unwrap();
        assert!(report.cancelled);
        assert!(source.exists());
        assert!(!dest.exists());
        assert!(
            execute_import(
                &root,
                &[temp.path().join("outside.jpg")],
                &options(&dest, ImportMode::Copy),
                &AtomicBool::new(false),
                |_, _, _| {}
            )
            .is_err()
        );
    }

    #[test]
    fn test_import_nested_metadata_uses_destination_root_and_full_keyword_paths() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("card");
        std::fs::create_dir_all(root.join("DCIM")).unwrap();
        let photo = root.join("DCIM/a.jpg");
        std::fs::write(&photo, b"photo").unwrap();
        let db = FolderDb::open_in_dir(&root).unwrap();
        db.set_keywords(photo.to_string_lossy().as_ref(), &["鸟".into()])
            .unwrap();
        db.put_adjustments(
            "DCIM/a.jpg",
            &photo_domain::AdjustParams {
                exposure: 1.0,
                ..Default::default()
            },
        )
        .unwrap();
        let dest = temp.path().join("out");
        let report = execute_import(
            &root,
            &[photo.clone()],
            &options(&dest, ImportMode::Move),
            &AtomicBool::new(false),
            |_, _, _| {},
        )
        .unwrap();
        assert!(report.results[0].1.is_ok());
        let target = FolderDb::open_in_dir(&dest).unwrap();
        assert_eq!(
            target.all_keywords().unwrap().get("DCIM/a.jpg"),
            Some(&vec!["鸟".into()])
        );
        assert_eq!(
            target
                .get_adjustments("DCIM/a.jpg")
                .unwrap()
                .unwrap()
                .exposure,
            1.0
        );
        let mut journal = crate::undo::OpJournal::new();
        journal.record(report.undo_ops);
        assert!(journal.undo_last().iter().all(|r| r.result.is_ok()));
        assert!(photo.exists());
        assert_eq!(
            db.get_adjustments("DCIM/a.jpg").unwrap().unwrap().exposure,
            1.0
        );
    }

    #[test]
    fn test_import_single_file_failure_continues_without_removing_other_sources() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("card");
        std::fs::create_dir(&root).unwrap();
        let paths: Vec<_> = ["a.jpg", "b.jpg", "c.jpg"].map(|n| root.join(n)).into();
        for path in &paths {
            std::fs::write(path, b"photo").unwrap();
        }
        let dest = temp.path().join("out");
        let report = execute_import(
            &root,
            &paths,
            &options(&dest, ImportMode::Copy),
            &AtomicBool::new(false),
            |done, _, _| {
                if done == 1 {
                    std::fs::remove_file(&paths[1]).unwrap();
                }
            },
        )
        .unwrap();
        assert_eq!(report.results.len(), 3);
        assert!(report.results[1].1.is_err());
        assert!(dest.join("a.jpg").is_file());
        assert!(dest.join("c.jpg").is_file());
        assert!(paths[0].is_file());
        assert!(paths[2].is_file());
    }

    #[cfg(unix)]
    #[test]
    fn test_import_rejects_target_subdirectory_symlink_escape() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("card");
        let dest = temp.path().join("out");
        std::fs::create_dir_all(root.join("DCIM")).unwrap();
        std::fs::create_dir(&dest).unwrap();
        let photo = root.join("DCIM/a.jpg");
        std::fs::write(&photo, b"photo").unwrap();
        std::os::unix::fs::symlink(root.join("DCIM"), dest.join("DCIM")).unwrap();
        assert!(
            execute_import(
                &root,
                &[photo.clone()],
                &options(&dest, ImportMode::Move),
                &AtomicBool::new(false),
                |_, _, _| {}
            )
            .is_err()
        );
        assert!(photo.is_file());
        let alias = root.join("alias.jpg");
        std::os::unix::fs::symlink(&photo, &alias).unwrap();
        let error = execute_import(
            &root,
            &[alias],
            &options(&temp.path().join("plain"), ImportMode::Move),
            &AtomicBool::new(false),
            |_, _, _| {},
        )
        .unwrap_err();
        assert!(error.contains("来源照片是符号链接"));
        assert!(photo.is_file(), "移动链接不能误删它所指向的原照片");
    }

    #[test]
    fn test_import_cancel_between_files_and_keep_marks_on_move() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("card");
        std::fs::create_dir(&root).unwrap();
        let a = root.join("a.jpg");
        let b = root.join("b.jpg");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let db = FolderDb::open_in_dir(&root).unwrap();
        db.put_xmp(
            &a,
            &photo_domain::XmpMetadata {
                rating: 5,
                color_label: "Red".into(),
                flag: "Pick".into(),
            },
        )
        .unwrap();
        let cancel = AtomicBool::new(false);
        let dest = temp.path().join("out");
        let report = execute_import(
            &root,
            &[a.clone(), b.clone()],
            &options(&dest, ImportMode::Move),
            &cancel,
            |_, _, _| {
                cancel.store(true, Ordering::Relaxed);
            },
        )
        .unwrap();
        assert!(report.cancelled);
        assert!(!a.exists());
        assert!(b.exists());
        assert_eq!(
            FolderDb::open_in_dir(&dest)
                .unwrap()
                .get_xmp(&dest.join("a.jpg"))
                .unwrap()
                .unwrap()
                .rating,
            5
        );
    }

    #[test]
    fn test_plan_and_execute_capture_group_pairing_seq_conflict_and_xmp() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("card");
        let dest = temp.path().join("photos");
        std::fs::create_dir_all(root.join("DCIM")).unwrap();
        std::fs::create_dir_all(&dest).unwrap();

        let jpg = root.join("DCIM/IMG_0001.JPG");
        let raw = root.join("DCIM/IMG_0001.CR3");
        let xmp = root.join("DCIM/IMG_0001.xmp");
        std::fs::write(&jpg, b"jpeg-payload").unwrap();
        std::fs::write(&raw, b"raw-payload-longer").unwrap();
        std::fs::write(&xmp, b"<xmp>rating=5</xmp>").unwrap();

        // 目标已有不同内容的 bird_0001.JPG → 整组应统一加 _1 保持成对
        std::fs::write(dest.join("bird_0001.JPG"), b"different").unwrap();

        let opts = ImportPlanOptions {
            mode: ImportMode::Copy,
            destination: dest.clone(),
            subdir_rule: SubdirRule::Flat,
            name_template: "bird_{seq:4}".into(),
            seq_start: 1,
            skip_duplicates: true,
            pair_raw_and_xmp: true,
            ledger_path: Some(temp.path().join("ledger.db")),
            import_thumb_cache_dir: Some(temp.path().join("import-thumbs")),
            dest_thumb_cache_dir: None,
            thumb_size: 440,
        };
        // 预先在 import-thumbs 写入源缩略图，验证导入后自动衔接至 dest/.pt/thumbs
        let import_cache = ThumbnailCache::new(temp.path().join("import-thumbs"));
        let src_sf = SourceFile {
            path: jpg.clone(),
            format: ImageFormat::Jpeg,
            file_size: Some(b"jpeg-payload".len() as u64),
        };
        std::fs::write(import_cache.expected_path(&src_sf, 440, "std"), b"thumb-ok").unwrap();

        let cancel = AtomicBool::new(false);
        // 仅传入 JPG，应自动配对同目录 CR3 和 xmp，且共享序号 0001 和冲突后缀 _1
        let plan = plan_import(&root, &[jpg.clone()], &opts, &cancel).unwrap();
        assert_eq!(plan.to_transfer_count, 3);
        assert_eq!(plan.to_transfer_groups, 1);
        assert_eq!(plan.conflict_count, 3);
        assert!(!plan.insufficient_space);
        assert!(plan.available_bytes.unwrap_or(0) > 0);
        assert_eq!(
            plan.sample_destination,
            Some(dest.join("bird_0001_1.JPG"))
        );

        let mut progress_events = Vec::new();
        let report = execute_import_plan(&plan, &cancel, |p| progress_events.push(p.clone())).unwrap();
        assert_eq!(report.copied, 3);
        assert_eq!(report.failed, 0);
        assert_eq!(report.carried_thumbs, 1);
        assert!(dest.join("bird_0001_1.JPG").is_file());
        assert!(dest.join("bird_0001_1.CR3").is_file());
        assert!(dest.join("bird_0001_1.xmp").is_file());
        // 源卡绝不建 .pt/ 目录
        assert!(!root.join(".pt").exists());
        // 目标库因无源元数据也不应建空 .pt/data.db
        assert!(!dest.join(".pt/data.db").exists());
        // 目标缩略图已衔接就绪
        let dst_cache = ThumbnailCache::new(dest.join(".pt/thumbs"));
        let dst_sf = SourceFile {
            path: dest.join("bird_0001_1.JPG"),
            format: ImageFormat::Jpeg,
            file_size: Some(b"jpeg-payload".len() as u64),
        };
        assert_eq!(
            std::fs::read(dst_cache.expected_path(&dst_sf, 440, "std")).unwrap(),
            b"thumb-ok"
        );
        assert!(!progress_events.is_empty());

        // 二次导入同一张卡（即使换成按日期子目录和全新命名模板）：L1 账本零读卡全部跳过！
        let opts2 = ImportPlanOptions {
            subdir_rule: SubdirRule::ByDateY_Ymd,
            name_template: "trip_{date}_{seq}".into(),
            ..opts
        };
        let plan2 = plan_import(&root, &[jpg.clone()], &opts2, &cancel).unwrap();
        assert_eq!(plan2.to_transfer_count, 0);
        assert_eq!(plan2.duplicate_count, 3);
        assert!(plan2.items.iter().all(|it| matches!(
            it.action,
            PlanAction::SkipDuplicate {
                reason: DuplicateReason::LedgerL1,
                ..
            }
        )));
    }

    #[cfg(unix)]
    #[test]
    fn test_plan_import_skips_single_symlink_and_aligns_symlink_destination_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("card");
        let real_dest = temp.path().join("real_dest");
        let link_dest = temp.path().join("link_dest");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&real_dest).unwrap();
        std::os::unix::fs::symlink(&real_dest, &link_dest).unwrap();

        let good = root.join("good.jpg");
        let alias = root.join("alias.jpg");
        std::fs::write(&good, b"real-image").unwrap();
        std::os::unix::fs::symlink(&good, &alias).unwrap();

        // 在源目录写元数据，验证只读打开且写入目标 link_dest 时路径键与 link_dest 一致
        {
            let src_db = FolderDb::open_in_dir(&root).unwrap();
            src_db
                .put_xmp(
                    &good,
                    &XmpMetadata {
                        rating: 5,
                        color_label: "Blue".into(),
                        flag: "Pick".into(),
                    },
                )
                .unwrap();
        }

        let opts = ImportPlanOptions {
            mode: ImportMode::Copy,
            destination: link_dest.clone(),
            subdir_rule: SubdirRule::Flat,
            pair_raw_and_xmp: false,
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let plan = plan_import(&root, &[alias.clone(), good.clone()], &opts, &cancel).unwrap();
        // 单条符号链接按条跳过，不阻断 good.jpg
        assert_eq!(plan.skipped_symlink_count, 1);
        assert_eq!(plan.to_transfer_count, 1);

        let report = execute_import_plan(&plan, &cancel, |_| {}).unwrap();
        assert_eq!(report.copied, 1);
        assert_eq!(report.skipped, 1);
        assert_eq!(report.failed, 0);
        assert_eq!(report.written_metadata, 1);

        // 按用户打开的 link_dest 路径查询目标库，必须精准命中！
        let dst_db = FolderDb::open_readonly_in_dir(&link_dest)
            .unwrap()
            .expect("目标库应存在");
        assert_eq!(
            dst_db.get_xmp(&link_dest.join("good.jpg")).unwrap().unwrap().rating,
            5
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_destination_symlink_never_followed_during_dedup() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("card");
        let dest = temp.path().join("out");
        let secret = temp.path().join("secret.txt");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(&secret, b"same-content").unwrap();
        let src = root.join("a.jpg");
        std::fs::write(&src, b"same-content").unwrap();
        // 目标同名位置是指向外部文件的符号链接
        std::os::unix::fs::symlink(&secret, dest.join("a.jpg")).unwrap();

        let opts = ImportPlanOptions {
            mode: ImportMode::Copy,
            destination: dest.clone(),
            subdir_rule: SubdirRule::Flat,
            skip_duplicates: true,
            pair_raw_and_xmp: false,
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let plan = plan_import(&root, &[src], &opts, &cancel).unwrap();
        // 绝不跟随目标符号链接判重：应视作冲突改名 a_1.jpg
        assert_eq!(plan.duplicate_count, 0);
        assert_eq!(plan.conflict_count, 1);
        assert_eq!(plan.sample_destination, Some(dest.join("a_1.jpg")));
    }

    #[test]
    fn test_by_date_subdir_uses_exif_original() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("card");
        let dest = temp.path().join("archive");
        std::fs::create_dir_all(&root).unwrap();

        // 构造带 EXIF DateTimeOriginal=2024:08:19 06:30:00 的最小 JPEG
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&0x002Au16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x8769u16.to_le_bytes());
        tiff.extend_from_slice(&4u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&26u32.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
        let dt = b"2024:08:19 06:30:00\0";
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x9003u16.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&(dt.len() as u32).to_le_bytes());
        tiff.extend_from_slice(&44u32.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
        tiff.extend_from_slice(dt);

        let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        let seg_len = (2 + 6 + tiff.len()) as u16;
        jpg.extend_from_slice(&seg_len.to_be_bytes());
        jpg.extend_from_slice(b"Exif\0\0");
        jpg.extend_from_slice(&tiff);
        jpg.extend_from_slice(&[0xFF, 0xD9]);

        let src = root.join("DSC_0042.JPG");
        std::fs::write(&src, &jpg).unwrap();

        let opts = ImportPlanOptions {
            mode: ImportMode::Copy,
            destination: dest.clone(),
            subdir_rule: SubdirRule::ByDateY_Ymd,
            name_template: "{date}_{name}".into(),
            pair_raw_and_xmp: false,
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let plan = plan_import(&root, &[src], &opts, &cancel).unwrap();
        assert_eq!(
            plan.sample_destination,
            Some(dest.join("2024/2024-08-19/20240819_DSC_0042.JPG"))
        );
        let report = execute_import_plan(&plan, &cancel, |_| {}).unwrap();
        assert_eq!(report.copied, 1);
        assert!(dest.join("2024/2024-08-19/20240819_DSC_0042.JPG").is_file());
    }

    #[test]
    fn test_all_failed_creates_neither_target_db_nor_target_thumbs() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("card");
        let dest = temp.path().join("out");
        std::fs::create_dir_all(&root).unwrap();
        let missing_src = root.join("gone.jpg");
        std::fs::write(&missing_src, b"will-vanish").unwrap();

        let opts = ImportPlanOptions {
            mode: ImportMode::Copy,
            destination: dest.clone(),
            subdir_rule: SubdirRule::Flat,
            pair_raw_and_xmp: false,
            import_thumb_cache_dir: Some(temp.path().join("import-thumbs")),
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let plan = plan_import(&root, &[missing_src.clone()], &opts, &cancel).unwrap();
        // 规划后源文件消失 → 执行全部失败
        std::fs::remove_file(&missing_src).unwrap();
        let report = execute_import_plan(&plan, &cancel, |_| {}).unwrap();
        assert_eq!(report.copied, 0);
        assert_eq!(report.failed, 1);
        assert!(!dest.join(".pt/data.db").exists(), "全失败绝不建空 data.db");
        assert!(!dest.join(".pt/thumbs").exists(), "全失败绝不建空 .pt/thumbs");
    }

    #[cfg(unix)]
    #[test]
    fn test_same_fs_move_preserves_metadata_for_symlink_source_and_inner_overrides_outer() {
        let temp = tempfile::tempdir().unwrap();
        let real_root = temp.path().join("real_card");
        let link_root = temp.path().join("link_card");
        let dest = temp.path().join("dest");
        std::fs::create_dir_all(real_root.join("DCIM")).unwrap();
        std::os::unix::fs::symlink(&real_root, &link_root).unwrap();

        let real_photo = real_root.join("DCIM/a.jpg");
        let link_photo = link_root.join("DCIM/a.jpg");
        std::fs::write(&real_photo, b"photo-bytes").unwrap();

        // 外层 real_card 库写 rating=2 + exposure=0.3（以 canonical 路径建键）
        {
            let outer_db = FolderDb::open_in_dir(&real_root).unwrap();
            outer_db
                .put_xmp(
                    &real_photo,
                    &XmpMetadata {
                        rating: 2,
                        color_label: "Red".into(),
                        flag: String::new(),
                    },
                )
                .unwrap();
            outer_db
                .put_adjustments(
                    "DCIM/a.jpg",
                    &AdjustParams {
                        exposure: 0.3,
                        ..Default::default()
                    },
                )
                .unwrap();
            outer_db
                .set_keywords(real_photo.to_string_lossy().as_ref(), &["外层词".into()])
                .unwrap();
        }
        // 内层 real_card/DCIM 库写 rating=5 + exposure=1.5（内层必须覆盖外层，外层关键词补位）
        {
            let inner_db = FolderDb::open_in_dir(&real_root.join("DCIM")).unwrap();
            inner_db
                .put_xmp(
                    &real_photo,
                    &XmpMetadata {
                        rating: 5,
                        color_label: "Green".into(),
                        flag: "Pick".into(),
                    },
                )
                .unwrap();
            inner_db
                .put_adjustments(
                    "a.jpg",
                    &AdjustParams {
                        exposure: 1.5,
                        ..Default::default()
                    },
                )
                .unwrap();
        }

        // 通过符号链接源路径发起同盘 Move：文件先被移走，随后元数据收集不得依赖 canonicalize()
        let opts = ImportPlanOptions {
            mode: ImportMode::Move,
            destination: dest.clone(),
            subdir_rule: SubdirRule::PreserveSource,
            pair_raw_and_xmp: false,
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let plan = plan_import(&link_root, &[link_photo], &opts, &cancel).unwrap();
        let report = execute_import_plan(&plan, &cancel, |_| {}).unwrap();
        assert_eq!(report.copied, 1);
        assert_eq!(report.written_metadata, 1);
        assert!(!real_photo.exists());

        let dst_db = FolderDb::open_readonly_in_dir(&dest)
            .unwrap()
            .expect("目标库应存在");
        let dst_photo = dest.join("DCIM/a.jpg");
        let xmp = dst_db.get_xmp(&dst_photo).unwrap().expect("XMP 必须保留");
        assert_eq!(xmp.rating, 5, "内层目录元数据必须优先于外层目录");
        assert_eq!(xmp.color_label, "Green");
        assert_eq!(
            dst_db.get_adjustments("DCIM/a.jpg").unwrap().unwrap().exposure,
            1.5
        );
        // 内层无关键词时自动由外层补位
        assert_eq!(
            dst_db.all_keywords().unwrap().get("DCIM/a.jpg"),
            Some(&vec!["外层词".to_string()])
        );

        // 相对路径源目录同盘 Move（源库以绝对/相对键存储）亦须完整保留元数据
        let rel_dir_base = tempfile::Builder::new()
            .prefix(".pt-rel-move-test-")
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap();
        let rel_root = PathBuf::from(rel_dir_base.path().file_name().unwrap()).join("card");
        let rel_dest = PathBuf::from(rel_dir_base.path().file_name().unwrap()).join("out");
        std::fs::create_dir_all(&rel_root).unwrap();
        let rel_photo = rel_root.join("p.jpg");
        std::fs::write(&rel_photo, b"rel-photo").unwrap();
        {
            let db = FolderDb::open_in_dir(&rel_root).unwrap();
            db.put_xmp(
                &rel_photo,
                &XmpMetadata {
                    rating: 4,
                    color_label: "Purple".into(),
                    flag: "Pick".into(),
                },
            )
            .unwrap();
        }
        let rel_opts = ImportPlanOptions {
            mode: ImportMode::Move,
            destination: rel_dest.clone(),
            subdir_rule: SubdirRule::Flat,
            pair_raw_and_xmp: false,
            ..Default::default()
        };
        let rel_plan = plan_import(&rel_root, &[rel_photo.clone()], &rel_opts, &cancel).unwrap();
        let rel_rep = execute_import_plan(&rel_plan, &cancel, |_| {}).unwrap();
        assert_eq!(rel_rep.copied, 1);
        assert_eq!(rel_rep.written_metadata, 1);
        assert!(!rel_photo.exists());
        let rel_dst_db = FolderDb::open_readonly_in_dir(&rel_dest).unwrap().unwrap();
        let expected_dst = lexical_normalize_path(&rel_dest).unwrap().join("p.jpg");
        assert_eq!(rel_dst_db.get_xmp(&expected_dst).unwrap().unwrap().rating, 4);
    }

    #[test]
    fn test_ledger_l2_dedup_across_directories_and_templates() {
        let temp = tempfile::tempdir().unwrap();
        let card1 = temp.path().join("card1");
        let card2 = temp.path().join("card2");
        let dest1 = temp.path().join("dest1");
        let dest2 = temp.path().join("dest2");
        let ledger_path = temp.path().join("import_ledger.db");
        std::fs::create_dir_all(&card1).unwrap();
        std::fs::create_dir_all(&card2).unwrap();

        let payload = vec![0x5Au8; 256 * 1024];
        let src1 = card1.join("IMG_001.JPG");
        let src2 = card2.join("RENAMED_COPY.JPG");
        std::fs::write(&src1, &payload).unwrap();
        std::fs::write(&src2, &payload).unwrap();

        let cancel = AtomicBool::new(false);
        let opts1 = ImportPlanOptions {
            mode: ImportMode::Copy,
            destination: dest1,
            subdir_rule: SubdirRule::Flat,
            name_template: "{name}".into(),
            skip_duplicates: true,
            pair_raw_and_xmp: false,
            ledger_path: Some(ledger_path.clone()),
            ..Default::default()
        };
        let plan1 = plan_import(&card1, &[src1], &opts1, &cancel).unwrap();
        let rep1 = execute_import_plan(&plan1, &cancel, |_| {}).unwrap();
        assert_eq!(rep1.copied, 1);

        // 不同目录、不同文件名、不同目标目录、不同模板：应命中 L2 账本快速哈希去重！
        let opts2 = ImportPlanOptions {
            mode: ImportMode::Copy,
            destination: dest2,
            subdir_rule: SubdirRule::ByDateFlat,
            name_template: "trip_{seq:4}_{name}".into(),
            skip_duplicates: true,
            pair_raw_and_xmp: false,
            ledger_path: Some(ledger_path),
            ..Default::default()
        };
        let plan2 = plan_import(&card2, &[src2], &opts2, &cancel).unwrap();
        assert_eq!(plan2.to_transfer_count, 0);
        assert_eq!(plan2.duplicate_count, 1);
        assert!(matches!(
            plan2.items[0].action,
            PlanAction::SkipDuplicate {
                reason: DuplicateReason::LedgerL2Hash,
                ..
            }
        ));
    }

    #[test]
    fn test_cross_device_move_source_removal_failed_records_copy_undo() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("card");
        let dest = temp.path().join("dest");
        std::fs::create_dir_all(&root).unwrap();
        let src = root.join("bird.jpg");
        std::fs::write(&src, b"valuable-photo").unwrap();

        let opts = ImportPlanOptions {
            mode: ImportMode::Move,
            destination: dest.clone(),
            subdir_rule: SubdirRule::Flat,
            pair_raw_and_xmp: false,
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let plan = plan_import(&root, &[src.clone()], &opts, &cancel).unwrap();

        let report = execute_import_plan_with_hooks(
            &plan,
            &cancel,
            |_| {},
            |s, t, _mode, c, on_chunk| {
                let stamp = FileStamp::read(s).unwrap();
                let bytes = ops::copy_file_streaming(
                    s,
                    t,
                    StreamCopyOptions {
                        overwrite: false,
                        sync_file: true,
                        sync_parent_dir: false,
                        clear_readonly_on_dest: true,
                    },
                    c,
                    |n| on_chunk(n),
                )
                .unwrap();
                TransferStageResult::CrossDeviceStaged {
                    target: t.to_path_buf(),
                    bytes,
                    original_stamp: stamp,
                }
            },
            |s, t, _| {
                Err(OpError::SourceRemovalFailed {
                    from: s.to_path_buf(),
                    to: t.to_path_buf(),
                    error: std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "只读存储卡禁止删除",
                    ),
                })
            },
        )
        .unwrap();

        assert_eq!(report.copied, 0);
        assert_eq!(report.failed, 1);
        assert!(src.is_file(), "删源失败时源文件必须仍在");
        assert!(dest.join("bird.jpg").is_file(), "副本已安全落盘");
        assert_eq!(
            report.undo_ops,
            vec![UndoOp::Copy {
                from: src,
                to: dest.join("bird.jpg"),
            }],
            "跨盘 Move 副本落盘但删源失败必须记录 UndoOp::Copy"
        );
    }

    #[test]
    fn test_concurrent_execute_import_plan_preserves_deterministic_order() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("local_src");
        let dest = temp.path().join("local_dest");
        std::fs::create_dir_all(&root).unwrap();

        let mut sources = Vec::new();
        for i in 0..24 {
            let p = root.join(format!("img_{i:02}.jpg"));
            std::fs::write(&p, format!("payload-{i:02}").as_bytes()).unwrap();
            sources.push(p);
        }

        let opts = ImportPlanOptions {
            mode: ImportMode::Copy,
            destination: dest.clone(),
            subdir_rule: SubdirRule::Flat,
            name_template: "batch_{seq:3}_{name}".into(),
            pair_raw_and_xmp: false,
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let plan = plan_import(&root, &sources, &opts, &cancel).unwrap();
        let report = execute_import_plan(&plan, &cancel, |_| {}).unwrap();
        assert_eq!(report.copied, 24);
        assert_eq!(report.failed, 0);
        assert_eq!(report.results.len(), 24);
        // 并发写入下，results 顺序必须严格与规划输入一致
        for (i, (src, outcome)) in report.results.iter().enumerate() {
            assert_eq!(src, &sources[i]);
            let expected_target = dest.join(format!("batch_{:03}_img_{i:02}.jpg", i + 1));
            assert_eq!(outcome, &ImportFileOutcome::Transferred(expected_target));
        }
    }

    #[test]
    fn test_group_prefers_jpeg_exif_over_non_tiff_raw_mtime() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("card");
        let dest = temp.path().join("out");
        std::fs::create_dir_all(&root).unwrap();

        // 非 TIFF CR3 排在前面（无纯 Rust TIFF EXIF，会回退今天 mtime）
        let cr3 = root.join("IMG_1000.CR3");
        std::fs::write(&cr3, b"ftypcrx-placeholder").unwrap();

        // 同组 JPG 含 2023:02:14 09:00:00 真 EXIF
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&0x002Au16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x8769u16.to_le_bytes());
        tiff.extend_from_slice(&4u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&26u32.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
        let dt = b"2023:02:14 09:00:00\0";
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x9003u16.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&(dt.len() as u32).to_le_bytes());
        tiff.extend_from_slice(&44u32.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
        tiff.extend_from_slice(dt);
        let mut jpg_bytes = vec![0xFF, 0xD8, 0xFF, 0xE1];
        let seg_len = (2 + 6 + tiff.len()) as u16;
        jpg_bytes.extend_from_slice(&seg_len.to_be_bytes());
        jpg_bytes.extend_from_slice(b"Exif\0\0");
        jpg_bytes.extend_from_slice(&tiff);
        jpg_bytes.extend_from_slice(&[0xFF, 0xD9]);
        let jpg = root.join("IMG_1000.JPG");
        std::fs::write(&jpg, &jpg_bytes).unwrap();

        let opts = ImportPlanOptions {
            mode: ImportMode::Copy,
            destination: dest.clone(),
            subdir_rule: SubdirRule::ByDateY_Ymd,
            pair_raw_and_xmp: true,
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let plan = plan_import(&root, &[cr3, jpg], &opts, &cancel).unwrap();
        assert_eq!(
            plan.sample_destination,
            Some(dest.join("2023/2023-02-14/IMG_1000.CR3"))
        );
    }
}
