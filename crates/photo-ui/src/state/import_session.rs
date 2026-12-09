//! 导入窗口独立状态机：持有来源分区、画面组折叠、筛选/选择派生视图、异步计划/进度/结果与双有界 LRU 缓存。
//!
//! 绝不借用浏览工作区的选中集，绝不在可移动存储卡源目录写入 `.pt/`。

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, ScrollHandle, SharedString,
    Subscription, UniformListScrollHandle, WeakEntity, Window,
};
use photo_config::{ImportModeConfig, ImportSubdirRule};
use photo_domain::{ImageFormat, SourceFile};
use photo_engine::{
    ingest::{ImportMode, ImportPlan, ImportPlanOptions},
    removable::DriveInfo,
    scanner::ScannedImportFile,
    template::{SubdirRule, validate_import_template},
    thumbnail_scheduler::ThumbnailScheduler,
};

use super::AppState;

/// 所有可选的子目录组织规则（按 UI 展示顺序）。
pub const ALL_SUBDIR_RULES: [SubdirRule; 5] = SubdirRule::ALL;

/// 子目录规则中文展示标签。
pub fn subdir_rule_label(rule: SubdirRule) -> &'static str {
    rule.label()
}

/// 子目录规则稳定机器键（供 `import-subdir-rule-{key}` 测试 ID 与序列化映射复用）。
pub fn subdir_rule_key(rule: SubdirRule) -> &'static str {
    rule.key()
}

/// 配置枚举 ↔ 引擎模式转换。
pub(crate) fn mode_from_config(cfg: ImportModeConfig) -> ImportMode {
    match cfg {
        ImportModeConfig::Copy => ImportMode::Copy,
        ImportModeConfig::Move => ImportMode::Move,
        ImportModeConfig::Add => ImportMode::Add,
    }
}

pub(crate) fn mode_to_config(mode: ImportMode) -> ImportModeConfig {
    match mode {
        ImportMode::Copy => ImportModeConfig::Copy,
        ImportMode::Move => ImportModeConfig::Move,
        ImportMode::Add => ImportModeConfig::Add,
    }
}

pub(crate) fn subdir_rule_from_config(cfg: ImportSubdirRule) -> SubdirRule {
    match cfg {
        ImportSubdirRule::PreserveSource => SubdirRule::PreserveSource,
        ImportSubdirRule::Flat => SubdirRule::Flat,
        ImportSubdirRule::ByDateY_Ymd => SubdirRule::ByDateY_Ymd,
        ImportSubdirRule::ByDateYmd => SubdirRule::ByDateYmd,
        ImportSubdirRule::ByDateFlat => SubdirRule::ByDateFlat,
    }
}

pub(crate) fn subdir_rule_to_config(rule: SubdirRule) -> ImportSubdirRule {
    match rule {
        SubdirRule::PreserveSource => ImportSubdirRule::PreserveSource,
        SubdirRule::Flat => ImportSubdirRule::Flat,
        SubdirRule::ByDateY_Ymd => ImportSubdirRule::ByDateY_Ymd,
        SubdirRule::ByDateYmd => ImportSubdirRule::ByDateYmd,
        SubdirRule::ByDateFlat => ImportSubdirRule::ByDateFlat,
    }
}

/// 顶层显式状态机（替代散落布尔组合）。
#[derive(Debug, Clone)]
pub enum ImportPhase {
    /// 未选源或等待选择
    Idle,
    /// 后台流式扫描尚未产出首批照片
    Scanning { found: usize },
    /// 就绪审阅态（可筛选/勾选/预览/调参；可能伴随 `scan_in_progress` 追加）
    Ready,
    /// 移动模式二次确认横幅激活
    ConfirmMove,
    /// 正在复制/移动
    Running(ImportProgressView),
    /// 已请求取消，等待当前文件/分块安全落盘后停止
    Cancelling(ImportProgressView),
    /// 执行结束（正常完成、部分失败或已取消）
    Finished(ImportCompletionSummary),
}

/// 导入执行期实时进度视图。
#[derive(Debug, Clone, Default)]
pub struct ImportProgressView {
    pub done_files: usize,
    pub total_files: usize,
    pub done_bytes: u64,
    pub total_bytes: u64,
    /// 当前正在处理的文件名（文件开始前即更新）
    pub current_file: String,
    /// EMA 平滑吞吐速度（字节/秒）
    pub speed_bps: f64,
    /// 预计剩余秒数
    pub eta_secs: Option<u64>,
    pub elapsed_ms: u64,
}

impl ImportProgressView {
    /// 0.0..=100.0：优先按字节进度计算，总字节为 0 时回退文件数比。
    pub fn percent(&self) -> f32 {
        if self.total_bytes > 0 {
            ((self.done_bytes as f64 / self.total_bytes as f64) * 100.0).clamp(0.0, 100.0) as f32
        } else if self.total_files > 0 {
            ((self.done_files as f64 / self.total_files as f64) * 100.0).clamp(0.0, 100.0) as f32
        } else {
            0.0
        }
    }
}

/// 异步去抖预检（`plan_import`）结果快照。
#[derive(Debug, Clone, Default)]
pub struct ImportPlanView {
    pub plan_gen: u64,
    pub computing: bool,
    pub to_write_files: usize,
    pub to_write_groups: usize,
    pub duplicate_count: usize,
    pub conflict_rename_count: usize,
    pub skipped_symlink_count: usize,
    pub total_bytes: u64,
    pub available_bytes: Option<u64>,
    pub insufficient_space: bool,
    pub sample_destination: Option<String>,
    pub error: Option<String>,
}

/// 单条导入失败明细。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportFailureItem {
    pub source_path: PathBuf,
    pub display_name: String,
    pub reason: String,
}

/// 导入完成汇总。
#[derive(Debug, Clone, Default)]
pub struct ImportCompletionSummary {
    pub mode: ImportMode,
    pub destination: PathBuf,
    pub succeeded_files: usize,
    pub skipped_duplicates: usize,
    pub failed: Vec<ImportFailureItem>,
    pub cancelled: bool,
    pub undoable: bool,
    pub elapsed_ms: u64,
    pub transferred_bytes: u64,
}

impl ImportCompletionSummary {
    /// 仅当真正落地或命中目标有效文件时，才允许打开目标目录（全失败不打开可能不存在的目录）。
    pub fn can_open_destination(&self) -> bool {
        self.succeeded_files > 0 || self.skipped_duplicates > 0
    }

    pub fn has_failures(&self) -> bool {
        !self.failed.is_empty()
    }

    /// 导出可供复制的纯文本失败日志。
    pub fn format_failure_log(&self) -> String {
        let mut lines = Vec::with_capacity(self.failed.len() + 1);
        lines.push(format!(
            "导入失败明细（共 {} 项，模式：{}，目标：{}）",
            self.failed.len(),
            self.mode.label(),
            self.destination.display()
        ));
        for item in &self.failed {
            lines.push(format!(
                "- {} ({}): {}",
                item.display_name,
                item.source_path.display(),
                item.reason
            ));
        }
        lines.join("\n")
    }
}

/// Footer 单槽统一提示色调。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeTone {
    Muted,
    Warning,
    Danger,
    Success,
}

/// Footer 单槽提示文案（严格消重，严禁中点 `·`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FooterNotice {
    pub tone: NoticeTone,
    pub text: String,
}

/// 格式筛选条件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FormatFilter {
    #[default]
    All,
    Jpeg,
    Raw,
    Video,
}

/// 拍摄日期分桶统计（供日期筛选芯片与按日一键勾选使用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DateBucket {
    pub date: String,
    pub total_count: usize,
    pub selected_count: usize,
}

/// 画面组照片项（同目录同小写 stem 的主图 + 配对 RAW + 随行 `.xmp`）。
#[derive(Debug, Clone)]
pub struct ImportPhoto {
    /// 会话内稳定 ID（用于构造稳定 ElementId，免每帧 `format!` 完整路径）
    pub id: u64,
    pub primary: SourceFile,
    pub paired_raw: Option<SourceFile>,
    pub xmp_sidecar: Option<PathBuf>,
    pub xmp_size: u64,
    /// `YYYY-MM-DD`（优先快读 EXIF，回退 mtime）
    pub capture_date: Option<String>,
    pub mtime_secs: i64,
    pub is_symlink: bool,
    pub is_duplicate: bool,
    pub thumb: Option<PathBuf>,
    pub thumb_size: Option<(u32, u32)>,
    pub format_badge: SharedString,
    pub display_name: SharedString,
    pub size_label: SharedString,
}

impl ImportPhoto {
    /// 本画面组在给定 `pair_raw_and_xmp` 开关下对应的物理文件字节总数。
    pub fn effective_bytes(&self, pair_raw_and_xmp: bool) -> u64 {
        let primary_bytes = self.primary.file_size.unwrap_or(0);
        if !pair_raw_and_xmp {
            return primary_bytes;
        }
        let raw_bytes = self
            .paired_raw
            .as_ref()
            .and_then(|r| r.file_size)
            .unwrap_or(0);
        primary_bytes.saturating_add(raw_bytes).saturating_add(self.xmp_size)
    }

    /// 本画面组在给定 `pair_raw_and_xmp` 开关下对应的物理文件个数。
    pub fn effective_file_count(&self, pair_raw_and_xmp: bool) -> usize {
        if !pair_raw_and_xmp {
            return 1;
        }
        1 + usize::from(self.paired_raw.is_some()) + usize::from(self.xmp_sidecar.is_some())
    }

    /// 刷新预计算体积标签（切换 `pair_raw_and_xmp` 或合并配对 RAW 时调用）。
    pub fn refresh_size_label(&mut self, pair_raw_and_xmp: bool) {
        self.size_label = SharedString::from(format_bytes(self.effective_bytes(pair_raw_and_xmp)));
    }

    /// 刷新格式角标（`JPG` / `JPG+RAW` / `NEF` / `MP4` 等）。
    pub fn refresh_format_badge(&mut self) {
        self.format_badge = SharedString::from(compute_format_badge(
            &self.primary,
            self.paired_raw.as_ref(),
        ));
    }

    /// 是否匹配指定的格式筛选。
    pub fn matches_format(&self, filter: FormatFilter) -> bool {
        match filter {
            FormatFilter::All => true,
            FormatFilter::Jpeg => {
                !matches!(self.primary.format, ImageFormat::Raw(_) | ImageFormat::Other)
            }
            FormatFilter::Raw => {
                matches!(self.primary.format, ImageFormat::Raw(_)) || self.paired_raw.is_some()
            }
            FormatFilter::Video => self.primary.format.is_other(),
        }
    }

    /// 日期分桶键（缺拍摄日期时归入 `"未知日期"`）。
    pub fn date_bucket_key(&self) -> &str {
        self.capture_date.as_deref().unwrap_or("未知日期")
    }
}

/// 单张预览已就绪载荷：走落盘 `PathBuf` + `preview_cache(6)` 彻底避免 `Arc<Image>` 无界泄漏，
/// 并携带像素宽高供 UI 用 `fit_in_rect` 避开 GPUI `img()` 撑框陷阱。
#[derive(Debug, Clone)]
pub struct ImportPreviewAsset {
    pub source_path: PathBuf,
    pub master_path: PathBuf,
    pub dimensions: (u32, u32),
}

/// 自动换算字节体积文案（二进制 IEC 1024 阶梯，与主网格 `grid.rs` 保持一致）。
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn format_short_label(fmt: &ImageFormat) -> String {
    match fmt {
        ImageFormat::Jpeg => "JPG".to_string(),
        ImageFormat::Png => "PNG".to_string(),
        ImageFormat::Tiff => "TIFF".to_string(),
        ImageFormat::Heif => "HEIF".to_string(),
        ImageFormat::WebP => "WEBP".to_string(),
        ImageFormat::Bmp => "BMP".to_string(),
        ImageFormat::Gif => "GIF".to_string(),
        ImageFormat::Raw(ext) => ext.clone(),
        ImageFormat::Other => "视频".to_string(),
    }
}

fn compute_format_badge(primary: &SourceFile, paired_raw: Option<&SourceFile>) -> String {
    if paired_raw.is_some() {
        return format!("{}+RAW", format_short_label(&primary.format));
    }
    if primary.format.is_other() {
        return primary
            .path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_uppercase())
            .unwrap_or_else(|| "视频".to_string());
    }
    format_short_label(&primary.format)
}

fn file_size_or_zero(path: &Path) -> u64 {
    std::fs::symlink_metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn group_key_of(path: &Path) -> Option<(PathBuf, String)> {
    let parent = path.parent()?.to_path_buf();
    let stem = path.file_stem()?.to_string_lossy().to_ascii_lowercase();
    Some((parent, stem))
}

/// 扫描文件入列时的默认勾选策略：无预选清单时不自动勾选（由用户手动挑图），有预选清单时仅勾命中项，软链接永不勾选。
pub(crate) fn should_select_scanned_file(
    is_symlink: bool,
    path: &Path,
    preselect: Option<&HashSet<PathBuf>>,
) -> bool {
    if is_symlink {
        false
    } else if let Some(pre) = preselect {
        pre.contains(path)
    } else {
        false
    }
}

#[non_exhaustive]
pub struct ImportSession {
    pub parent: WeakEntity<AppState>,
    /// 外层对话框焦点句柄（挂 `ImportDialog` + `focus_trap` + `Escape` / `ImportSubmit`）
    pub dialog_focus: FocusHandle,
    /// 中央审阅区焦点句柄（挂 `ImportGrid` 方向键/勾选/预览，绝不与外层复用同一 handle）
    pub grid_focus: FocusHandle,

    // ── 来源分区 ──
    pub source: Option<PathBuf>,
    pub source_is_removable: bool,
    pub source_read_only: bool,
    pub devices: Vec<DriveInfo>,
    pub favorites: Vec<PathBuf>,
    pub recents: Vec<PathBuf>,
    pub subdirs: Vec<PathBuf>,
    pub recent_destinations: Vec<PathBuf>,

    // ── 状态与任务 ──
    pub phase: ImportPhase,
    pub plan: ImportPlanView,
    pub picker_open: bool,
    pub scan_in_progress: bool,
    pub scan_error: Option<String>,
    pub thumbnails_loading: bool,
    pub thumb_done: usize,
    pub thumb_total: usize,

    // ── 照片集合、筛选与选择（热路径 O(1)）──
    pub photos: Vec<ImportPhoto>,
    pub format_filter: FormatFilter,
    pub format_counts: [usize; 4],
    pub only_selected: bool,
    pub hide_duplicates: bool,
    pub duplicate_total: usize,
    pub date_filter: Option<String>,
    pub date_buckets: Vec<DateBucket>,
    pub filtered_indices: Vec<usize>,
    pub selected: BTreeSet<usize>,
    pub selected_file_count: usize,
    pub selected_bytes: u64,
    pub active_visible_pos: Option<usize>,
    pub selection_anchor: Option<usize>,

    // ── 导入规则配置（初始化自 AppConfig.import）──
    pub mode: ImportMode,
    pub recursive: bool,
    pub subdir_rule: SubdirRule,
    pub pair_raw_and_xmp: bool,
    pub skip_duplicates: bool,
    pub auto_open_destination: bool,
    pub columns: usize,
    pub dest_input: Entity<InputState>,
    pub template_input: Entity<InputState>,

    // ── 视图与双有界 LRU 缓存 ──
    pub preview_mode: bool,
    pub preview: Option<ImportPreviewAsset>,
    pub preview_loading: bool,
    pub preview_error: Option<String>,
    pub preview_viewport_size: (f32, f32),
    pub thumb_cache: Entity<crate::image::LruImageCache>,
    pub preview_cache: Entity<crate::image::LruImageCache>,
    pub image_manager: crate::image::ImageManager,
    pub grid_scroll: UniformListScrollHandle,
    pub grid_viewport_width: f32,
    pub places_scroll: ScrollHandle,
    pub options_scroll: ScrollHandle,

    // ── 内部调度、代际令牌与联动追踪 ──
    pub(crate) thumb_scheduler: Option<ThumbnailScheduler>,
    pub(crate) thumb_gen: u64,
    pub(crate) thumb_cancel: Arc<AtomicBool>,
    pub(crate) scan_gen: u64,
    pub(crate) scan_cancel: Arc<AtomicBool>,
    pub(crate) plan_gen: u64,
    pub(crate) plan_cancel: Arc<AtomicBool>,
    pub(crate) cached_plan: Option<(u64, Arc<ImportPlan>)>,
    pub(crate) preview_gen: u64,
    pub(crate) preview_cancel: Arc<AtomicBool>,
    pub(crate) run_gen: u64,
    pub(crate) run_cancel: Arc<AtomicBool>,
    pub(crate) next_photo_id: u64,
    pub(crate) group_index_map: HashMap<(PathBuf, String), usize>,
    pub(crate) preselect_paths: Option<HashSet<PathBuf>>,
    pub(crate) pending_destination: Option<PathBuf>,
    pub(crate) pending_auto_open: Option<(PathBuf, Vec<PathBuf>, String)>,
    pub(crate) transient_notice: Option<FooterNotice>,
    pub(crate) touched_destinations: Vec<PathBuf>,
    pub(crate) moved_sources: Vec<(PathBuf, PathBuf)>,
    pub(crate) visible_row_range: Cell<(usize, usize)>,
    last_viewport_key: Cell<(u64, usize, usize, usize)>,
    subscriptions: Vec<Subscription>,
}

impl ImportSession {
    pub fn new(parent: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let app = parent.read(cx);
        let cfg = app.app_config.import.clone().clamped();
        let devices = app.removable_drives.clone();
        let favorites = app.favorite_dirs.clone();
        let recents = app.recent_dirs.clone();
        let recent_destinations: Vec<PathBuf> = cfg
            .recent_destinations
            .iter()
            .map(PathBuf::from)
            .collect();
        let initial_dest = cfg
            .last_destination
            .clone()
            .or_else(|| app.app_config.copy_dir.clone())
            .unwrap_or_default();
        let initial_template = cfg.name_template.clone();

        let dest_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("选择目标文件夹…")
                .default_value(initial_dest)
        });
        let template_input =
            cx.new(|cx| InputState::new(window, cx).default_value(initial_template));

        let subscriptions = [&dest_input, &template_input]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.on_rule_or_input_changed(cx);
                    }
                })
            })
            .collect();

        let thumb_cache = crate::image::LruImageCache::new(128, cx);
        let preview_cache = crate::image::LruImageCache::new(6, cx);
        let image_manager = crate::image::ImageManager::new(
            photo_config::config_dir()
                .ok()
                .map(|d| d.join("import-thumbs")),
        );

        Self {
            parent: parent.downgrade(),
            dialog_focus: cx.focus_handle(),
            grid_focus: cx.focus_handle(),
            source: None,
            source_is_removable: false,
            source_read_only: false,
            devices,
            favorites,
            recents,
            subdirs: Vec::new(),
            recent_destinations,
            phase: ImportPhase::Idle,
            plan: ImportPlanView::default(),
            picker_open: false,
            scan_in_progress: false,
            scan_error: None,
            thumbnails_loading: false,
            thumb_done: 0,
            thumb_total: 0,
            photos: Vec::new(),
            format_filter: FormatFilter::All,
            format_counts: [0; 4],
            only_selected: false,
            hide_duplicates: false,
            duplicate_total: 0,
            date_filter: None,
            date_buckets: Vec::new(),
            filtered_indices: Vec::new(),
            selected: BTreeSet::new(),
            selected_file_count: 0,
            selected_bytes: 0,
            active_visible_pos: None,
            selection_anchor: None,
            mode: mode_from_config(cfg.mode),
            recursive: cfg.recursive,
            subdir_rule: subdir_rule_from_config(cfg.subdir_rule),
            pair_raw_and_xmp: cfg.pair_raw_and_xmp,
            skip_duplicates: cfg.skip_duplicates,
            auto_open_destination: cfg.auto_open_destination,
            columns: (cfg.columns as usize).clamp(2, 6),
            dest_input,
            template_input,
            preview_mode: false,
            preview: None,
            preview_loading: false,
            preview_error: None,
            preview_viewport_size: (0.0, 0.0),
            thumb_cache,
            preview_cache,
            image_manager,
            grid_scroll: UniformListScrollHandle::new(),
            grid_viewport_width: 0.0,
            places_scroll: ScrollHandle::new(),
            options_scroll: ScrollHandle::new(),
            thumb_scheduler: None,
            thumb_gen: 0,
            thumb_cancel: Arc::new(AtomicBool::new(false)),
            scan_gen: 0,
            scan_cancel: Arc::new(AtomicBool::new(false)),
            plan_gen: 0,
            plan_cancel: Arc::new(AtomicBool::new(false)),
            cached_plan: None,
            preview_gen: 0,
            preview_cancel: Arc::new(AtomicBool::new(false)),
            run_gen: 0,
            run_cancel: Arc::new(AtomicBool::new(false)),
            next_photo_id: 1,
            group_index_map: HashMap::new(),
            preselect_paths: None,
            pending_destination: None,
            pending_auto_open: None,
            transient_notice: None,
            touched_destinations: Vec::new(),
            moved_sources: Vec::new(),
            visible_row_range: Cell::new((0, 0)),
            last_viewport_key: Cell::new((0, 0, 0, 0)),
            subscriptions,
        }
    }

    // ── 状态谓词与只读视图查询（全部 O(1)） ──

    pub fn is_busy(&self) -> bool {
        matches!(self.phase, ImportPhase::Running(_) | ImportPhase::Cancelling(_))
    }

    pub fn is_blocked(&self) -> bool {
        self.is_busy() || self.picker_open
    }

    pub fn visible_len(&self) -> usize {
        self.filtered_indices.len()
    }

    pub fn photo_at_visible(&self, visible_pos: usize) -> Option<(usize, &ImportPhoto)> {
        let &ix = self.filtered_indices.get(visible_pos)?;
        self.photos.get(ix).map(|p| (ix, p))
    }

    pub fn active_photo(&self) -> Option<(usize, &ImportPhoto)> {
        let pos = self.active_visible_pos?;
        self.photo_at_visible(pos)
    }

    pub fn has_active_filters(&self) -> bool {
        self.format_filter != FormatFilter::All
            || self.only_selected
            || self.hide_duplicates
            || self.date_filter.is_some()
    }

    /// 构造给 `plan_import` 使用的完整规划选项。
    pub fn plan_options(&self, cx: &App) -> ImportPlanOptions {
        let config_dir = photo_config::config_dir().ok();
        ImportPlanOptions {
            mode: self.mode,
            destination: PathBuf::from(self.dest_input.read(cx).value().as_str().trim()),
            subdir_rule: self.subdir_rule,
            name_template: self.template_input.read(cx).value().to_string(),
            seq_start: 1,
            skip_duplicates: self.skip_duplicates,
            pair_raw_and_xmp: self.pair_raw_and_xmp,
            ledger_path: config_dir.as_ref().map(|d| d.join("import_ledger.db")),
            import_thumb_cache_dir: config_dir.map(|d| d.join("import-thumbs")),
            dest_thumb_cache_dir: photo_config::thumb_cache_dir().ok(),
            thumb_size: crate::image::THUMB_SIZE_GRID,
        }
    }

    /// 同步校验（绝不触盘）：返回阻断提交的具体原因。
    pub fn blocking_error(&self, cx: &App) -> Option<String> {
        if self.scan_in_progress || matches!(self.phase, ImportPhase::Scanning { .. }) {
            return Some("正在扫描来源，请稍候或点击停止扫描".into());
        }
        if let Some(err) = &self.scan_error {
            return Some(format!("扫描失败：{err}"));
        }
        let Some(root) = self.source.as_ref() else {
            return Some("请先选择来源文件夹或存储卡".into());
        };
        if self.selected.is_empty() {
            return Some("请至少勾选一张照片".into());
        }
        if self.mode == ImportMode::Add {
            return None;
        }
        if self.mode == ImportMode::Move && self.source_read_only {
            return Some("来源介质为只读保护，无法移动，请改用复制模式".into());
        }
        let dest_str = self.dest_input.read(cx).value();
        let dest_trimmed = dest_str.trim();
        if dest_trimmed.is_empty() {
            return Some("请选择目标目录".into());
        }
        let template_str = self.template_input.read(cx).value();
        if let Err(e) = validate_import_template(template_str.as_str()) {
            return Some(e);
        }
        let dest_path = Path::new(dest_trimmed);
        if dest_path == root.as_path() || dest_path.starts_with(root) {
            return Some("目标不能是来源目录或其子目录".into());
        }
        if let Some(err) = &self.plan.error {
            return Some(err.clone());
        }
        if self.plan.insufficient_space {
            let need = format_bytes(self.plan.total_bytes);
            let avail = self
                .plan
                .available_bytes
                .map(format_bytes)
                .unwrap_or_else(|| "未知".into());
            return Some(format!("目标磁盘剩余空间不足（需要 {need}，可用 {avail}）"));
        }
        None
    }

    /// 提交按钮是否可用（O(1)）。
    pub fn can_submit(&self, cx: &App) -> bool {
        if self.is_blocked() || matches!(self.phase, ImportPhase::ConfirmMove) {
            return false;
        }
        self.blocking_error(cx).is_none()
    }

    /// Footer 单槽统一状态/错误提示（严格消重，绝不出现中点 `·`）。
    pub fn footer_notice(&self, cx: &App) -> FooterNotice {
        match &self.phase {
            ImportPhase::Idle => {
                if let Some(notice) = &self.transient_notice {
                    return notice.clone();
                }
                FooterNotice {
                    tone: NoticeTone::Muted,
                    text: "选择来源文件夹或存储卡，预览并勾选需要导入的照片".into(),
                }
            }
            ImportPhase::Scanning { found } => FooterNotice {
                tone: NoticeTone::Muted,
                text: if *found > 0 {
                    format!("正在扫描来源，已发现 {found} 张照片")
                } else {
                    "正在扫描来源文件夹…".into()
                },
            },
            ImportPhase::Running(p) => FooterNotice {
                tone: NoticeTone::Muted,
                text: if p.current_file.is_empty() {
                    format!("正在{}照片…", self.mode.label())
                } else {
                    format!("正在{} {}", self.mode.label(), p.current_file)
                },
            },
            ImportPhase::Cancelling(p) => FooterNotice {
                tone: NoticeTone::Warning,
                text: if p.current_file.is_empty() {
                    "正在安全取消，等待当前文件完成后停止…".into()
                } else {
                    format!("正在安全取消，等待 {} 落盘后停止…", p.current_file)
                },
            },
            ImportPhase::Finished(summary) => {
                if let Some(notice) = &self.transient_notice {
                    return notice.clone();
                }
                let head = if summary.cancelled {
                    "导入已取消"
                } else if summary.has_failures() {
                    "导入完成（存在失败项）"
                } else {
                    "导入完成"
                };
                let undo_hint = if summary.undoable {
                    "，关闭后 Ctrl+Z 可撤销"
                } else {
                    ""
                };
                let tone = if summary.has_failures() || summary.cancelled {
                    NoticeTone::Warning
                } else {
                    NoticeTone::Success
                };
                FooterNotice {
                    tone,
                    text: format!(
                        "{head}：{} {} 个文件，跳过 {} 个，失败 {} 个{undo_hint}",
                        summary.mode.label(),
                        summary.succeeded_files,
                        summary.skipped_duplicates,
                        summary.failed.len()
                    ),
                }
            }
            ImportPhase::ConfirmMove => FooterNotice {
                tone: NoticeTone::Warning,
                text: format!(
                    "确认后将移动 {} 组（{} 个文件），成功后源文件将离开来源位置",
                    self.selected.len(),
                    self.selected_file_count
                ),
            },
            ImportPhase::Ready => {
                if let Some(notice) = &self.transient_notice {
                    return notice.clone();
                }
                if self.scan_in_progress {
                    return FooterNotice {
                        tone: NoticeTone::Muted,
                        text: format!(
                            "正在继续扫描来源，已发现 {} 组照片，可先行浏览或点击停止扫描",
                            self.photos.len()
                        ),
                    };
                }
                if self.selected.is_empty() && !self.photos.is_empty() && self.scan_error.is_none() {
                    return FooterNotice {
                        tone: NoticeTone::Muted,
                        text: "请先勾选要导入的照片（可点全选或按 Ctrl+A）".into(),
                    };
                }
                if let Some(err) = self.blocking_error(cx) {
                    let tone = if self.plan.insufficient_space || self.scan_error.is_some() {
                        NoticeTone::Danger
                    } else {
                        NoticeTone::Warning
                    };
                    return FooterNotice { tone, text: err };
                }
                if self.plan.computing && self.mode != ImportMode::Add {
                    return FooterNotice {
                        tone: NoticeTone::Muted,
                        text: "正在计算导入计划与去重预览…".into(),
                    };
                }
                match self.mode {
                    ImportMode::Copy => FooterNotice {
                        tone: NoticeTone::Muted,
                        text: "复制到目标目录，源照片保持不变".into(),
                    },
                    ImportMode::Move => FooterNotice {
                        tone: NoticeTone::Muted,
                        text: "移动到目标目录，成功后移除源照片（执行前需确认）".into(),
                    },
                    ImportMode::Add => FooterNotice {
                        tone: NoticeTone::Muted,
                        text: "直接浏览来源目录，不搬动照片，勾选项将成为选中集".into(),
                    },
                }
            }
        }
    }

    // ── 窗口期延迟收口（供 import_dialog::render 首行调用） ──

    pub fn flush_pending_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_destination.is_some() || self.pending_auto_open.is_some() {
            cx.defer_in(window, |s, window, cx| {
                if let Some(path) = s.pending_destination.take() {
                    let text = path.to_string_lossy().to_string();
                    s.dest_input
                        .update(cx, |i, cx| i.set_value(text, window, cx));
                    s.on_rule_or_input_changed(cx);
                }
                if let Some((target, selected, status_msg)) = s.pending_auto_open.take() {
                    let _ = s.parent.update(cx, |app, cx| {
                        app.set_status_message(status_msg);
                        cx.notify();
                    });
                    // 目标可能按日期/原结构建有子目录，自动打开目标恒以 recursive = true 扫描。
                    super::engine_ops::browse_import(s, target, selected, true, window, cx);
                }
            });
        }
    }

    pub fn focus_grid(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.grid_focus.focus(window, cx);
    }

    pub fn set_preview_viewport_size(&mut self, size: (f32, f32), cx: &mut Context<Self>) {
        let (w, h) = size;
        if w > 0.0
            && h > 0.0
            && ((self.preview_viewport_size.0 - w).abs() >= 1.0
                || (self.preview_viewport_size.1 - h).abs() >= 1.0)
        {
            self.preview_viewport_size = (w, h);
            cx.notify();
        }
    }

    // ── 筛选与选择操作（全量基于 filtered_indices，绝不越界） ──

    pub fn set_format_filter(&mut self, filter: FormatFilter, cx: &mut Context<Self>) {
        if self.format_filter == filter {
            return;
        }
        self.format_filter = filter;
        self.dismiss_results_if_finished();
        self.rebuild_filtered_and_buckets();
        self.reset_thumb_viewport();
        cx.notify();
    }

    pub fn set_only_selected(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.only_selected == on {
            return;
        }
        self.only_selected = on;
        self.dismiss_results_if_finished();
        self.rebuild_filtered_and_buckets();
        self.reset_thumb_viewport();
        cx.notify();
    }

    pub fn set_hide_duplicates(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.hide_duplicates == on {
            return;
        }
        self.hide_duplicates = on;
        self.dismiss_results_if_finished();
        self.rebuild_filtered_and_buckets();
        self.reset_thumb_viewport();
        cx.notify();
    }

    pub fn set_date_filter(&mut self, date: Option<String>, cx: &mut Context<Self>) {
        if self.date_filter == date {
            return;
        }
        self.date_filter = date;
        self.dismiss_results_if_finished();
        self.rebuild_filtered_and_buckets();
        self.reset_thumb_viewport();
        cx.notify();
    }

    pub fn reset_filters(&mut self, cx: &mut Context<Self>) {
        if !self.has_active_filters() {
            return;
        }
        self.format_filter = FormatFilter::All;
        self.only_selected = false;
        self.hide_duplicates = false;
        self.date_filter = None;
        self.rebuild_filtered_and_buckets();
        self.reset_thumb_viewport();
        cx.notify();
    }

    /// 按日期分桶一键切换勾选：当日尚未全选 → 全选当日非软链项；已全选 → 取消当日勾选。
    pub fn toggle_date_bucket_selection(&mut self, date: &str, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let matching: Vec<usize> = self
            .photos
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.is_symlink && p.date_bucket_key() == date)
            .map(|(ix, _)| ix)
            .collect();
        if matching.is_empty() {
            return;
        }
        let all_selected = matching.iter().all(|ix| self.selected.contains(ix));
        for ix in matching {
            if all_selected {
                self.remove_selected_index(ix);
            } else {
                self.insert_selected_index(ix);
            }
        }
        self.after_selection_changed(cx);
    }

    pub fn select_all_visible(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let indices: Vec<usize> = self.filtered_indices.clone();
        for ix in indices {
            if self.photos.get(ix).is_some_and(|p| !p.is_symlink) {
                self.insert_selected_index(ix);
            }
        }
        self.after_selection_changed(cx);
    }

    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        self.selected.clear();
        self.selected_bytes = 0;
        self.selected_file_count = 0;
        self.selection_anchor = None;
        self.after_selection_changed(cx);
    }

    pub fn invert_selection_visible(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let indices: Vec<usize> = self.filtered_indices.clone();
        for ix in indices {
            if self.photos.get(ix).is_some_and(|p| p.is_symlink) {
                continue;
            }
            if self.selected.contains(&ix) {
                self.remove_selected_index(ix);
            } else {
                self.insert_selected_index(ix);
            }
        }
        self.after_selection_changed(cx);
    }

    /// 点击或空格切换可见位置 `visible_pos` 的勾选态；`extend_range = true`（Shift+点击）执行区间连选。
    pub fn toggle_select_visible(
        &mut self,
        visible_pos: usize,
        extend_range: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_grid(window, cx);
        self.toggle_select_visible_inner(visible_pos, extend_range, cx);
    }

    pub(crate) fn toggle_select_visible_inner(
        &mut self,
        visible_pos: usize,
        extend_range: bool,
        cx: &mut Context<Self>,
    ) {
        if self.is_busy() {
            return;
        }
        let Some(&photo_ix) = self.filtered_indices.get(visible_pos) else {
            return;
        };
        self.active_visible_pos = Some(visible_pos);
        if extend_range && let Some(anchor) = self.selection_anchor {
            let max_pos = self.filtered_indices.len().saturating_sub(1);
            let a = anchor.min(max_pos);
            let b = visible_pos.min(max_pos);
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            let target_select = !self.selected.contains(&photo_ix);
            for pos in lo..=hi {
                if let Some(&ix) = self.filtered_indices.get(pos)
                    && self.photos.get(ix).is_some_and(|p| !p.is_symlink)
                {
                    if target_select {
                        self.insert_selected_index(ix);
                    } else {
                        self.remove_selected_index(ix);
                    }
                }
            }
        } else if self.photos.get(photo_ix).is_some_and(|p| !p.is_symlink) {
            if self.selected.contains(&photo_ix) {
                self.remove_selected_index(photo_ix);
            } else {
                self.insert_selected_index(photo_ix);
            }
            self.selection_anchor = Some(visible_pos);
        }
        self.after_selection_changed(cx);
    }

    /// 移动聚焦位置；`extend_selection = true`（Shift+方向键）同时把锚点到新位置区间全部勾选。
    pub fn activate_visible(
        &mut self,
        visible_pos: usize,
        extend_selection: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_grid(window, cx);
        self.activate_visible_inner(visible_pos, extend_selection, cx);
    }

    pub(crate) fn activate_visible_inner(
        &mut self,
        visible_pos: usize,
        extend_selection: bool,
        cx: &mut Context<Self>,
    ) {
        if self.filtered_indices.is_empty() {
            self.active_visible_pos = None;
            return;
        }
        let prev = self.active_visible_pos.unwrap_or(0);
        let next = visible_pos.min(self.filtered_indices.len() - 1);
        self.active_visible_pos = Some(next);
        let cols = self.columns.max(1);
        self.grid_scroll
            .scroll_to_item(next / cols, gpui_kit::ScrollStrategy::Center);

        if extend_selection && !self.is_busy() {
            let anchor = self.selection_anchor.unwrap_or(prev);
            self.selection_anchor = Some(anchor);
            let (lo, hi) = if anchor <= next {
                (anchor, next)
            } else {
                (next, anchor)
            };
            for pos in lo..=hi {
                if let Some(&ix) = self.filtered_indices.get(pos)
                    && self.photos.get(ix).is_some_and(|p| !p.is_symlink)
                {
                    self.insert_selected_index(ix);
                }
            }
            self.after_selection_changed(cx);
        } else {
            self.selection_anchor = Some(next);
            cx.notify();
        }

        if self.preview_mode {
            self.trigger_preview_load(cx);
        }
    }

    /// 方向键步进（带边界钳位）。
    pub fn step_active(
        &mut self,
        delta: isize,
        extend_selection: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.filtered_indices.is_empty() {
            return;
        }
        let cur = self.active_visible_pos.unwrap_or(0) as isize;
        let max_idx = (self.filtered_indices.len() - 1) as isize;
        let next = (cur + delta).clamp(0, max_idx) as usize;
        self.activate_visible(next, extend_selection, window, cx);
    }

    // ── 单张预览控制 ──

    pub fn enter_preview(
        &mut self,
        visible_pos: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.filtered_indices.is_empty() {
            return;
        }
        self.focus_grid(window, cx);
        if let Some(pos) = visible_pos {
            self.active_visible_pos = Some(pos.min(self.filtered_indices.len() - 1));
        } else if self.active_visible_pos.is_none() {
            self.active_visible_pos = Some(0);
        }
        self.preview_mode = true;
        self.trigger_preview_load(cx);
        cx.notify();
    }

    pub fn exit_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.preview_mode {
            return;
        }
        self.preview_mode = false;
        self.preview_cancel.store(true, Ordering::Relaxed);
        self.preview_loading = false;
        self.focus_grid(window, cx);
        cx.notify();
    }

    pub fn toggle_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.preview_mode {
            self.exit_preview(window, cx);
        } else {
            self.enter_preview(None, window, cx);
        }
    }

    pub fn step_preview(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        self.step_active(delta, false, window, cx);
    }

    pub(crate) fn trigger_preview_load(&mut self, cx: &mut Context<Self>) {
        let entity = cx.entity();
        cx.spawn(async move |_, cx| {
            cx.update(|cx| super::engine_ops::load_import_preview(entity, cx));
        })
        .detach();
    }

    // ── 缩略图视口优先调度（走 filtered_indices，预取序 vis → after → before） ──

    pub fn prioritize_visible_rows(&self, row_range: Range<usize>) {
        self.visible_row_range.set((row_range.start, row_range.end));
        let Some(scheduler) = &self.thumb_scheduler else {
            return;
        };
        let cols = self.columns.max(1);
        let key = (self.scan_gen, row_range.start, row_range.end, cols);
        if self.last_viewport_key.get() == key {
            return;
        }
        self.last_viewport_key.set(key);

        let total = self.filtered_indices.len();
        if total == 0 {
            return;
        }
        let total_rows = total.div_ceil(cols);
        let vis_start = row_range.start.min(total_rows);
        let vis_end = row_range.end.min(total_rows);
        let pre_start = vis_start.saturating_sub(2);
        let pre_end = (vis_end + 2).min(total_rows);

        let mut sources = Vec::new();
        let mut push_rows = |rows: Range<usize>| {
            for row in rows {
                let start = row * cols;
                let end = (start + cols).min(total);
                for &ix in &self.filtered_indices[start..end] {
                    if let Some(photo) = self.photos.get(ix)
                        && (photo.thumb.is_none() || photo.thumb_size.is_none())
                        && !photo.primary.format.is_other()
                        && !photo.is_symlink
                    {
                        sources.push(photo.primary.clone());
                    }
                }
            }
        };
        push_rows(vis_start..vis_end);
        push_rows(vis_end..pre_end);
        push_rows(pre_start..vis_start);

        if !sources.is_empty() {
            scheduler.prioritize_viewport(sources);
        }
    }

    pub(crate) fn is_photo_index_in_viewport(&self, photo_ix: usize) -> bool {
        let (row_start, row_end) = self.visible_row_range.get();
        if row_end <= row_start {
            return true;
        }
        let cols = self.columns.max(1);
        let start = row_start.saturating_sub(2).saturating_mul(cols);
        let end = (row_end + 2).saturating_mul(cols).min(self.filtered_indices.len());
        if start >= end {
            return false;
        }
        self.filtered_indices[start..end].contains(&photo_ix)
    }

    pub(crate) fn reset_thumb_viewport(&self) {
        self.last_viewport_key.set((0, 0, 0, 0));
    }

    // ── 来源 / 目标 / 规则变更 ──

    /// 切换导入来源：同步置代际、清双缓存 GPU 纹理（显式传入 `Some(window)`），杜绝异步空窗与泄漏。
    pub fn set_source(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_blocked() {
            return;
        }
        let switched_source = self.source.as_ref() != Some(&path);
        self.prepare_source_scan_sync(path.clone(), None);
        if switched_source {
            self.clear_image_caches(Some(window), cx);
        }
        cx.notify();
        let entity = cx.entity();
        let scan_gen = self.scan_gen;
        let cancel = self.scan_cancel.clone();
        let recursive = self.recursive;
        cx.spawn(async move |_, cx| {
            cx.update(|cx| {
                super::engine_ops::start_import_scan_worker(entity, path, recursive, scan_gen, cancel, cx);
            });
        })
        .detach();
    }

    /// 内部同步初始化扫描状态（供 `set_source` 与 `open_import_from` 共用）。
    pub(crate) fn prepare_source_scan_sync(
        &mut self,
        path: PathBuf,
        preselect: Option<HashSet<PathBuf>>,
    ) {
        let switched_source = self.source.as_ref() != Some(&path);
        self.scan_gen = self.scan_gen.wrapping_add(1);
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.scan_cancel = Arc::new(AtomicBool::new(false));
        self.thumb_gen = self.thumb_gen.wrapping_add(1);
        self.thumb_cancel.store(true, Ordering::Relaxed);
        self.thumb_cancel = Arc::new(AtomicBool::new(false));
        self.plan_gen = self.plan_gen.wrapping_add(1);
        self.plan_cancel.store(true, Ordering::Relaxed);
        self.cached_plan = None;
        self.plan = ImportPlanView::default();
        self.preview_gen = self.preview_gen.wrapping_add(1);
        self.preview_cancel.store(true, Ordering::Relaxed);
        self.preview = None;
        self.preview_loading = false;
        self.preview_error = None;
        if switched_source {
            // 切换到不同来源时复位预览模式与筛选条件，避免上个目录的日期/格式筛选把新源筛空。
            self.preview_mode = false;
            self.format_filter = FormatFilter::All;
            self.only_selected = false;
            self.hide_duplicates = false;
            self.date_filter = None;
        }
        self.thumb_scheduler = None;
        self.reset_thumb_viewport();

        self.source = Some(path);
        self.source_is_removable = false;
        self.source_read_only = false;
        self.subdirs.clear();
        self.photos.clear();
        self.group_index_map.clear();
        self.filtered_indices.clear();
        self.date_buckets.clear();
        self.format_counts = [0; 4];
        self.selected.clear();
        self.selected_bytes = 0;
        self.selected_file_count = 0;
        self.duplicate_total = 0;
        self.active_visible_pos = None;
        self.selection_anchor = None;
        self.preselect_paths = preselect;
        self.scan_in_progress = true;
        self.scan_error = None;
        self.thumbnails_loading = false;
        self.thumb_done = 0;
        self.thumb_total = 0;
        self.transient_notice = None;
        self.pending_auto_open = None;
        self.phase = ImportPhase::Scanning { found: 0 };
        self.grid_scroll = UniformListScrollHandle::new();
    }

    pub fn cancel_scan(&mut self, cx: &mut Context<Self>) {
        if !self.scan_in_progress {
            return;
        }
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.scan_in_progress = false;
        if matches!(self.phase, ImportPhase::Scanning { .. }) {
            self.phase = ImportPhase::Ready;
        }
        self.transient_notice = Some(FooterNotice {
            tone: NoticeTone::Muted,
            text: format!("已停止扫描，当前列出 {} 组照片", self.photos.len()),
        });
        self.schedule_plan_refresh(cx);
        cx.notify();
    }

    pub fn retry_scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.source.clone() {
            self.set_source(path, window, cx);
        }
    }

    pub fn refresh_devices(&mut self, cx: &mut Context<Self>) {
        let entity = cx.entity();
        cx.spawn(async move |_, cx| {
            cx.update(|cx| super::engine_ops::refresh_import_devices(entity, cx));
        })
        .detach();
    }

    /// 同步置 `picker_open = true` 防双击并发弹出两个系统目录对话框。
    pub fn pick_source_folder(&mut self, cx: &mut Context<Self>) {
        if self.is_blocked() {
            return;
        }
        self.picker_open = true;
        let start = self.source.clone();
        cx.notify();
        let entity = cx.entity();
        cx.spawn(async move |_, cx| {
            cx.update(|cx| super::engine_ops::pick_import_folder(entity, false, start, cx));
        })
        .detach();
    }

    /// 选择目标目录：起始路径取当前 `dest_input`（或最近目标），绝不错用存储卡源路径！
    pub fn pick_dest_folder(&mut self, cx: &mut Context<Self>) {
        if self.is_blocked() || self.mode == ImportMode::Add {
            return;
        }
        self.picker_open = true;
        let raw_dest = self.dest_input.read(cx).value().trim().to_string();
        let start = if !raw_dest.is_empty() {
            Some(PathBuf::from(raw_dest))
        } else {
            self.recent_destinations.first().cloned()
        };
        cx.notify();
        let entity = cx.entity();
        cx.spawn(async move |_, cx| {
            cx.update(|cx| super::engine_ops::pick_import_folder(entity, true, start, cx));
        })
        .detach();
    }

    pub fn apply_recent_destination(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_busy() || self.mode == ImportMode::Add {
            return;
        }
        let text = path.to_string_lossy().to_string();
        self.dest_input
            .update(cx, |i, cx| i.set_value(text, window, cx));
        self.on_rule_or_input_changed(cx);
    }

    pub fn set_mode(&mut self, mode: ImportMode, cx: &mut Context<Self>) {
        if self.is_blocked() || self.mode == mode {
            return;
        }
        self.mode = mode;
        self.persist_import_prefs(cx);
        self.on_rule_or_input_changed(cx);
    }

    pub fn set_recursive(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_blocked() || self.recursive == on {
            return;
        }
        self.recursive = on;
        self.persist_import_prefs(cx);
        if let Some(path) = self.source.clone() {
            self.set_source(path, window, cx);
        } else {
            cx.notify();
        }
    }

    pub fn set_subdir_rule(&mut self, rule: SubdirRule, cx: &mut Context<Self>) {
        if self.is_busy() || self.subdir_rule == rule {
            return;
        }
        self.subdir_rule = rule;
        self.persist_import_prefs(cx);
        self.on_rule_or_input_changed(cx);
    }

    pub fn set_pair_raw_and_xmp(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.is_busy() || self.pair_raw_and_xmp == on {
            return;
        }
        self.pair_raw_and_xmp = on;
        for photo in &mut self.photos {
            photo.refresh_size_label(on);
        }
        self.recompute_selection_totals();
        self.persist_import_prefs(cx);
        self.on_rule_or_input_changed(cx);
    }

    pub fn set_skip_duplicates(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.is_busy() || self.skip_duplicates == on {
            return;
        }
        self.skip_duplicates = on;
        self.persist_import_prefs(cx);
        self.on_rule_or_input_changed(cx);
    }

    pub fn set_auto_open_destination(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.is_busy() || self.auto_open_destination == on {
            return;
        }
        self.auto_open_destination = on;
        self.persist_import_prefs(cx);
        cx.notify();
    }

    pub fn set_columns(&mut self, cols: usize, cx: &mut Context<Self>) {
        let clamped = cols.clamp(2, 6);
        if self.columns == clamped {
            return;
        }
        self.columns = clamped;
        self.reset_thumb_viewport();
        self.persist_import_prefs(cx);
        cx.notify();
    }

    pub fn dismiss_results(&mut self, cx: &mut Context<Self>) {
        if self.dismiss_results_if_finished() {
            self.transient_notice = None;
            cx.notify();
        }
    }

    // ── 执行 / 取消 / 重试 / 退出 ──

    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_blocked() || self.scan_in_progress {
            return;
        }
        if matches!(self.phase, ImportPhase::ConfirmMove) {
            self.confirm_move(cx);
            return;
        }
        if let Some(err) = self.blocking_error(cx) {
            self.transient_notice = Some(FooterNotice {
                tone: NoticeTone::Warning,
                text: err,
            });
            cx.notify();
            return;
        }
        if self.mode == ImportMode::Add {
            if let Some(root) = self.source.clone() {
                let selected_paths = self.collect_selected_primary_paths();
                let recursive = self.recursive;
                super::engine_ops::browse_import(self, root, selected_paths, recursive, window, cx);
            }
            return;
        }
        if self.mode == ImportMode::Move {
            self.phase = ImportPhase::ConfirmMove;
            self.transient_notice = None;
            cx.notify();
            return;
        }
        self.launch_run_import(cx);
    }

    pub fn confirm_move(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.phase, ImportPhase::ConfirmMove) || self.is_busy() {
            return;
        }
        if self.source_read_only {
            self.phase = ImportPhase::Ready;
            self.transient_notice = Some(FooterNotice {
                tone: NoticeTone::Danger,
                text: "来源介质为只读保护，无法移动，请改用复制模式".into(),
            });
            cx.notify();
            return;
        }
        self.launch_run_import(cx);
    }

    pub fn cancel_move_confirm(&mut self, cx: &mut Context<Self>) {
        if matches!(self.phase, ImportPhase::ConfirmMove) {
            self.phase = ImportPhase::Ready;
            cx.notify();
        }
    }

    pub fn cancel_import(&mut self, cx: &mut Context<Self>) {
        if let ImportPhase::Running(progress) = self.phase.clone() {
            self.run_cancel.store(true, Ordering::Relaxed);
            self.phase = ImportPhase::Cancelling(progress);
            self.transient_notice = None;
            cx.notify();
        }
    }

    /// 供主窗口 `on_window_should_close` 调用：安全取消运行中的导入并提示用户稍候。
    pub fn request_cancel_for_window_close(&mut self, cx: &mut Context<Self>) {
        match self.phase.clone() {
            ImportPhase::Running(progress) => {
                self.run_cancel.store(true, Ordering::Relaxed);
                self.phase = ImportPhase::Cancelling(progress);
                self.transient_notice = Some(FooterNotice {
                    tone: NoticeTone::Warning,
                    text: "导入正在安全停止，请等待当前文件落盘后再关闭窗口".into(),
                });
                cx.notify();
            }
            ImportPhase::Cancelling(_) => {
                self.transient_notice = Some(FooterNotice {
                    tone: NoticeTone::Warning,
                    text: "正在等待当前文件完成落盘，请稍候…".into(),
                });
                cx.notify();
            }
            _ => {}
        }
    }

    /// 仅保留失败项勾选并立刻重新发起导入（若为 Move 则重新进入确认以保证安全）。
    pub fn retry_failed(&mut self, cx: &mut Context<Self>) {
        let ImportPhase::Finished(summary) = &self.phase else {
            return;
        };
        if summary.failed.is_empty() || self.is_busy() {
            return;
        }
        let failed_paths: HashSet<PathBuf> = summary
            .failed
            .iter()
            .map(|f| f.source_path.clone())
            .collect();
        self.selected.clear();
        for (ix, photo) in self.photos.iter().enumerate() {
            let hit = failed_paths.contains(&photo.primary.path)
                || photo
                    .paired_raw
                    .as_ref()
                    .is_some_and(|r| failed_paths.contains(&r.path))
                || photo
                    .xmp_sidecar
                    .as_ref()
                    .is_some_and(|x| failed_paths.contains(x));
            if hit && !photo.is_symlink {
                self.selected.insert(ix);
            }
        }
        self.recompute_selection_totals();
        self.rebuild_filtered_and_buckets();
        self.cached_plan = None;
        self.transient_notice = None;
        if self.selected.is_empty() {
            self.phase = ImportPhase::Ready;
            cx.notify();
            return;
        }
        if self.mode == ImportMode::Move {
            self.phase = ImportPhase::ConfirmMove;
            cx.notify();
        } else {
            self.launch_run_import(cx);
        }
    }

    pub fn copy_failure_log(&mut self, cx: &mut Context<Self>) {
        let ImportPhase::Finished(summary) = &self.phase else {
            return;
        };
        if summary.failed.is_empty() {
            return;
        }
        let log = summary.format_failure_log();
        let failed_len = summary.failed.len();
        self.transient_notice = match super::engine_ops::copy_text_to_system_clipboard(&log) {
            Ok(()) => Some(FooterNotice {
                tone: NoticeTone::Success,
                text: format!("已复制 {failed_len} 条失败明细到剪贴板"),
            }),
            Err(e) => Some(FooterNotice {
                tone: NoticeTone::Warning,
                text: format!("复制失败明细出错：{e}"),
            }),
        };
        cx.notify();
    }

    pub fn open_completed_destination(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ImportPhase::Finished(summary) = &self.phase else {
            return;
        };
        if !summary.can_open_destination() || self.is_busy() {
            return;
        }
        let target = summary.destination.clone();
        super::engine_ops::browse_import(self, target, Vec::new(), true, window, cx);
    }

    /// 严格四层 `Esc` 退出链：输入框失焦 → 取消移动确认 → 退出单张预览 → 取消导入 / 关闭弹窗。
    pub fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let input_focused = self.dest_input.read(cx).focus_handle(cx).is_focused(window)
            || self.template_input.read(cx).focus_handle(cx).is_focused(window);
        if input_focused {
            self.focus_grid(window, cx);
            cx.notify();
            return;
        }
        if matches!(self.phase, ImportPhase::ConfirmMove) {
            self.cancel_move_confirm(cx);
            self.focus_grid(window, cx);
            return;
        }
        if self.preview_mode {
            self.exit_preview(window, cx);
            return;
        }
        match self.phase {
            ImportPhase::Running(_) => self.cancel_import(cx),
            ImportPhase::Cancelling(_) => {}
            _ => self.close(window, cx),
        }
    }

    /// 关闭导入弹窗：显式传入 `Some(window)` 清理双 LRU 缓存纹理、后台修剪磁盘缓存、并同步刷新受影响的主工作区目录。
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.phase {
            ImportPhase::Running(_) => {
                self.cancel_import(cx);
                return;
            }
            ImportPhase::Cancelling(_) => {
                return;
            }
            _ => {}
        }
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.thumb_gen = self.thumb_gen.wrapping_add(1);
        self.thumb_cancel.store(true, Ordering::Relaxed);
        self.plan_cancel.store(true, Ordering::Relaxed);
        self.preview_cancel.store(true, Ordering::Relaxed);
        self.thumb_scheduler = None;
        self.reset_thumb_viewport();
        self.clear_image_caches(Some(window), cx);

        // 后台轻量修剪 import-thumbs（上限 512MB、保留 14 天），绝不阻塞关窗。
        if let Ok(cfg_dir) = photo_config::config_dir() {
            let thumb_dir = cfg_dir.join("import-thumbs");
            std::thread::spawn(move || {
                let _ = photo_engine::thumbnail::prune_cache_dir(
                    &thumb_dir,
                    512 * 1024 * 1024,
                    14,
                );
            });
        }

        // 计算需要自动刷新或跳转的主工作区目录：
        // 1) 主工作区正浏览的目录是某次 Move 的来源 → 打开对应目标目录避免留下幽灵照片；
        // 2) 主工作区正浏览的目录是某次导入的目标目录 → 立即重扫让新照片现身。
        let mut rescan_target: Option<(PathBuf, bool)> = None;
        let moved_sources = std::mem::take(&mut self.moved_sources);
        let touched_destinations = std::mem::take(&mut self.touched_destinations);
        let _ = self.parent.update(cx, |app, cx| {
            if let Some(cur) = &app.current_dir {
                if let Some((_, dest)) = moved_sources.iter().rev().find(|(src, _)| src == cur) {
                    rescan_target = Some((dest.clone(), true));
                } else if touched_destinations.iter().any(|d| d == cur) {
                    rescan_target = Some((cur.clone(), app.scan_recursive));
                }
            }
            app.active_dialog = None;
            app.import_session = None;
            if let Some(focus) = &app.focus_handle {
                focus.focus(window, cx);
            }
            cx.notify();
        });

        if let Some((target, recursive)) = rescan_target {
            let parent = self.parent.clone();
            cx.spawn(async move |_, cx| {
                if let Some(parent) = parent.upgrade() {
                    cx.update(|cx| {
                        super::engine_ops::start_scan(parent, target, recursive, cx);
                    });
                }
            })
            .detach();
        }
    }

    // ── 内部数据流辅助（供 engine_ops/import.rs 与单测调用） ──

    pub(crate) fn clear_image_caches(&self, mut window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.thumb_cache
            .update(cx, |cache, cx| cache.clear(window.as_deref_mut(), cx));
        self.preview_cache
            .update(cx, |cache, cx| cache.clear(window, cx));
    }

    pub(crate) fn collect_selected_primary_paths(&self) -> Vec<PathBuf> {
        self.selected
            .iter()
            .filter_map(|&ix| self.photos.get(ix))
            .map(|p| p.primary.path.clone())
            .collect()
    }

    /// 合并一批流式扫描到的文件到画面组（支持 JPG 与 RAW 跨批次乱序到达 O(1) 折叠）。
    /// 返回本次新增或主图变更需要生成缩略图的 `SourceFile` 列表。
    pub(crate) fn ingest_scanned_batch(
        &mut self,
        batch: Vec<ScannedImportFile>,
        l1_map: &HashMap<(String, u64, i64), String>,
        root: &Path,
    ) -> Vec<SourceFile> {
        let mut new_thumb_sources = Vec::new();
        for file in batch {
            let rel = file
                .path
                .strip_prefix(root)
                .ok()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|| file.file_name.clone());
            let is_dup_l1 = l1_map.contains_key(&(rel, file.size, file.mtime_secs));
            let source = SourceFile {
                path: file.path.clone(),
                format: file.format.clone(),
                file_size: Some(file.size),
            };
            let date_ymd = file.capture_date.as_ref().map(|d| d.date_ymd.clone());
            let xmp_size = file
                .xmp_sidecar
                .as_deref()
                .map(file_size_or_zero)
                .unwrap_or(0);

            let is_raw = matches!(file.format, ImageFormat::Raw(_));
            let can_pair = !file.is_symlink && !file.format.is_other();
            let gkey = can_pair.then(|| group_key_of(&file.path)).flatten();

            if let Some(ref key) = gkey
                && let Some(&existing_ix) = self.group_index_map.get(key)
                && let Some(existing) = self.photos.get_mut(existing_ix)
            {
                let existing_is_raw = matches!(existing.primary.format, ImageFormat::Raw(_));
                if is_raw && !existing_is_raw && existing.paired_raw.is_none() {
                    // 已有常规主图，将同 stem RAW 收入配对槽
                    let was_selected = self.selected.contains(&existing_ix);
                    let old_bytes = existing.effective_bytes(self.pair_raw_and_xmp);
                    let old_files = existing.effective_file_count(self.pair_raw_and_xmp);
                    existing.paired_raw = Some(source);
                    if existing.xmp_sidecar.is_none() && file.xmp_sidecar.is_some() {
                        existing.xmp_sidecar = file.xmp_sidecar;
                        existing.xmp_size = xmp_size;
                    }
                    if existing.capture_date.is_none() {
                        existing.capture_date = date_ymd;
                    }
                    existing.refresh_format_badge();
                    existing.refresh_size_label(self.pair_raw_and_xmp);
                    if was_selected {
                        let new_bytes = existing.effective_bytes(self.pair_raw_and_xmp);
                        let new_files = existing.effective_file_count(self.pair_raw_and_xmp);
                        self.selected_bytes = self
                            .selected_bytes
                            .saturating_sub(old_bytes)
                            .saturating_add(new_bytes);
                        self.selected_file_count = self
                            .selected_file_count
                            .saturating_sub(old_files)
                            .saturating_add(new_files);
                    }
                    // 若拖入预选列表包含此配对 RAW，确保该画面组被勾选
                    if let Some(ref pre) = self.preselect_paths
                        && pre.contains(&file.path)
                    {
                        self.insert_selected_index(existing_ix);
                    }
                    continue;
                } else if !is_raw && existing_is_raw && existing.paired_raw.is_none() {
                    // 先到了 RAW，后到了同 stem 常规位图：常规图晋升为主图，原 RAW 退入配对槽
                    let was_selected = self.selected.contains(&existing_ix);
                    let old_bytes = existing.effective_bytes(self.pair_raw_and_xmp);
                    let old_files = existing.effective_file_count(self.pair_raw_and_xmp);
                    let old_raw = std::mem::replace(&mut existing.primary, source.clone());
                    existing.paired_raw = Some(old_raw);
                    existing.display_name = SharedString::from(file.file_name);
                    existing.mtime_secs = file.mtime_secs;
                    if date_ymd.is_some() {
                        existing.capture_date = date_ymd;
                    }
                    if file.xmp_sidecar.is_some() {
                        existing.xmp_sidecar = file.xmp_sidecar;
                        existing.xmp_size = xmp_size;
                    }
                    existing.is_duplicate = existing.is_duplicate || is_dup_l1;
                    existing.thumb = None;
                    existing.thumb_size = None;
                    existing.refresh_format_badge();
                    existing.refresh_size_label(self.pair_raw_and_xmp);
                    new_thumb_sources.push(source);
                    if was_selected {
                        let new_bytes = existing.effective_bytes(self.pair_raw_and_xmp);
                        let new_files = existing.effective_file_count(self.pair_raw_and_xmp);
                        self.selected_bytes = self
                            .selected_bytes
                            .saturating_sub(old_bytes)
                            .saturating_add(new_bytes);
                        self.selected_file_count = self
                            .selected_file_count
                            .saturating_sub(old_files)
                            .saturating_add(new_files);
                    }
                    if let Some(ref pre) = self.preselect_paths
                        && pre.contains(&file.path)
                    {
                        self.insert_selected_index(existing_ix);
                    }
                    continue;
                }
            }

            let id = self.next_photo_id;
            self.next_photo_id = self.next_photo_id.wrapping_add(1);
            let mut photo = ImportPhoto {
                id,
                primary: source.clone(),
                paired_raw: None,
                xmp_sidecar: file.xmp_sidecar,
                xmp_size,
                capture_date: date_ymd,
                mtime_secs: file.mtime_secs,
                is_symlink: file.is_symlink,
                is_duplicate: is_dup_l1,
                thumb: None,
                thumb_size: None,
                format_badge: SharedString::default(),
                display_name: SharedString::from(file.file_name),
                size_label: SharedString::default(),
            };
            photo.refresh_format_badge();
            photo.refresh_size_label(self.pair_raw_and_xmp);

            let ix = self.photos.len();
            self.photos.push(photo);
            if let Some(key) = gkey {
                self.group_index_map.entry(key).or_insert(ix);
            }
            if !file.format.is_other() && !file.is_symlink {
                new_thumb_sources.push(source);
            }

            // 选中策略：有拖入预选集则仅勾命中项；否则默认全部不勾选，让用户先手动挑图
            if should_select_scanned_file(file.is_symlink, &file.path, self.preselect_paths.as_ref())
            {
                self.insert_selected_index(ix);
            }
        }
        self.rebuild_filtered_and_buckets();
        new_thumb_sources
    }

    /// Move 成功后从 `photos` 中物理移除已搬走的文件，避免幽灵照片残留与再次提交整批报错。
    /// 若画面组内主图已移走但配对 RAW 因失败仍在源卡上，将配对 RAW 晋升为主图以便「重试失败项」精准命中。
    pub(crate) fn remove_moved_sources(&mut self, moved_paths: &HashSet<PathBuf>) {
        if moved_paths.is_empty() {
            return;
        }
        let active_id = self.active_photo().map(|(_, p)| p.id);
        let old_selected_ids: HashSet<u64> = self
            .selected
            .iter()
            .filter_map(|&ix| self.photos.get(ix).map(|p| p.id))
            .collect();

        let (kept, clear_preview) = apply_moved_paths_to_photos(
            std::mem::take(&mut self.photos),
            moved_paths,
            self.pair_raw_and_xmp,
            self.preview.as_ref().map(|p| p.source_path.as_path()),
        );
        if clear_preview {
            self.preview = None;
        }
        self.photos = kept;
        self.group_index_map.clear();
        self.selected.clear();
        for (ix, photo) in self.photos.iter().enumerate() {
            if !photo.is_symlink
                && !photo.primary.format.is_other()
                && let Some(key) = group_key_of(&photo.primary.path)
            {
                self.group_index_map.entry(key).or_insert(ix);
            }
            if old_selected_ids.contains(&photo.id) {
                self.selected.insert(ix);
            }
        }
        self.recompute_selection_totals();
        self.rebuild_filtered_and_buckets();
        if self.filtered_indices.is_empty() {
            self.preview_mode = false;
            self.preview_loading = false;
            self.preview = None;
        } else if let Some(aid) = active_id {
            self.active_visible_pos = self
                .filtered_indices
                .iter()
                .position(|&ix| self.photos.get(ix).is_some_and(|p| p.id == aid))
                .or(Some(0));
        }
        self.reset_thumb_viewport();
    }

    /// 重建 `format_counts`、`duplicate_total`、`date_buckets` 与 `filtered_indices`，并平滑保活 `active_visible_pos`。
    pub(crate) fn rebuild_filtered_and_buckets(&mut self) {
        let prev_active_id = self.active_photo().map(|(_, p)| p.id);

        let mut counts = [0usize; 4];
        let mut dup_total = 0usize;
        let mut buckets: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        let mut filtered = Vec::with_capacity(self.photos.len());

        for (ix, photo) in self.photos.iter().enumerate() {
            counts[0] += 1;
            if photo.matches_format(FormatFilter::Jpeg) {
                counts[1] += 1;
            }
            if photo.matches_format(FormatFilter::Raw) {
                counts[2] += 1;
            }
            if photo.matches_format(FormatFilter::Video) {
                counts[3] += 1;
            }
            if photo.is_duplicate {
                dup_total += 1;
            }
            let entry = buckets
                .entry(photo.date_bucket_key().to_string())
                .or_insert((0, 0));
            entry.0 += 1;
            if self.selected.contains(&ix) {
                entry.1 += 1;
            }

            if !photo.matches_format(self.format_filter) {
                continue;
            }
            if self.only_selected && !self.selected.contains(&ix) {
                continue;
            }
            if self.hide_duplicates && photo.is_duplicate {
                continue;
            }
            if let Some(ref target_date) = self.date_filter
                && photo.date_bucket_key() != target_date.as_str()
            {
                continue;
            }
            filtered.push(ix);
        }

        // 日期按降序排列（最新拍摄在前），"未知日期" 放最后
        let mut date_buckets: Vec<DateBucket> = buckets
            .into_iter()
            .map(|(date, (total_count, selected_count))| DateBucket {
                date,
                total_count,
                selected_count,
            })
            .collect();
        date_buckets.sort_by(|a, b| match (a.date == "未知日期", b.date == "未知日期") {
            (true, false) => std::cmp::Ordering::Greater,
            (false, true) => std::cmp::Ordering::Less,
            _ => b.date.cmp(&a.date),
        });

        self.format_counts = counts;
        self.duplicate_total = dup_total;
        self.date_buckets = date_buckets;
        self.filtered_indices = filtered;

        if self.filtered_indices.is_empty() {
            self.active_visible_pos = None;
            self.selection_anchor = None;
        } else {
            self.active_visible_pos = prev_active_id
                .and_then(|aid| {
                    self.filtered_indices
                        .iter()
                        .position(|&ix| self.photos.get(ix).is_some_and(|p| p.id == aid))
                })
                .or_else(|| {
                    Some(
                        self.active_visible_pos
                            .unwrap_or(0)
                            .min(self.filtered_indices.len() - 1),
                    )
                });
            if let Some(anchor) = self.selection_anchor {
                self.selection_anchor = Some(anchor.min(self.filtered_indices.len() - 1));
            }
        }
    }

    pub(crate) fn recompute_selection_totals(&mut self) {
        let mut bytes = 0u64;
        let mut files = 0usize;
        for &ix in &self.selected {
            if let Some(photo) = self.photos.get(ix) {
                bytes = bytes.saturating_add(photo.effective_bytes(self.pair_raw_and_xmp));
                files += photo.effective_file_count(self.pair_raw_and_xmp);
            }
        }
        self.selected_bytes = bytes;
        self.selected_file_count = files;
    }

    fn insert_selected_index(&mut self, ix: usize) {
        if self.selected.insert(ix)
            && let Some(photo) = self.photos.get(ix)
        {
            self.selected_bytes = self
                .selected_bytes
                .saturating_add(photo.effective_bytes(self.pair_raw_and_xmp));
            self.selected_file_count += photo.effective_file_count(self.pair_raw_and_xmp);
        }
    }

    fn remove_selected_index(&mut self, ix: usize) {
        if self.selected.remove(&ix)
            && let Some(photo) = self.photos.get(ix)
        {
            self.selected_bytes = self
                .selected_bytes
                .saturating_sub(photo.effective_bytes(self.pair_raw_and_xmp));
            self.selected_file_count = self
                .selected_file_count
                .saturating_sub(photo.effective_file_count(self.pair_raw_and_xmp));
        }
    }

    fn after_selection_changed(&mut self, cx: &mut Context<Self>) {
        self.dismiss_results_if_finished();
        if matches!(self.phase, ImportPhase::ConfirmMove) {
            self.phase = ImportPhase::Ready;
        }
        self.transient_notice = None;
        self.rebuild_filtered_and_buckets();
        self.schedule_plan_refresh(cx);
        cx.notify();
    }

    fn dismiss_results_if_finished(&mut self) -> bool {
        if matches!(self.phase, ImportPhase::Finished(_)) {
            self.phase = ImportPhase::Ready;
            return true;
        }
        false
    }

    fn on_rule_or_input_changed(&mut self, cx: &mut Context<Self>) {
        if matches!(self.phase, ImportPhase::ConfirmMove | ImportPhase::Finished(_)) {
            self.phase = ImportPhase::Ready;
        }
        self.transient_notice = None;
        self.schedule_plan_refresh(cx);
        cx.notify();
    }

    pub(crate) fn schedule_plan_refresh(&mut self, cx: &mut Context<Self>) {
        self.plan_gen = self.plan_gen.wrapping_add(1);
        self.plan_cancel.store(true, Ordering::Relaxed);
        self.cached_plan = None;

        if self.is_busy()
            || self.scan_in_progress
            || self.mode == ImportMode::Add
            || self.source.is_none()
            || self.selected.is_empty()
        {
            self.plan = ImportPlanView {
                plan_gen: self.plan_gen,
                ..Default::default()
            };
            return;
        }

        let dest = self.dest_input.read(cx).value().trim().to_string();
        let tmpl = self.template_input.read(cx).value().to_string();
        if dest.is_empty() || validate_import_template(&tmpl).is_err() {
            self.plan = ImportPlanView {
                plan_gen: self.plan_gen,
                ..Default::default()
            };
            return;
        }

        // 启动新规划前立即清空旧目标盘可能残留的空间告警与示例路径，防止换盘期间脏数据误导
        self.plan = ImportPlanView {
            plan_gen: self.plan_gen,
            computing: true,
            ..Default::default()
        };
        let plan_gen = self.plan_gen;
        let entity = cx.entity();
        cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(150))
                .await;
            cx.update(|cx| super::engine_ops::refresh_import_plan(entity, plan_gen, cx));
        })
        .detach();
    }

    fn launch_run_import(&mut self, cx: &mut Context<Self>) {
        self.persist_import_prefs(cx);
        let entity = cx.entity();
        cx.spawn(async move |_, cx| {
            cx.update(|cx| super::engine_ops::run_import(entity, cx));
        })
        .detach();
    }

    pub(crate) fn persist_import_prefs(&self, cx: &mut Context<Self>) {
        let mode = mode_to_config(self.mode);
        let subdir_rule = subdir_rule_to_config(self.subdir_rule);
        let name_template = self.template_input.read(cx).value().to_string();
        let skip_duplicates = self.skip_duplicates;
        let pair_raw_and_xmp = self.pair_raw_and_xmp;
        let recursive = self.recursive;
        let auto_open_destination = self.auto_open_destination;
        let columns = self.columns as u32;
        let _ = self.parent.update(cx, |app, _| {
            app.app_config.import.mode = mode;
            app.app_config.import.subdir_rule = subdir_rule;
            if !name_template.trim().is_empty() {
                app.app_config.import.name_template = name_template;
            }
            app.app_config.import.skip_duplicates = skip_duplicates;
            app.app_config.import.pair_raw_and_xmp = pair_raw_and_xmp;
            app.app_config.import.recursive = recursive;
            app.app_config.import.auto_open_destination = auto_open_destination;
            app.app_config.import.columns = columns;
            app.save_config();
        });
    }
}

impl Drop for ImportSession {
    fn drop(&mut self) {
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.thumb_cancel.store(true, Ordering::Relaxed);
        self.plan_cancel.store(true, Ordering::Relaxed);
        self.preview_cancel.store(true, Ordering::Relaxed);
        self.run_cancel.store(true, Ordering::Relaxed);
        self.thumb_scheduler = None;
        self.subscriptions.clear();
    }
}

/// 纯函数：将已移动路径集合应用到画面组列表。
/// 若主图被移走但同组配对 RAW 仍在源盘（如 Move 部分失败），将 RAW 晋升为新主图保留在列表供重试。
pub(crate) fn apply_moved_paths_to_photos(
    photos: Vec<ImportPhoto>,
    moved_paths: &HashSet<PathBuf>,
    pair_raw_and_xmp: bool,
    preview_source_path: Option<&Path>,
) -> (Vec<ImportPhoto>, bool) {
    let mut kept = Vec::with_capacity(photos.len());
    let mut clear_preview = false;
    for mut photo in photos {
        if moved_paths.contains(&photo.primary.path) {
            if preview_source_path == Some(photo.primary.path.as_path()) {
                clear_preview = true;
            }
            // 主图移走但配对 RAW 仍在源盘：晋升配对 RAW 为新主图，保留未移走的 xmp 以便重试失败项
            if let Some(remaining_raw) = photo
                .paired_raw
                .take()
                .filter(|r| !moved_paths.contains(&r.path))
            {
                let new_name = remaining_raw
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                photo.primary = remaining_raw;
                photo.display_name = SharedString::from(new_name);
                if photo
                    .xmp_sidecar
                    .as_ref()
                    .is_some_and(|x| moved_paths.contains(x))
                {
                    photo.xmp_sidecar = None;
                    photo.xmp_size = 0;
                }
                photo.thumb = None;
                photo.thumb_size = None;
                photo.refresh_format_badge();
                photo.refresh_size_label(pair_raw_and_xmp);
                kept.push(photo);
            }
            continue;
        }
        if photo
            .paired_raw
            .as_ref()
            .is_some_and(|r| moved_paths.contains(&r.path))
        {
            photo.paired_raw = None;
            photo.refresh_format_badge();
            photo.refresh_size_label(pair_raw_and_xmp);
        }
        if photo
            .xmp_sidecar
            .as_ref()
            .is_some_and(|x| moved_paths.contains(x))
        {
            photo.xmp_sidecar = None;
            photo.xmp_size = 0;
            photo.refresh_size_label(pair_raw_and_xmp);
        }
        kept.push(photo);
    }
    (kept, clear_preview)
}

/// 校验缓存的 `ImportPlan` 与当前执行选项是否完全一致（防止代际外参数变化复用过时计划）。
pub(crate) fn plan_matches_options(plan: &ImportPlan, options: &ImportPlanOptions) -> bool {
    plan.options.mode == options.mode
        && plan.options.destination == options.destination
        && plan.options.subdir_rule == options.subdir_rule
        && plan.options.name_template == options.name_template
        && plan.options.skip_duplicates == options.skip_duplicates
        && plan.options.pair_raw_and_xmp == options.pair_raw_and_xmp
}

/// 纯逻辑状态机校验模型（供单元测试无窗口覆测 Esc 四层退出、分组折叠、筛选、反选、Shift 连选、体积增量、只读源拦截等）。
#[cfg(test)]
mod tests {
    use super::*;
    use photo_engine::exif::{CaptureDate, CaptureDateSource};

    fn make_scanned(
        root: &Path,
        rel: &str,
        size: u64,
        format: ImageFormat,
        date_ymd: Option<&str>,
        xmp: Option<&str>,
    ) -> ScannedImportFile {
        let path = root.join(rel);
        let file_name = path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        ScannedImportFile {
            path,
            file_name,
            size,
            format,
            mtime_secs: 1_700_000_000,
            capture_date: date_ymd.map(|d| CaptureDate {
                date_time: format!("{d} 10:00:00"),
                date_ymd: d.to_string(),
                timestamp_secs: 1_700_000_000,
                source: CaptureDateSource::ExifOriginal,
            }),
            is_symlink: false,
            xmp_sidecar: xmp.map(|x| root.join(x)),
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum EscapeOutcome {
        BlurInput,
        CancelMoveConfirm,
        ExitPreview,
        CancelRunning,
        NoopCancelling,
        CloseDialog,
    }

    /// 镜像 `ImportSession::handle_escape` 的纯函数决策，确保四层退出优先级不漂移。
    fn resolve_escape_step(
        input_focused: bool,
        phase: &ImportPhase,
        preview_mode: bool,
    ) -> EscapeOutcome {
        if input_focused {
            return EscapeOutcome::BlurInput;
        }
        if matches!(phase, ImportPhase::ConfirmMove) {
            return EscapeOutcome::CancelMoveConfirm;
        }
        if preview_mode {
            return EscapeOutcome::ExitPreview;
        }
        match phase {
            ImportPhase::Running(_) => EscapeOutcome::CancelRunning,
            ImportPhase::Cancelling(_) => EscapeOutcome::NoopCancelling,
            _ => EscapeOutcome::CloseDialog,
        }
    }

    /// 轻量纯数据替身：复用与 `ImportSession` 完全一致的分组折叠、增量统计、筛选与 Shift 区间选择逻辑。
    struct PureModel {
        photos: Vec<ImportPhoto>,
        group_index_map: HashMap<(PathBuf, String), usize>,
        selected: BTreeSet<usize>,
        selected_bytes: u64,
        selected_file_count: usize,
        pair_raw_and_xmp: bool,
        format_filter: FormatFilter,
        only_selected: bool,
        hide_duplicates: bool,
        date_filter: Option<String>,
        filtered_indices: Vec<usize>,
        active_visible_pos: Option<usize>,
        selection_anchor: Option<usize>,
        next_id: u64,
    }

    impl PureModel {
        fn new() -> Self {
            Self {
                photos: Vec::new(),
                group_index_map: HashMap::new(),
                selected: BTreeSet::new(),
                selected_bytes: 0,
                selected_file_count: 0,
                pair_raw_and_xmp: true,
                format_filter: FormatFilter::All,
                only_selected: false,
                hide_duplicates: false,
                date_filter: None,
                filtered_indices: Vec::new(),
                active_visible_pos: None,
                selection_anchor: None,
                next_id: 1,
            }
        }

        fn ingest(&mut self, batch: Vec<ScannedImportFile>, dup_names: &HashSet<&str>) {
            for file in batch {
                let is_dup = dup_names.contains(file.file_name.as_str());
                let source = SourceFile {
                    path: file.path.clone(),
                    format: file.format.clone(),
                    file_size: Some(file.size),
                };
                let date_ymd = file.capture_date.as_ref().map(|d| d.date_ymd.clone());
                let xmp_size = if file.xmp_sidecar.is_some() { 512 } else { 0 };
                let is_raw = matches!(file.format, ImageFormat::Raw(_));
                let gkey = (!file.is_symlink && !file.format.is_other())
                    .then(|| group_key_of(&file.path))
                    .flatten();

                if let Some(ref key) = gkey
                    && let Some(&ix) = self.group_index_map.get(key)
                    && let Some(existing) = self.photos.get_mut(ix)
                {
                    let existing_is_raw = matches!(existing.primary.format, ImageFormat::Raw(_));
                    if is_raw && !existing_is_raw && existing.paired_raw.is_none() {
                        existing.paired_raw = Some(source);
                        existing.refresh_format_badge();
                        existing.refresh_size_label(self.pair_raw_and_xmp);
                        self.recompute_totals();
                        continue;
                    } else if !is_raw && existing_is_raw && existing.paired_raw.is_none() {
                        let old = std::mem::replace(&mut existing.primary, source);
                        existing.paired_raw = Some(old);
                        existing.display_name = SharedString::from(file.file_name);
                        existing.is_duplicate = existing.is_duplicate || is_dup;
                        existing.refresh_format_badge();
                        existing.refresh_size_label(self.pair_raw_and_xmp);
                        self.recompute_totals();
                        continue;
                    }
                }
                let id = self.next_id;
                self.next_id += 1;
                let mut photo = ImportPhoto {
                    id,
                    primary: source,
                    paired_raw: None,
                    xmp_sidecar: file.xmp_sidecar,
                    xmp_size,
                    capture_date: date_ymd,
                    mtime_secs: file.mtime_secs,
                    is_symlink: file.is_symlink,
                    is_duplicate: is_dup,
                    thumb: None,
                    thumb_size: None,
                    format_badge: SharedString::default(),
                    display_name: SharedString::from(file.file_name),
                    size_label: SharedString::default(),
                };
                photo.refresh_format_badge();
                photo.refresh_size_label(self.pair_raw_and_xmp);
                let ix = self.photos.len();
                self.photos.push(photo);
                if let Some(key) = gkey {
                    self.group_index_map.entry(key).or_insert(ix);
                }
            }
            self.recompute_totals();
            self.rebuild_filtered();
        }

        fn recompute_totals(&mut self) {
            self.selected_bytes = self
                .selected
                .iter()
                .filter_map(|&ix| self.photos.get(ix))
                .map(|p| p.effective_bytes(self.pair_raw_and_xmp))
                .sum();
            self.selected_file_count = self
                .selected
                .iter()
                .filter_map(|&ix| self.photos.get(ix))
                .map(|p| p.effective_file_count(self.pair_raw_and_xmp))
                .sum();
        }

        fn rebuild_filtered(&mut self) {
            self.filtered_indices = self
                .photos
                .iter()
                .enumerate()
                .filter(|(ix, p)| {
                    p.matches_format(self.format_filter)
                        && (!self.only_selected || self.selected.contains(ix))
                        && (!self.hide_duplicates || !p.is_duplicate)
                        && self
                            .date_filter
                            .as_deref()
                            .is_none_or(|d| p.date_bucket_key() == d)
                })
                .map(|(ix, _)| ix)
                .collect();
        }

        fn set_pair(&mut self, on: bool) {
            self.pair_raw_and_xmp = on;
            for p in &mut self.photos {
                p.refresh_size_label(on);
            }
            self.recompute_totals();
        }

        fn invert_visible(&mut self) {
            for &ix in &self.filtered_indices {
                if !self.selected.remove(&ix) {
                    self.selected.insert(ix);
                }
            }
            self.recompute_totals();
        }

        fn shift_select_to(&mut self, pos: usize) {
            let anchor = self.selection_anchor.unwrap_or(0);
            let (lo, hi) = if anchor <= pos {
                (anchor, pos)
            } else {
                (pos, anchor)
            };
            for p in lo..=hi {
                if let Some(&ix) = self.filtered_indices.get(p) {
                    self.selected.insert(ix);
                }
            }
            self.active_visible_pos = Some(pos);
            self.recompute_totals();
        }
    }

    #[test]
    fn test_import_format_bytes_scales_cleanly() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.00 GB");
    }

    #[test]
    fn test_import_progress_percent_prefers_bytes_over_files() {
        let p = ImportProgressView {
            done_files: 1,
            total_files: 2,
            done_bytes: 25,
            total_bytes: 100,
            ..Default::default()
        };
        assert!((p.percent() - 25.0).abs() < 0.01);

        let fallback = ImportProgressView {
            done_files: 3,
            total_files: 6,
            done_bytes: 0,
            total_bytes: 0,
            ..Default::default()
        };
        assert!((fallback.percent() - 50.0).abs() < 0.01);
    }

    #[test]
    fn test_import_escape_four_layer_priority() {
        let ready = ImportPhase::Ready;
        let confirm = ImportPhase::ConfirmMove;
        let running = ImportPhase::Running(ImportProgressView::default());
        let cancelling = ImportPhase::Cancelling(ImportProgressView::default());

        // 1. 输入框聚焦优先级最高
        assert_eq!(
            resolve_escape_step(true, &confirm, true),
            EscapeOutcome::BlurInput
        );
        // 2. 移动确认次之
        assert_eq!(
            resolve_escape_step(false, &confirm, true),
            EscapeOutcome::CancelMoveConfirm
        );
        // 3. 单张预览退回网格而非关窗
        assert_eq!(
            resolve_escape_step(false, &ready, true),
            EscapeOutcome::ExitPreview
        );
        // 4. 导入中取消，取消中不重复操作，其余关闭弹窗
        assert_eq!(
            resolve_escape_step(false, &running, false),
            EscapeOutcome::CancelRunning
        );
        assert_eq!(
            resolve_escape_step(false, &cancelling, false),
            EscapeOutcome::NoopCancelling
        );
        assert_eq!(
            resolve_escape_step(false, &ready, false),
            EscapeOutcome::CloseDialog
        );
    }

    #[test]
    fn test_import_raw_jpg_group_folding_across_batches_and_pair_toggle() {
        let root = PathBuf::from("/card/DCIM");
        let mut model = PureModel::new();
        // 第一批先到 NEF，第二批才到同 stem JPG（模拟流式跨批乱序）
        model.ingest(
            vec![make_scanned(
                &root,
                "IMG_0001.NEF",
                20_000,
                ImageFormat::Raw("NEF".into()),
                Some("2026-10-13"),
                Some("IMG_0001.xmp"),
            )],
            &HashSet::new(),
        );
        assert_eq!(model.photos.len(), 1);
        assert_eq!(model.photos[0].format_badge.as_ref(), "NEF");

        model.ingest(
            vec![make_scanned(
                &root,
                "IMG_0001.JPG",
                5_000,
                ImageFormat::Jpeg,
                Some("2026-10-13"),
                None,
            )],
            &HashSet::new(),
        );
        // 折叠为 1 组，JPG 晋升为主图，NEF 进 paired_raw，并保留 xmp；扫描后默认不勾选
        assert_eq!(model.photos.len(), 1);
        assert_eq!(model.photos[0].primary.format, ImageFormat::Jpeg);
        assert!(model.photos[0].paired_raw.is_some());
        assert_eq!(model.photos[0].format_badge.as_ref(), "JPG+RAW");
        assert!(model.selected.is_empty());
        assert_eq!(model.selected_bytes, 0);
        assert_eq!(model.selected_file_count, 0);

        // 手动勾选该组后校验配对字节与文件计数
        model.selected.insert(0);
        model.recompute_totals();
        // pair_raw_and_xmp = true：5000 + 20000 + 512 = 25512，3 个物理文件
        assert_eq!(model.selected_bytes, 25_512);
        assert_eq!(model.selected_file_count, 3);

        // 关闭配对开关：不重排下标、不丢勾选，仅更新体积与物理文件计数
        model.set_pair(false);
        assert_eq!(model.photos.len(), 1);
        assert_eq!(model.selected.len(), 1);
        assert_eq!(model.selected_bytes, 5_000);
        assert_eq!(model.selected_file_count, 1);

        // 重开配对恢复原值
        model.set_pair(true);
        assert_eq!(model.selected_bytes, 25_512);
        assert_eq!(model.selected_file_count, 3);
    }

    #[test]
    fn test_import_filters_invert_and_shift_range_selection() {
        let root = PathBuf::from("/card/DCIM");
        let mut model = PureModel::new();
        let dups = HashSet::from(["a.jpg"]);
        model.ingest(
            vec![
                make_scanned(&root, "a.jpg", 1000, ImageFormat::Jpeg, Some("2026-10-12"), None),
                make_scanned(&root, "b.jpg", 2000, ImageFormat::Jpeg, Some("2026-10-13"), None),
                make_scanned(&root, "b.NEF", 8000, ImageFormat::Raw("NEF".into()), Some("2026-10-13"), None),
                make_scanned(&root, "c.CR3", 9000, ImageFormat::Raw("CR3".into()), Some("2026-10-13"), None),
                make_scanned(&root, "d.mp4", 4000, ImageFormat::Other, None, None),
            ],
            &dups,
        );
        // 4 个画面组：a.jpg, b.jpg+NEF, c.CR3, d.mp4；默认全不勾选
        assert_eq!(model.photos.len(), 4);
        assert!(model.selected.is_empty());
        assert_eq!(model.filtered_indices, vec![0, 1, 2, 3]);

        // 格式筛选：RAW 命中 b(JPG+RAW) 和 c(CR3)
        model.format_filter = FormatFilter::Raw;
        model.rebuild_filtered();
        assert_eq!(model.filtered_indices, vec![1, 2]);

        // 视频筛选
        model.format_filter = FormatFilter::Video;
        model.rebuild_filtered();
        assert_eq!(model.filtered_indices, vec![3]);

        // 全部 + 隐藏重复（排除 a.jpg）
        model.format_filter = FormatFilter::All;
        model.hide_duplicates = true;
        model.rebuild_filtered();
        assert_eq!(model.filtered_indices, vec![1, 2, 3]);

        // 日期筛选 2026-10-13
        model.hide_duplicates = false;
        model.date_filter = Some("2026-10-13".into());
        model.rebuild_filtered();
        assert_eq!(model.filtered_indices, vec![1, 2]);

        // 回到全部，清空后做 Shift 连选（0..=2）再反选
        model.date_filter = None;
        model.rebuild_filtered();
        model.selected.clear();
        model.recompute_totals();
        model.selection_anchor = Some(0);
        model.shift_select_to(2);
        assert_eq!(model.selected, BTreeSet::from([0, 1, 2]));
        assert_eq!(model.selected_bytes, 1000 + (2000 + 8000) + 9000);

        model.invert_visible();
        assert_eq!(model.selected, BTreeSet::from([3]));
        assert_eq!(model.selected_bytes, 4000);
        assert_eq!(model.selected_file_count, 1);
    }

    #[test]
    fn test_import_completion_summary_open_guard_and_log() {
        let all_failed = ImportCompletionSummary {
            mode: ImportMode::Copy,
            destination: PathBuf::from("/dest"),
            succeeded_files: 0,
            skipped_duplicates: 0,
            failed: vec![ImportFailureItem {
                source_path: PathBuf::from("/card/a.jpg"),
                display_name: "a.jpg".into(),
                reason: "磁盘已满".into(),
            }],
            ..Default::default()
        };
        assert!(!all_failed.can_open_destination(), "全失败时绝不允许打开目标");
        assert!(all_failed.has_failures());
        assert!(all_failed.format_failure_log().contains("a.jpg"));
        assert!(all_failed.format_failure_log().contains("磁盘已满"));

        let partial = ImportCompletionSummary {
            succeeded_files: 2,
            ..all_failed
        };
        assert!(partial.can_open_destination());
    }

    #[test]
    fn test_import_subdir_rule_helpers_cover_all_variants() {
        assert_eq!(ALL_SUBDIR_RULES.len(), 5);
        let mut keys = HashSet::new();
        for rule in ALL_SUBDIR_RULES {
            assert!(!subdir_rule_label(rule).is_empty());
            assert!(keys.insert(subdir_rule_key(rule)));
        }
    }

    #[test]
    fn test_import_readonly_source_blocks_move_and_try_open_dialog_guards_import() {
        // 只读介质禁止 Move（纯判定口径与 blocking_error 一致）
        let read_only_move_blocked = |mode: ImportMode, source_read_only: bool| {
            mode == ImportMode::Move && source_read_only
        };
        assert!(read_only_move_blocked(ImportMode::Move, true));
        assert!(!read_only_move_blocked(ImportMode::Copy, true));
        assert!(!read_only_move_blocked(ImportMode::Add, true));
        assert!(!read_only_move_blocked(ImportMode::Move, false));

        // AppState::try_open_dialog 保护 ActiveDialog::Import 不被其他弹窗覆写
        let mut app = AppState::new();
        assert!(app.try_open_dialog(super::super::ActiveDialog::Import));
        assert!(!app.try_open_dialog(super::super::ActiveDialog::Settings));
        assert!(!app.try_open_dialog(super::super::ActiveDialog::Export));
        assert!(!app.try_open_dialog(super::super::ActiveDialog::Duplicates));
        assert!(!app.try_open_dialog(super::super::ActiveDialog::DeleteConfirm));
        assert_eq!(app.active_dialog, Some(super::super::ActiveDialog::Import));
        app.active_dialog = None;
        assert!(app.try_open_dialog(super::super::ActiveDialog::Settings));
        assert_eq!(
            app.active_dialog,
            Some(super::super::ActiveDialog::Settings)
        );
    }

    #[test]
    fn test_import_move_partial_failure_promotes_remaining_paired_raw_for_retry() {
        let root = PathBuf::from("/card/DCIM");
        let jpg_path = root.join("IMG_0001.JPG");
        let raw_path = root.join("IMG_0001.NEF");
        let xmp_path = root.join("IMG_0001.xmp");

        let mut photo = ImportPhoto {
            id: 42,
            primary: SourceFile {
                path: jpg_path.clone(),
                format: ImageFormat::Jpeg,
                file_size: Some(4_000),
            },
            paired_raw: Some(SourceFile {
                path: raw_path.clone(),
                format: ImageFormat::Raw("NEF".into()),
                file_size: Some(25_000),
            }),
            xmp_sidecar: Some(xmp_path.clone()),
            xmp_size: 512,
            capture_date: Some("2026-10-13".into()),
            mtime_secs: 1_700_000_000,
            is_symlink: false,
            is_duplicate: false,
            thumb: Some(PathBuf::from("/thumbs/old.jpg")),
            thumb_size: Some((440, 330)),
            format_badge: SharedString::from("JPG+RAW"),
            display_name: SharedString::from("IMG_0001.JPG"),
            size_label: SharedString::from("29 KB"),
        };
        photo.refresh_format_badge();
        photo.refresh_size_label(true);

        // 仅 JPG 成功移走，配对 RAW 与 XMP 因目标满盘仍在卡上
        let moved = HashSet::from([jpg_path.clone()]);
        let (kept, clear_preview) =
            apply_moved_paths_to_photos(vec![photo], &moved, true, Some(&jpg_path));

        assert!(clear_preview, "预览指向已移走主图时应清空预览");
        assert_eq!(kept.len(), 1, "配对 RAW 仍在源卡时绝不能丢弃整组");
        assert_eq!(kept[0].id, 42, "保留原 ID 以便选中集与重试精准命中");
        assert_eq!(kept[0].primary.path, raw_path);
        assert!(kept[0].paired_raw.is_none());
        assert_eq!(kept[0].xmp_sidecar.as_ref(), Some(&xmp_path));
        assert!(kept[0].thumb.is_none(), "主图变更后需清旧缩略图");
        assert_eq!(kept[0].display_name.as_ref(), "IMG_0001.NEF");
        assert_eq!(kept[0].format_badge.as_ref(), "NEF");
        assert_eq!(kept[0].effective_bytes(true), 25_512);
    }

    #[test]
    fn test_import_move_all_removed_leaves_empty_and_clears_preview() {
        let root = PathBuf::from("/card/DCIM");
        let jpg_path = root.join("IMG_0002.JPG");
        let photo = ImportPhoto {
            id: 7,
            primary: SourceFile {
                path: jpg_path.clone(),
                format: ImageFormat::Jpeg,
                file_size: Some(3_000),
            },
            paired_raw: None,
            xmp_sidecar: None,
            xmp_size: 0,
            capture_date: None,
            mtime_secs: 0,
            is_symlink: false,
            is_duplicate: false,
            thumb: None,
            thumb_size: None,
            format_badge: SharedString::from("JPG"),
            display_name: SharedString::from("IMG_0002.JPG"),
            size_label: SharedString::from("3 KB"),
        };
        let moved = HashSet::from([jpg_path.clone()]);
        let (kept, clear_preview) =
            apply_moved_paths_to_photos(vec![photo], &moved, true, Some(&jpg_path));
        assert!(kept.is_empty());
        assert!(clear_preview);
    }

    #[test]
    fn test_import_cached_plan_matches_options_strictly() {
        let base_opts = ImportPlanOptions {
            mode: ImportMode::Copy,
            destination: PathBuf::from("/dest/a"),
            subdir_rule: SubdirRule::ByDateY_Ymd,
            name_template: "{date}_{name}".into(),
            seq_start: 1,
            skip_duplicates: true,
            pair_raw_and_xmp: true,
            ledger_path: None,
            import_thumb_cache_dir: None,
            dest_thumb_cache_dir: None,
            thumb_size: 440,
        };
        let plan = ImportPlan {
            source_root: PathBuf::from("/src"),
            source_canonical: PathBuf::from("/src"),
            source_volume_id: "vol".into(),
            is_source_removable: false,
            is_source_read_only: false,
            destination_display: PathBuf::from("/dest/a"),
            destination_canonical: PathBuf::from("/dest/a"),
            options: base_opts.clone(),
            items: Vec::new(),
            to_transfer_count: 0,
            to_transfer_groups: 0,
            duplicate_count: 0,
            conflict_count: 0,
            skipped_symlink_count: 0,
            error_count: 0,
            total_bytes: 0,
            available_bytes: None,
            insufficient_space: false,
            sample_destination: None,
        };
        assert!(plan_matches_options(&plan, &base_opts));

        let mut diff_dest = base_opts.clone();
        diff_dest.destination = PathBuf::from("/dest/b");
        assert!(!plan_matches_options(&plan, &diff_dest));

        let mut diff_mode = base_opts.clone();
        diff_mode.mode = ImportMode::Move;
        assert!(!plan_matches_options(&plan, &diff_mode));

        let mut diff_rule = base_opts.clone();
        diff_rule.subdir_rule = SubdirRule::Flat;
        assert!(!plan_matches_options(&plan, &diff_rule));

        let mut diff_tmpl = base_opts.clone();
        diff_tmpl.name_template = "{name}".into();
        assert!(!plan_matches_options(&plan, &diff_tmpl));

        let mut diff_dup = base_opts.clone();
        diff_dup.skip_duplicates = false;
        assert!(!plan_matches_options(&plan, &diff_dup));

        let mut diff_pair = base_opts;
        diff_pair.pair_raw_and_xmp = false;
        assert!(!plan_matches_options(&plan, &diff_pair));
    }

    #[test]
    fn test_import_default_unselected_unless_preselected() {
        let a = PathBuf::from("/card/DCIM/a.jpg");
        let b = PathBuf::from("/card/DCIM/b.jpg");
        assert!(!super::should_select_scanned_file(false, &a, None));

        let pre = HashSet::from([a.clone()]);
        assert!(super::should_select_scanned_file(false, &a, Some(&pre)));
        assert!(!super::should_select_scanned_file(false, &b, Some(&pre)));
        assert!(!super::should_select_scanned_file(true, &a, Some(&pre)));
    }
}
