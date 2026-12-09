//! 顶层应用根视图实现（对应 §2 界面结构与 §5 交互契约）。
//!
//! 包含：
//! - 精简三栏工作区（左 Dock 200–480px + 中间主视图 + 右 Dock 240–480px）
//! - 可选客户端自绘标题栏 (34px) 与统一工作区顶栏 Header (40px)
//! - 底部状态栏 (24px)
//! - 模态弹窗系统（导入、设置、导出、查重、连拍选优、批量确认、删除确认、批量重命名）
//! - 全局动作分发与快捷键（§5.4 Esc 优先级链与 §5.6 键位总表）

use gpui_kit::component::combobox::{ComboboxEvent, ComboboxState};
use gpui_kit::component::dock::DockPlacement;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::searchable_list::{SearchableListDelegate as _, SearchableVec};
use gpui_kit::component::select::{SelectEvent, SelectState};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::{
    App, Context, Decorations, Focusable as _, IntoElement, KeyBinding, Render, SharedString,
    Window, div, prelude::*,
};
use photo_domain::{ColorLabel, Flag, Rating};

use crate::actions::*;
use crate::model::adjust::AdjustField;
use crate::state::engine_ops::{
    cancel_copy, defer_entity_action, refresh_removable_drives, set_color_label, set_flag,
    set_rating, start_copy, start_recognition, start_scan,
};
use crate::state::{ActiveDialog, AppState, ViewMode};
use crate::views::dialogs::*;
use crate::views::*;

pub type AppRoot = AppState;

/// 从多选下拉事件里取当前选中值：Change（每次勾选）与 Confirm（关窗）都带完整选中集。
fn combobox_values(
    event: &ComboboxEvent<SearchableVec<crate::state::app_state::ChoiceOption>>,
) -> Vec<String> {
    let values = match event {
        ComboboxEvent::Change(values) | ComboboxEvent::Confirm(values) => values,
    };
    values.iter().map(|v| v.to_string()).collect()
}

impl AppState {
    /// 从当前上下文构建应用状态；设置页的主题色输入框需要 Window 才能创建。
    pub fn build(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut state = Self::new();
        state.thumb_image_cache = Some(crate::image::LruImageCache::new(256, cx));
        state.preview_original_cache = Some(crate::image::LruImageCache::new(2, cx));
        state.focus_handle = Some(cx.focus_handle());
        state.subject_review_focus_handle = Some(cx.focus_handle());
        // 自定义主题色输入框：初值 = 当前 seed（非法/缺失时回退默认墨白）
        let initial = crate::theme::resolve_seed(state.app_config.accent_color.as_deref());
        let accent_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(initial)
                .placeholder("#RRGGBB")
        });
        state.accent_input = Some(accent_input);
        // 自定义字体输入框：初值 = 当前 font_family
        let initial_font = state.app_config.font_family.clone();
        let font_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(initial_font)
                .placeholder("输入字体名称，如 Noto Sans SC")
        });
        state.font_input = Some(font_input);
        // 全局界面字体选择器：汇聚推荐预设与操作系统全部安装字体，支持中英文双向实时搜索过滤
        let font_options =
            crate::state::app_state::build_font_options(&state.app_config.font_family, cx);
        let initial_font_sh: SharedString = state.app_config.font_family.clone().into();
        let selected_ix = font_options.position(&initial_font_sh);
        let font_select = cx.new(|cx| {
            SelectState::new(font_options, selected_ix, window, cx).searchable(true)
        });
        let font_select_sub = cx.subscribe(
            &font_select,
            |this,
             _entity,
             event: &SelectEvent<SearchableVec<crate::state::app_state::ChoiceOption>>,
             cx| {
                if let SelectEvent::Confirm(Some(value)) = event {
                    let val_str = value.as_ref();
                    this.set_font_family(val_str, None, cx);
                    this.set_status_message(format!("全局字体已切换为 {val_str}"));
                    cx.notify();
                }
            },
        );
        state.font_select = Some(font_select);
        state._font_select_sub = Some(font_select_sub);

        // 筛选栏下拉：排序方式 / 每行列数（静态选项，确认即生效；换掉了原来的「点击循环」按钮）
        let sort_options = crate::state::app_state::choice_options(&crate::model::SORT_OPTIONS);
        let sort_value: SharedString = crate::model::sort_by_value(state.sort_by).into();
        let sort_ix = sort_options.position(&sort_value);
        let sort_select = cx.new(|cx| SelectState::new(sort_options, sort_ix, window, cx));
        let sort_select_sub = cx.subscribe(
            &sort_select,
            |this,
             _entity,
             event: &SelectEvent<SearchableVec<crate::state::app_state::ChoiceOption>>,
             cx| {
                if let SelectEvent::Confirm(Some(value)) = event {
                    this.set_sort_by(crate::model::sort_by_from_value(value.as_ref()), cx);
                }
            },
        );
        let cols_options = crate::state::app_state::choice_options(&crate::model::GRID_COL_OPTIONS);
        let cols_value: SharedString = state.grid_columns.to_string().into();
        let cols_ix = cols_options.position(&cols_value);
        let cols_select = cx.new(|cx| SelectState::new(cols_options, cols_ix, window, cx));
        let cols_select_sub = cx.subscribe(
            &cols_select,
            |this,
             _entity,
             event: &SelectEvent<SearchableVec<crate::state::app_state::ChoiceOption>>,
             cx| {
                if let SelectEvent::Confirm(Some(value)) = event {
                    this.set_grid_columns(crate::model::grid_columns_from_value(value.as_ref()), cx);
                }
            },
        );
        state.sort_select = Some(sort_select);
        state.grid_cols_select = Some(cols_select);
        state._sort_select_sub = Some(sort_select_sub);
        state._grid_cols_select_sub = Some(cols_select_sub);
        // 设置页「识别地区」下拉：全国 + 省级行政区（识别候选按地区裁剪鸟种）。
        // 值空串 = 全国（不过滤）；不卸载常驻识别器，推理前原地热更新地区掩码（<1ms）。
        let mut region_items: Vec<(&str, &str)> = vec![("", "全国")];
        region_items.extend(photo_recognize::CHINA_PROVINCES.iter().map(|p| (*p, *p)));
        let region_options = crate::state::app_state::choice_options(&region_items);
        let region_value: SharedString = state.app_config.recognition_region.clone().into();
        let region_ix = region_options.position(&region_value);
        let region_select = cx.new(|cx| {
            SelectState::new(region_options, region_ix, window, cx).searchable(true)
        });
        let region_select_sub = cx.subscribe(
            &region_select,
            move |this,
                  _entity,
                  event: &SelectEvent<SearchableVec<crate::state::app_state::ChoiceOption>>,
                  cx| {
                if let SelectEvent::Confirm(Some(value)) = event {
                    let region = value.as_ref().to_string();
                    this.app_config.recognition_region = region.clone();
                    this.save_config();
                    this.set_status_message(if region.is_empty() {
                        "识别地区已设为 全国（不过滤，即时生效）".to_string()
                    } else {
                        format!("识别地区已设为 {region}（即时生效）")
                    });
                    cx.notify();
                }
            },
        );
        state.recognition_region_select = Some(region_select);
        state._recognition_region_select_sub = Some(region_select_sub);
        // 多选筛选器（§13.3）：镜头 / 物种。候选项在扫描完成后由
        // sync_filter_option_selects 重建；选中集由 criteria 驱动，这里订阅写回。
        let lens_filter_select = cx.new(|cx| {
            ComboboxState::new(SearchableVec::new(Vec::new()), Vec::new(), window, cx)
                .multiple(true)
                .searchable(true)
        });
        let lens_sub = cx.subscribe(
            &lens_filter_select,
            |this,
             _entity,
             event: &ComboboxEvent<SearchableVec<crate::state::app_state::ChoiceOption>>,
             cx| {
                this.criteria.lens_filter = combobox_values(event);
                this.recompute_pipeline();
                cx.notify();
            },
        );
        let species_filter_select = cx.new(|cx| {
            ComboboxState::new(SearchableVec::new(Vec::new()), Vec::new(), window, cx)
                .multiple(true)
                .searchable(true)
        });
        let species_sub = cx.subscribe(
            &species_filter_select,
            |this,
             _entity,
             event: &ComboboxEvent<SearchableVec<crate::state::app_state::ChoiceOption>>,
             cx| {
                this.criteria.taxon_names = combobox_values(event);
                this.recompute_pipeline();
                cx.notify();
            },
        );
        state.lens_filter_select = Some(lens_filter_select);
        state.species_filter_select = Some(species_filter_select);
        state._lens_filter_sub = Some(lens_sub);
        state._species_filter_sub = Some(species_sub);

        // 导出弹窗输入框：目标目录 / 命名模板
        state.export_dest_input = Some(cx.new(|cx| {
            InputState::new(window, cx).placeholder("/导出目标目录（不存在时自动创建）")
        }));
        state.export_template_input = Some(cx.new(|cx| {
            InputState::new(window, cx).placeholder("{name}_{species}_{seq}（占位符见弹窗内说明）")
        }));
        // Wave 2 预接线输入框：图库检索 / 右栏关键词编辑 / 鸟种名录搜索
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("搜索文件名、鸟种、镜头或关键词 (Ctrl+F)")
        });
        let search_input_sub =
            cx.subscribe(&search_input, |this, entity, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let next = entity.read(cx).value().to_string();
                    if this.criteria.search_query != next {
                        this.criteria.search_query = next;
                        this.recompute_pipeline();
                        cx.notify();
                    }
                }
            });
        state.search_input = Some(search_input);
        state._search_input_sub = Some(search_input_sub);

        state.keyword_input = Some(cx.new(|cx| {
            InputState::new(window, cx).placeholder("添加关键词，回车确认")
        }));

        let atlas_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("搜索鸟种 / 学名")
        });
        let atlas_search_sub =
            cx.subscribe(&atlas_search_input, |_this, _entity, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            });
        state.atlas_search_input = Some(atlas_search_input);
        state._atlas_search_sub = Some(atlas_search_sub);
        // Dock 工作区：左右停靠区 + 中央主视图（建面板实体需要 window）
        state.init_dock(window, cx);
        // 识别器空闲自动卸载（#17）：常驻约 600MB，按配置的空闲阈值自动释放
        crate::state::engine_ops::start_recognizer_idle_watch(cx.entity(), cx);
        // 启动即刷新一次可移动设备列表（来源导航展示）。排到本轮 effect 之后：此刻实体
        // 还在构造中，同步 update 会 panic；检测本身只读 /proc/mounts + sysfs，很轻。
        // 这是 T7 对 left_panel 里进程内 Once 临时手法的替代（那次刷新已随之删除）。
        let drives_entity = cx.entity().clone();
        defer_entity_action(cx, drives_entity, |entity, cx| {
            refresh_removable_drives(entity, cx);
        });
        state.init_browse_watch(cx);
        state
    }

    /// 注册应用全局键位绑定（§5.6）
    pub fn register_keybindings(cx: &mut App) {
        cx.bind_keys(vec![
            // 导航与视图
            KeyBinding::new("escape", Escape, None),
            KeyBinding::new("left", Prev, Some("PhotoBrowser")),
            KeyBinding::new("right", Next, Some("PhotoBrowser")),
            KeyBinding::new("home", Home, Some("PhotoBrowser")),
            KeyBinding::new("end", End, Some("PhotoBrowser")),
            KeyBinding::new("q", PrevMember, Some("PhotoBrowser")),
            KeyBinding::new("e", NextMember, Some("PhotoBrowser")),
            KeyBinding::new("g", ToggleView, Some("PhotoBrowser")),
            KeyBinding::new("s", Slideshow, Some("PhotoBrowser")),
            KeyBinding::new("space", TogglePlay, Some("PhotoBrowser")),
            KeyBinding::new("t", Stats, Some("PhotoBrowser")),
            KeyBinding::new("m", Map, Some("PhotoBrowser")),
            KeyBinding::new("=", ZoomIn, Some("PhotoBrowser")),
            KeyBinding::new("-", ZoomOut, Some("PhotoBrowser")),
            // 评分 0–5
            KeyBinding::new("0", Rate0, Some("PhotoBrowser")),
            KeyBinding::new("1", Rate1, Some("PhotoBrowser")),
            KeyBinding::new("2", Rate2, Some("PhotoBrowser")),
            KeyBinding::new("3", Rate3, Some("PhotoBrowser")),
            KeyBinding::new("4", Rate4, Some("PhotoBrowser")),
            KeyBinding::new("5", Rate5, Some("PhotoBrowser")),
            // 色标 6–9, ctrl-6
            KeyBinding::new("6", SetColorRed, Some("PhotoBrowser")),
            KeyBinding::new("7", SetColorYellow, Some("PhotoBrowser")),
            KeyBinding::new("8", SetColorGreen, Some("PhotoBrowser")),
            KeyBinding::new("9", SetColorBlue, Some("PhotoBrowser")),
            KeyBinding::new("ctrl-6", SetColorPurple, Some("PhotoBrowser")),
            // 旗标 P, X, U
            KeyBinding::new("p", SetFlagPick, Some("PhotoBrowser")),
            KeyBinding::new("x", SetFlagReject, Some("PhotoBrowser")),
            KeyBinding::new("u", ClearFlag, Some("PhotoBrowser")),
            // 连拍选优与删除
            KeyBinding::new("k", BurstCull, Some("PhotoBrowser")),
            KeyBinding::new("delete", Delete, Some("PhotoBrowser")),
            KeyBinding::new("backspace", Delete, Some("PhotoBrowser")),
            // 识别与叠加
            KeyBinding::new("b", RecognizeSelected, Some("PhotoBrowser")),
            KeyBinding::new("ctrl-b", RecognizeAllUnrecognized, Some("PhotoBrowser")),
            KeyBinding::new("ctrl-shift-b", ReRecognizeAll, Some("PhotoBrowser")),
            KeyBinding::new("v", ToggleBbox, Some("PhotoBrowser")),
            KeyBinding::new("f", ToggleFocus, Some("PhotoBrowser")),
            KeyBinding::new("o", ToggleClipping, Some("PhotoBrowser")),
            // 预览显示人机工程：Z = 主体框放大居中（无检测框时提示并保持现状），
            // L = 熄灯模式（淡出顶栏/侧栏/状态栏，聚焦照片；再按恢复）。
            // 键位与产品干路无冲突：z 空闲（Ctrl+Z 仍是撤销），l 自对比视图删除后空闲。
            KeyBinding::new("z", CenterSubject, Some("PhotoBrowser")),
            KeyBinding::new("l", ToggleLightsOut, Some("PhotoBrowser")),
            KeyBinding::new("ctrl-f", FocusSearch, Some("PhotoBrowser")),
            KeyBinding::new("c", ToggleCompare, Some("PhotoBrowser")),
            // 调整微调：[ / ] = 0.3 EV（一档），Shift 加速到 0.9 EV（三档）——与滑杆同一步进
            KeyBinding::new("ctrl-shift-c", CopyAdjustments, Some("PhotoBrowser")),
            KeyBinding::new("ctrl-shift-v", PasteAdjustments, Some("PhotoBrowser")),
            KeyBinding::new("[", AdjustExposureDown, Some("PhotoBrowser")),
            KeyBinding::new("]", AdjustExposureUp, Some("PhotoBrowser")),
            KeyBinding::new("shift-[", AdjustExposureDownCoarse, Some("PhotoBrowser")),
            KeyBinding::new("shift-]", AdjustExposureUpCoarse, Some("PhotoBrowser")),
            // 选择与面板与系统
            KeyBinding::new("ctrl-a", SelectAll, Some("PhotoBrowser")),
            KeyBinding::new("ctrl-d", DeselectAll, Some("PhotoBrowser")),
            KeyBinding::new("ctrl-z", Undo, Some("PhotoBrowser")),
            // 剪贴板：复制当前照片 / 粘贴图片快速识图（文本框内的 Ctrl+C / Ctrl+V 由 Input 自己处理，优先于本绑定）
            KeyBinding::new("ctrl-c", CopyImage, Some("PhotoBrowser")),
            KeyBinding::new("ctrl-v", PasteQuickIdentify, Some("PhotoBrowser")),
            KeyBinding::new("ctrl-v", PasteQuickIdentify, Some("QuickIdentifyDialog")),
            KeyBinding::new("ctrl-o", QuickIdentifyPickFile, Some("QuickIdentifyDialog")),
            KeyBinding::new("v", QuickIdentifyToggleBbox, Some("QuickIdentifyDialog")),
            KeyBinding::new("=", QuickIdentifyZoomIn, Some("QuickIdentifyDialog")),
            KeyBinding::new("-", QuickIdentifyZoomOut, Some("QuickIdentifyDialog")),
            KeyBinding::new("0", QuickIdentifyZoomReset, Some("QuickIdentifyDialog")),
            KeyBinding::new("z", QuickIdentifyCenterSubject, Some("QuickIdentifyDialog")),
            KeyBinding::new("ctrl-[", ToggleLeftPanel, Some("PhotoBrowser")),
            KeyBinding::new("ctrl-]", ToggleRightPanel, Some("PhotoBrowser")),
            KeyBinding::new("f5", Rescan, Some("PhotoBrowser")),
            KeyBinding::new("ctrl-o", OpenDirectory, Some("PhotoBrowser")),
            KeyBinding::new("ctrl-shift-i", OpenImport, Some("PhotoBrowser")),
            KeyBinding::new("ctrl-enter", ImportSubmit, Some("ImportDialog")),
            KeyBinding::new("up", PrevMember, Some("ImportGrid")),
            KeyBinding::new("down", NextMember, Some("ImportGrid")),
            KeyBinding::new("home", Home, Some("ImportGrid")),
            KeyBinding::new("end", End, Some("ImportGrid")),
            KeyBinding::new("left", Prev, Some("ImportGrid")),
            KeyBinding::new("right", Next, Some("ImportGrid")),
            KeyBinding::new("shift-left", ImportSelectPrev, Some("ImportGrid")),
            KeyBinding::new("shift-right", ImportSelectNext, Some("ImportGrid")),
            KeyBinding::new("shift-up", ImportSelectUp, Some("ImportGrid")),
            KeyBinding::new("shift-down", ImportSelectDown, Some("ImportGrid")),
            KeyBinding::new("ctrl-a", SelectAll, Some("ImportGrid")),
            KeyBinding::new("ctrl-d", DeselectAll, Some("ImportGrid")),
            KeyBinding::new("ctrl-i", ImportInvertSelection, Some("ImportGrid")),
            KeyBinding::new("space", TogglePlay, Some("ImportGrid")),
            KeyBinding::new("enter", ImportTogglePreview, Some("ImportGrid")),
            KeyBinding::new("g", ImportTogglePreview, Some("ImportGrid")),
            KeyBinding::new("ctrl-e", Export, Some("PhotoBrowser")),
            // 「保存到电脑」：Ctrl+Shift+S 开始复制。任务建议的 Ctrl+Shift+C 已被
            // 「复制调整参数」（CopyAdjustments）占用，故避开；取消复制走保存面板按钮，
            // 不占键位（Esc 语义已多，不抢）。
            KeyBinding::new("ctrl-shift-s", StartCopy, Some("PhotoBrowser")),
            KeyBinding::new("ctrl-,", OpenSettings, None),
            // ── 群鸟多主体校核台（§6.6：Shift+R 进入；独立 SubjectReview 上下文，1–5 绝不触发照片评分）──
            KeyBinding::new("shift-r", OpenSubjectReview, Some("PhotoBrowser")),
            KeyBinding::new("left", ReviewPrevSubject, Some("SubjectReview")),
            KeyBinding::new("right", ReviewNextSubject, Some("SubjectReview")),
            KeyBinding::new("1", ReviewPickCandidate1, Some("SubjectReview")),
            KeyBinding::new("2", ReviewPickCandidate2, Some("SubjectReview")),
            KeyBinding::new("3", ReviewPickCandidate3, Some("SubjectReview")),
            KeyBinding::new("4", ReviewPickCandidate4, Some("SubjectReview")),
            KeyBinding::new("5", ReviewPickCandidate5, Some("SubjectReview")),
            KeyBinding::new("enter", ReviewConfirmSubject, Some("SubjectReview")),
            KeyBinding::new("delete", ReviewDeleteSubject, Some("SubjectReview")),
            KeyBinding::new("backspace", ReviewDeleteSubject, Some("SubjectReview")),
            KeyBinding::new("/", ReviewOpenCatalogSearch, Some("SubjectReview")),
            KeyBinding::new("escape", ReviewExit, Some("SubjectReview")),
            KeyBinding::new("n", ReviewNextPhoto, Some("SubjectReview")),
            KeyBinding::new("p", ReviewPrevPhoto, Some("SubjectReview")),
            KeyBinding::new("ctrl-z", Undo, Some("SubjectReview")),
            KeyBinding::new("z", CenterSubject, Some("SubjectReview")),
            KeyBinding::new("v", ToggleBbox, Some("SubjectReview")),
            // ── 裁切与拉直（对标 Lightroom：R 进入/确认，独立 CropOverlay 上下文）──
            KeyBinding::new("r", ToggleCropOverlay, Some("PhotoBrowser")),
            KeyBinding::new("r", ConfirmCrop, Some("CropOverlay")),
            KeyBinding::new("enter", ConfirmCrop, Some("CropOverlay")),
            KeyBinding::new("escape", CancelCrop, Some("CropOverlay")),
            KeyBinding::new("o", CycleCropGuide, Some("CropOverlay")),
            KeyBinding::new("shift-o", FlipCropGuideOrientation, Some("CropOverlay")),
            KeyBinding::new("x", FlipCropOrientation, Some("CropOverlay")),
            KeyBinding::new("a", ToggleCropAspectLock, Some("CropOverlay")),
            KeyBinding::new("h", CycleCropOverlayVisibility, Some("CropOverlay")),
            KeyBinding::new("l", ToggleLightsOut, Some("CropOverlay")),
            KeyBinding::new("ctrl-alt-r", ResetCrop, Some("CropOverlay")),
            KeyBinding::new("ctrl-z", Undo, Some("CropOverlay")),
            KeyBinding::new("ctrl-c", CopyImage, Some("CropOverlay")),
            KeyBinding::new("ctrl-shift-c", CopyAdjustments, Some("CropOverlay")),
            KeyBinding::new("ctrl-shift-v", PasteAdjustments, Some("CropOverlay")),
            KeyBinding::new("ctrl-e", Export, Some("CropOverlay")),
            KeyBinding::new("ctrl-[", ToggleLeftPanel, Some("CropOverlay")),
            KeyBinding::new("ctrl-]", ToggleRightPanel, Some("CropOverlay")),
            KeyBinding::new("[", AdjustExposureDown, Some("CropOverlay")),
            KeyBinding::new("]", AdjustExposureUp, Some("CropOverlay")),
            KeyBinding::new("shift-[", AdjustExposureDownCoarse, Some("CropOverlay")),
            KeyBinding::new("shift-]", AdjustExposureUpCoarse, Some("CropOverlay")),
            KeyBinding::new("left", Prev, Some("CropOverlay")),
            KeyBinding::new("right", Next, Some("CropOverlay")),
        ]);
    }
}

/// 无头冒烟入口：把 GPUI 的后端**钉在 X11**（`xvfb-run` 提供的那个显示）上。
///
/// GPUI 选后端只看环境变量（`platform::guess_compositor()`）：`WAYLAND_DISPLAY` 非空优先
/// Wayland，其次 `DISPLAY`（X11），都没有才 Headless。而 `xvfb-run` 只准备 X 显示——
/// 在 Wayland 会话里跑冒烟（`WAYLAND_DISPLAY` 是继承来的）时窗口会落到**用户真实桌面**，
/// 帧由真实合成器决定（遮挡/最小化时干脆不产帧）：渲染驱动的行为（预览母版、缩略图）
/// 就随环境时好时坏，同一份代码一会儿 13/13 一会儿 12/13。
///
/// 所以冒烟在 `gpui_kit::application()` 之前调本函数：把 `WAYLAND_DISPLAY` 置空
/// （GPUI 判空即视为未设置），强制走 Xvfb。
/// 需要真机 Wayland 目检时设 `PHOTO_SMOKE_ALLOW_WAYLAND=1` 跳过。
pub fn prepare_headless_smoke() {
    if std::env::var_os("PHOTO_SMOKE_ALLOW_WAYLAND").is_some() {
        return;
    }
    // SAFETY: 只在 main() 最开头、GPUI 启动前调用（此时进程还是单线程），
    // 之后不再有任何线程读环境变量。
    unsafe {
        std::env::set_var("WAYLAND_DISPLAY", "");
    }
}

/// 首帧后把焦点交给根视图。
///
/// GPUI 的 `Window::dispatch_action` 是「从当前焦点节点向上冒泡」：窗口里没有任何
/// 焦点节点时动作会被直接丢弃——表现就是所有按钮/快捷键失灵（日志里可能伴随
/// "window not found"。根视图 render 里已经 `track_focus`，这里等首帧元素注册完成
/// 后再聚焦它。
pub fn focus_root(view: &gpui_kit::Entity<AppState>, window: &mut Window, cx: &mut App) {
    let Some(handle) = view.read(cx).focus_handle.clone() else {
        return;
    };
    window.on_next_frame(move |window, cx| handle.focus(window, cx));
}

/// before/after 的触发键：反斜杠。GPUI 的 keystroke.key 给的是字符本身或按键名
/// （backslash），两种都认。
fn is_before_after_key(key: &str) -> bool {
    matches!(key, "\\" | "backslash")
}

impl Render for AppState {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 延迟触发的校核面板切换 / 焦点归还（无 Window 入口如信息栏点击时设置标志，这里收口）
        let just_scheduled_review = self.pending_activate_review_panel;
        if self.pending_activate_review_panel {
            self.pending_activate_review_panel = false;
            cx.defer_in(window, |this, window, cx| {
                this.activate_subject_review_panel(window, cx);
            });
        }
        // 兜底守卫：若右栏已折叠或用户通过鼠标切离「校核」Tab，即使 Dock 未触发 LayoutChanged，
        // 也在本帧同步退出 SubjectReview 键盘上下文并归还主浏览器焦点。
        if !just_scheduled_review
            && self.subject_review_focus
            && let Some(area) = self.dock_area.clone()
        {
            self.sync_review_focus_to_dock(&area, cx);
        }
        if self.pending_focus_root {
            self.pending_focus_root = false;
            if let Some(root) = self.focus_handle.clone() {
                window.on_next_frame(move |window, cx| root.focus(window, cx));
            }
        }
        self.flush_dropped_crop_images(cx);
        // 关灯模式（L 三态循环：正常 → 暗光 → 全黑）：四周壳体叠加纯黑暗房幕布，不重排布局
        let lights_out = self.lights_out;
        let dark_theme = crate::theme::is_dark(cx);
        let root_bg = if lights_out.is_active() {
            crate::theme::hex_to_hsla(crate::theme::CANVAS_BLACKOUT_BG)
        } else {
            cx.theme().background
        };
        let crop_input_focused = self.crop_mode
            && (self
                .crop_custom_w_input
                .as_ref()
                .is_some_and(|i| i.read(cx).focus_handle(cx).is_focused(window))
                || self
                    .crop_custom_h_input
                    .as_ref()
                    .is_some_and(|i| i.read(cx).focus_handle(cx).is_focused(window)));
        let root_key_context = if self.active_dialog.is_some() {
            "PhotoModal"
        } else if self.catalog_search_open {
            "SubjectReviewSearch"
        } else if crop_input_focused {
            "CropOverlayInput"
        } else if self.crop_mode {
            "CropOverlay"
        } else if self.subject_review_focus {
            "SubjectReview"
        } else {
            "PhotoBrowser"
        };
        v_flex()
            // 模态弹窗与校核搜索拥有本地键盘；校核态切到 SubjectReview 避免 1–5 触发照片评分。
            .key_context(root_key_context)
            .size_full()
            .bg(root_bg)
            .text_color(cx.theme().foreground)
            .font_family(cx.theme().font_family.clone())
            .when_some(self.focus_handle.clone(), |this, handle| {
                this.track_focus(&handle)
            })
            // 外部文件/目录拖放：快速识图弹窗打开时走识图，否则拉起导入工作区
            .on_drop::<gpui_kit::ExternalPaths>(cx.listener(
                |this, paths: &gpui_kit::ExternalPaths, window, cx| {
                    let dropped = paths.paths().to_vec();
                    if dropped.is_empty() {
                        return;
                    }
                    let entity = cx.entity().clone();
                    let in_quick_identify =
                        this.active_dialog == Some(ActiveDialog::QuickIdentify);
                    window.defer(cx, move |window, cx| {
                        if in_quick_identify {
                            crate::state::engine_ops::handle_quick_identify_drop(
                                entity, dropped, window, cx,
                            );
                        } else {
                            crate::state::engine_ops::handle_external_drop(
                                entity, dropped, window, cx,
                            );
                        }
                    });
                },
            ))
            // 右键菜单的键盘导航（§13.4）：只有菜单打开时才吃键；根视图持有焦点，
            // 菜单作为子节点不需要自己抢焦点。Esc 走下面的 Escape action（handle_escape 第 0 优先级）。
            .on_key_down(cx.listener(|this, event: &gpui_kit::KeyDownEvent, _window, cx| {
                if this.active_dialog.is_some() { return; }
                // before/after：按住反斜杠看原图（按键重复会反复投递，set_before_after 内幂等）
                if is_before_after_key(&event.keystroke.key) {
                    this.set_before_after(true, cx);
                    return;
                }
                if this.context_menu.is_none() {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "up" => {
                        this.move_context_menu_selection(-1);
                        cx.notify();
                    }
                    "down" => {
                        this.move_context_menu_selection(1);
                        cx.notify();
                    }
                    "enter" | "return" => {
                        if let Some((action, target)) = this.selected_context_menu_action() {
                            run_context_menu_action(this, action, target, cx);
                        }
                    }
                    _ => {}
                }
            }))
            // 松开反斜杠 → 回到调整后的画面。拿不到 KeyUp 时也不会卡住：切图 / 重扫
            // 都会复位 before_after_held（无 WM 的 Xvfb 下修饰键事件就不投递，这里保守兜底）。
            .on_key_up(cx.listener(|this, event: &gpui_kit::KeyUpEvent, _window, cx| {
                if is_before_after_key(&event.keystroke.key) {
                    this.set_before_after(false, cx);
                }
            }))
            // ── 键位动作绑定 ──
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                let had_dialog = this.active_dialog.is_some();
                let prev_lights_out = this.lights_out;
                let prev_review_or_search = this.subject_review_focus || this.catalog_search_open;
                let prev_custom_ratio = this.crop_custom_ratio_open;
                if !this.handle_escape() {
                    if this.selected_indices.len() > 1 {
                        if let Some(&first) = this.selected_indices.first() {
                            this.select_single(first);
                        }
                    }
                }
                this.flush_dropped_crop_images(cx);
                this.sync_crop_angle_slider(Some(window), cx);
                if this.crop_mode {
                    this.request_crop_canvas_render(false, cx);
                    if prev_custom_ratio
                        && !this.crop_custom_ratio_open
                        && let Some(focus) = this.focus_handle.clone()
                    {
                        window.on_next_frame(move |window, cx| focus.focus(window, cx));
                    }
                }
                if prev_lights_out.is_active() && !this.lights_out.is_active() {
                    this.trigger_lights_out_feedback(crate::theme::LightsOutMode::Off, cx);
                } else if prev_review_or_search
                    && this.lights_out.is_active()
                    && !this.subject_review_focus
                    && !this.catalog_search_open
                    && let Some(area) = this.dock_area.clone()
                {
                    area.update(cx, |_, cx| cx.notify());
                }
                if had_dialog && this.active_dialog.is_none() {
                    if let Some(focus) = this.focus_handle.clone() {
                        window.on_next_frame(move |window, cx| focus.focus(window, cx));
                    }
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Prev, window, cx| {
                if this.crop_mode {
                    this.confirm_crop(Some(window), cx);
                }
                match this.view_mode {
                    ViewMode::Slideshow => {
                        if !this.display_order.is_empty() {
                            if this.slideshow_pos > 0 {
                                this.slideshow_pos -= 1;
                            } else {
                                this.slideshow_pos = this.display_order.len().saturating_sub(1);
                            }
                        }
                    }
                    _ => {
                        this.navigate_stack_group(-1);
                    }
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Next, window, cx| {
                if this.crop_mode {
                    this.confirm_crop(Some(window), cx);
                }
                match this.view_mode {
                    ViewMode::Slideshow => {
                        if !this.display_order.is_empty() {
                            this.slideshow_pos =
                                (this.slideshow_pos + 1) % this.display_order.len();
                        }
                    }
                    _ => {
                        this.navigate_stack_group(1);
                    }
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Home, window, cx| {
                if this.crop_mode {
                    this.confirm_crop(Some(window), cx);
                }
                if let Some(&first) = this.display_order.first() {
                    this.select_single(first);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &End, window, cx| {
                if this.crop_mode {
                    this.confirm_crop(Some(window), cx);
                }
                if let Some(&last) = this.display_order.last() {
                    this.select_single(last);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &PrevMember, _window, cx| {
                if this.view_mode == ViewMode::Grid {
                    this.navigate_intra_stack(-1);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &NextMember, _window, cx| {
                if this.view_mode == ViewMode::Grid {
                    this.navigate_intra_stack(1);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleView, window, cx| {
                if this.crop_mode {
                    this.confirm_crop(Some(window), cx);
                }
                match this.view_mode {
                    ViewMode::Grid => {
                        if this.primary_selected_meta().is_some() {
                            this.view_mode = ViewMode::Preview;
                            this.preview_zoom = 1.0;
                            this.preview_pan = (0.0, 0.0);
                            this.preview_drag_start = None;
                        }
                    }
                    ViewMode::Preview => {
                        this.view_mode = ViewMode::Grid;
                    }
                    _ => {
                        this.view_mode = ViewMode::Grid;
                    }
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Slideshow, window, cx| {
                if this.crop_mode {
                    this.confirm_crop(Some(window), cx);
                }
                if this.view_mode == ViewMode::Slideshow {
                    this.view_mode = this.view_before_slideshow;
                } else if !this.display_order.is_empty() {
                    this.view_before_slideshow = this.view_mode;
                    let cur = this.primary_selected_index().unwrap_or(0);
                    let pos = this
                        .display_order
                        .iter()
                        .position(|&x| x == cur)
                        .unwrap_or(0);
                    this.slideshow_pos = pos;
                    this.slideshow_paused = false;
                    this.view_mode = ViewMode::Slideshow;
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &TogglePlay, _window, cx| {
                // 有模态弹窗时忽略：弹窗里按空格的本意绝不是「切到幻灯片」
                if this.active_dialog.is_some() {
                    return;
                }
                if this.view_mode == ViewMode::Slideshow {
                    this.slideshow_paused = !this.slideshow_paused;
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &Stats, window, cx| {
                if this.crop_mode {
                    this.confirm_crop(Some(window), cx);
                }
                if this.view_mode == ViewMode::Stats {
                    this.view_mode = ViewMode::Grid;
                } else {
                    this.view_mode = ViewMode::Stats;
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Map, _window, cx| {
                this.map_overlay = !this.map_overlay;
                cx.notify();
            }))
            // 缩放一步（= / −）：1:1 是哨兵值，真实倍率 1/fit —— 换算收在
            // AppState::zoom_preview_step 里，别在这里按 preview_zoom 直接乘
            .on_action(cx.listener(|this, _: &ZoomIn, _window, cx| {
                if this.view_mode == ViewMode::Preview {
                    this.zoom_preview_step(1.25);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &ZoomOut, _window, cx| {
                if this.view_mode == ViewMode::Preview {
                    this.zoom_preview_step(1.0 / 1.25);
                    cx.notify();
                }
            }))
            // ── 评分 ──
            .on_action(cx.listener(|this, _: &Rate0, _window, cx| {
                set_rating(this, Rating::None);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Rate1, _window, cx| {
                set_rating(this, Rating::One);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Rate2, _window, cx| {
                set_rating(this, Rating::Two);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Rate3, _window, cx| {
                set_rating(this, Rating::Three);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Rate4, _window, cx| {
                set_rating(this, Rating::Four);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Rate5, _window, cx| {
                set_rating(this, Rating::Five);
                cx.notify();
            }))
            // ── 色标 ──
            .on_action(cx.listener(|this, _: &SetColorRed, _window, cx| {
                set_color_label(this, ColorLabel::Red);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SetColorYellow, _window, cx| {
                set_color_label(this, ColorLabel::Yellow);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SetColorGreen, _window, cx| {
                set_color_label(this, ColorLabel::Green);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SetColorBlue, _window, cx| {
                set_color_label(this, ColorLabel::Blue);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SetColorPurple, _window, cx| {
                set_color_label(this, ColorLabel::Purple);
                cx.notify();
            }))
            // ── 旗标 ──
            .on_action(cx.listener(|this, _: &SetFlagPick, _window, cx| {
                set_flag(this, Some(Flag::Pick));
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SetFlagReject, _window, cx| {
                set_flag(this, Some(Flag::Reject));
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ClearFlag, _window, cx| {
                set_flag(this, None);
                cx.notify();
            }))
            // ── 连拍选优与删除 ──
            .on_action(cx.listener(|this, _: &BurstCull, _window, cx| {
                if this.try_open_dialog(ActiveDialog::BurstConfirm) {
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &Delete, _window, cx| {
                // 与批量删除同一套口径：先确认再进回收站（§13：以前 Delete 键无确认直接删）
                if this.mark_indices().is_empty() {
                    return;
                }
                if this.try_open_dialog(ActiveDialog::DeleteConfirm) {
                    cx.notify();
                }
            }))
            // ── 识别 ──
            .on_action(cx.listener(|_this, _: &RecognizeSelected, _window, cx| {
                let entity = cx.entity().clone();
                defer_entity_action(cx, entity, |entity, cx| {
                    start_recognition(entity, false, false, cx);
                });
            }))
            .on_action(
                cx.listener(|_this, _: &RecognizeAllUnrecognized, _window, cx| {
                    let entity = cx.entity().clone();
                    defer_entity_action(cx, entity, |entity, cx| {
                        start_recognition(entity, true, false, cx);
                    });
                }),
            )
            .on_action(cx.listener(|_this, _: &ReRecognizeAll, _window, cx| {
                let entity = cx.entity().clone();
                defer_entity_action(cx, entity, |entity, cx| {
                    start_recognition(entity, false, true, cx);
                });
            }))
            // ── 叠加与面板 ──
            .on_action(cx.listener(|this, _: &ToggleBbox, _window, cx| {
                this.show_bbox = !this.show_bbox;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleFocus, _window, cx| {
                this.show_focus = !this.show_focus;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &CopyAdjustments, _window, cx| {
                this.copy_adjustments();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &PasteAdjustments, window, cx| {
                this.paste_adjustments(window, cx);
            }))
            .on_action(cx.listener(|this, _: &AdjustExposureDown, window, cx| {
                this.nudge_adjust(AdjustField::Exposure, -0.3, window, cx);
            }))
            .on_action(cx.listener(|this, _: &AdjustExposureUp, window, cx| {
                this.nudge_adjust(AdjustField::Exposure, 0.3, window, cx);
            }))
            .on_action(cx.listener(|this, _: &AdjustExposureDownCoarse, window, cx| {
                this.nudge_adjust(AdjustField::Exposure, -0.9, window, cx);
            }))
            .on_action(cx.listener(|this, _: &AdjustExposureUpCoarse, window, cx| {
                this.nudge_adjust(AdjustField::Exposure, 0.9, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleClipping, _window, cx| {
                this.show_clipping = !this.show_clipping;
                if this.show_clipping {
                    // 打开：掩码要按当前参数重新烘焙一次（中性参数也要——request 的判据里带了它）
                    this.refresh_adjust_preview(cx);
                } else {
                    // 关闭：立刻撤掉叠加层，不必等下一次渲染
                    this.preview_clip_mask = None;
                }
                cx.notify();
            }))
            // Z：主体框放大居中（网格态先切到单图；无检测框/无尺寸时只提示，不动画面）
            .on_action(cx.listener(|this, _: &CenterSubject, _window, cx| {
                this.center_on_subject(cx);
            }))
            // L：关灯模式三态循环（正常 → 暗光 → 全黑关灯 → 正常，零布局重排）
            .on_action(cx.listener(|this, _: &ToggleLightsOut, _window, cx| {
                this.cycle_lights_out(cx);
            }))
            // Ctrl+F：聚焦检索框（名录态聚焦名录搜索，否则聚焦图库检索）
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                if this.crop_mode {
                    this.confirm_crop(Some(window), cx);
                }
                let target = if this.view_mode == ViewMode::Stats {
                    this.atlas_search_input.clone()
                } else {
                    if this.view_mode != ViewMode::Grid {
                        this.view_mode = ViewMode::Grid;
                    }
                    this.search_input.clone()
                };
                if let Some(input) = target {
                    input.update(cx, |s, cx| s.focus(window, cx));
                }
                cx.notify();
            }))
            // C：双图并排对比模式开关
            .on_action(cx.listener(|this, _: &ToggleCompare, _window, cx| {
                this.toggle_compare_mode(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleRegionSelect, window, cx| {
                // 框选模式：关时彻底清掉拖拽/已画框并作废在途框选识别；开时保留并确保根视图持焦以响应 Esc
                if this.region_select {
                    this.exit_region_mode();
                } else {
                    this.region_select = true;
                    this.region_drag_start = None;
                }
                if let Some(focus) = this.focus_handle.clone() {
                    window.on_next_frame(move |window, cx| focus.focus(window, cx));
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleLeftPanel, window, cx| {
                this.toggle_dock(DockPlacement::Left, window, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleRightPanel, window, cx| {
                this.toggle_dock(DockPlacement::Right, window, cx);
                cx.notify();
            }))
            // ── 选择与系统 ──
            .on_action(cx.listener(|this, _: &SelectAll, _window, cx| {
                this.select_all();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &DeselectAll, _window, cx| {
                this.deselect_all();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Rescan, _window, cx| {
                if let Some(dir) = this.current_dir.clone() {
                    // 递归与否跟**当前视图的扫描模式**走（start_scan 记录）：以前这里硬编码
                    // false，用户报「刷新后列表不对」；改成读配置后又漏了另一半——显式递归
                    // 打开的视图（如顶层无照片时的自愈），读配置（默认单层）会把列表刷空。
                    let recursive = this.scan_recursive;
                    let entity = cx.entity().clone();
                    defer_entity_action(cx, entity, move |entity, cx| {
                        start_scan(entity, dir, recursive, cx);
                    });
                }
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                if this.active_dialog == Some(ActiveDialog::Import) {
                    return;
                }
                this.sync_accent_input(window, cx);
                this.sync_font_input(window, cx);
                this.sync_font_select(window, cx);
                if this.try_open_dialog(ActiveDialog::Settings) {
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &Export, window, cx| {
                this.open_export_dialog(window, cx);
            }))
            // ── 保存到电脑（方案 C，T7）──
            .on_action(cx.listener(|_this, _: &StartCopy, _window, cx| {
                // 与识别 / 扫描同一套纪律：动作在 AppState 的监听器里跑，同步调
                // engine_ops::start_copy 会撞上「实体正在被更新」，排到 effect 之后。
                let entity = cx.entity().clone();
                defer_entity_action(cx, entity, |entity, cx| {
                    start_copy(entity, cx);
                });
            }))
            .on_action(cx.listener(|_this, _: &CancelCopy, _window, cx| {
                let entity = cx.entity().clone();
                defer_entity_action(cx, entity, |entity, cx| {
                    cancel_copy(entity, cx);
                });
            }))
            .on_action(cx.listener(|_this, _: &RefreshRemovableDrives, _window, cx| {
                let entity = cx.entity().clone();
                defer_entity_action(cx, entity, |entity, cx| {
                    refresh_removable_drives(entity.clone(), cx);
                    if let Some(session) = entity.read(cx).import_session.clone() {
                        session.update(cx, |s, cx| s.refresh_devices(cx));
                    }
                });
            }))
            .on_action(cx.listener(|this, _: &ToggleThemeMode, window, cx| {
                this.toggle_theme(Some(window), cx);
                cx.notify();
            }))
            // ── 群鸟多主体校核台动作分发（§6.3 / §6.5 / §6.6）──
            .on_action(cx.listener(|this, _: &OpenSubjectReview, window, cx| {
                this.open_subject_review_in_window(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ReviewPrevSubject, _window, cx| {
                this.step_review_subject(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &ReviewNextSubject, _window, cx| {
                this.step_review_subject(1, cx);
            }))
            .on_action(cx.listener(|this, _: &ReviewPickCandidate1, _window, cx| {
                if let Some(idx) = this.selected_subject_index {
                    crate::state::review_ops::pick_subject_candidate(this, idx, 0, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ReviewPickCandidate2, _window, cx| {
                if let Some(idx) = this.selected_subject_index {
                    crate::state::review_ops::pick_subject_candidate(this, idx, 1, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ReviewPickCandidate3, _window, cx| {
                if let Some(idx) = this.selected_subject_index {
                    crate::state::review_ops::pick_subject_candidate(this, idx, 2, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ReviewPickCandidate4, _window, cx| {
                if let Some(idx) = this.selected_subject_index {
                    crate::state::review_ops::pick_subject_candidate(this, idx, 3, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ReviewPickCandidate5, _window, cx| {
                if let Some(idx) = this.selected_subject_index {
                    crate::state::review_ops::pick_subject_candidate(this, idx, 4, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ReviewConfirmSubject, _window, cx| {
                if let Some(idx) = this.selected_subject_index {
                    crate::state::review_ops::confirm_subject(this, idx, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ReviewDeleteSubject, _window, cx| {
                if let Some(idx) = this.selected_subject_index {
                    if this.subject_delete_confirm == Some(idx) {
                        crate::state::review_ops::delete_subject(this, idx, cx);
                    } else {
                        this.subject_delete_confirm = Some(idx);
                        this.set_status_message("再按一次 Delete 确认删除当前主体（Esc 取消）");
                        cx.notify();
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &ReviewOpenCatalogSearch, window, cx| {
                this.open_catalog_search(Some(window), cx);
            }))
            .on_action(cx.listener(|this, _: &ReviewExit, window, cx| {
                this.exit_subject_review(Some(window), cx);
            }))
            .on_action(cx.listener(|this, _: &ReviewNextPhoto, _window, cx| {
                this.step_review_photo(1, cx);
            }))
            .on_action(cx.listener(|this, _: &ReviewPrevPhoto, _window, cx| {
                this.step_review_photo(-1, cx);
            }))
            // ── 裁切与拉直动作分发（R 进入，CropOverlay 上下文处理确认/取消/参考线/比例/旋转）──
            .on_action(cx.listener(|this, _: &ToggleCropOverlay, window, cx| {
                if this.crop_mode {
                    this.confirm_crop(Some(window), cx);
                } else {
                    this.enter_crop_mode(Some(window), cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ConfirmCrop, window, cx| {
                this.confirm_crop(Some(window), cx);
            }))
            .on_action(cx.listener(|this, _: &CancelCrop, window, cx| {
                let prev_custom_ratio = this.crop_custom_ratio_open;
                if this.handle_escape() {
                    this.flush_dropped_crop_images(cx);
                    this.sync_crop_angle_slider(Some(window), cx);
                    if this.crop_mode {
                        this.request_crop_canvas_render(false, cx);
                        if prev_custom_ratio
                            && !this.crop_custom_ratio_open
                            && let Some(focus) = this.focus_handle.clone()
                        {
                            window.on_next_frame(move |window, cx| focus.focus(window, cx));
                        }
                    }
                } else {
                    this.cancel_crop(Some(window), cx);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ResetCrop, window, cx| {
                this.reset_crop(Some(window), cx);
            }))
            .on_action(cx.listener(|this, _: &CycleCropGuide, _window, cx| {
                this.crop_guide = this.crop_guide.next();
                this.set_status_message(format!("构图参考线：{}", this.crop_guide.label()));
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &FlipCropGuideOrientation, _window, cx| {
                this.crop_guide_orientation = (this.crop_guide_orientation + 1) % 4;
                if this.crop_guide.supports_orientation() {
                    this.set_status_message("已切换参考线方向");
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &FlipCropOrientation, window, cx| {
                let (ow, oh) = this.primary_original_dims();
                let cur = if this.crop_mode {
                    this.crop_draft
                } else {
                    this.adjust.crop
                };
                let next = photo_engine::crop::flip_crop_orientation(&cur, ow, oh);
                this.crop_rotate_base = None;
                this.apply_crop_edit(next, false, true, Some(window), cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleCropAspectLock, window, cx| {
                let (ow, oh) = this.primary_original_dims();
                let mut cur = if this.crop_mode {
                    this.crop_draft
                } else {
                    this.adjust.crop
                };
                let new_lock = !cur.aspect_locked;
                cur.aspect_locked = new_lock;
                if new_lock && cur.aspect_ratio.is_none() {
                    let (d_ow, d_oh) = cur.oriented_dimensions(ow, oh);
                    let orig_r = (d_ow as f32 / d_oh.max(1) as f32).max(1e-4);
                    let box_r = ((cur.right - cur.left) * d_ow as f32
                        / ((cur.bottom - cur.top) * d_oh as f32).max(1e-4))
                    .max(1e-4);
                    if (box_r - orig_r).abs() > 2e-3 {
                        cur.aspect_ratio = Some(box_r);
                    }
                }
                this.apply_crop_edit(cur, false, false, Some(window), cx);
                this.set_status_message(if new_lock {
                    "比例已锁定 (A)"
                } else {
                    "已切为自由比例 (A)"
                });
            }))
            .on_action(cx.listener(|this, _: &CycleCropOverlayVisibility, _window, cx| {
                this.crop_guide_visibility = this.crop_guide_visibility.next();
                this.set_status_message(format!("参考线显隐：{}", this.crop_guide_visibility.label()));
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleCropStraighten, _window, cx| {
                this.crop_straighten_tool = !this.crop_straighten_tool;
                this.set_status_message(if this.crop_straighten_tool {
                    "拉直尺已启用：沿地平线或垂直参考线拖拽"
                } else {
                    "已关闭拉直尺"
                });
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Rotate90Cw, window, cx| {
                let cur = if this.crop_mode {
                    this.crop_draft
                } else {
                    this.adjust.crop
                };
                let next = photo_engine::crop::apply_quarter_turn(&cur, 1);
                this.crop_rotate_base = None;
                this.apply_crop_edit(next, false, true, Some(window), cx);
            }))
            .on_action(cx.listener(|this, _: &Rotate90Ccw, window, cx| {
                let cur = if this.crop_mode {
                    this.crop_draft
                } else {
                    this.adjust.crop
                };
                let next = photo_engine::crop::apply_quarter_turn(&cur, -1);
                this.crop_rotate_base = None;
                this.apply_crop_edit(next, false, true, Some(window), cx);
            }))
            .on_action(cx.listener(|this, _: &FlipHorizontal, window, cx| {
                let cur = if this.crop_mode {
                    this.crop_draft
                } else {
                    this.adjust.crop
                };
                let next = photo_engine::crop::apply_flip_h(&cur);
                this.crop_rotate_base = None;
                this.apply_crop_edit(next, false, true, Some(window), cx);
            }))
            .on_action(cx.listener(|this, _: &FlipVertical, window, cx| {
                let cur = if this.crop_mode {
                    this.crop_draft
                } else {
                    this.adjust.crop
                };
                let next = photo_engine::crop::apply_flip_v(&cur);
                this.crop_rotate_base = None;
                this.apply_crop_edit(next, false, true, Some(window), cx);
            }))
            .on_action(cx.listener(|this, _: &Undo, window, cx| {
                // 裁切编辑态内若存在未确认草稿改动，Ctrl+Z 优先还原本次裁切草稿而不误撤历史 op
                if this.crop_mode && this.crop_draft != this.crop_session_origin {
                    this.crop_draft = this.crop_session_origin;
                    this.crop_rotate_base = None;
                    this.crop_drag = crate::model::crop::CropDragState::None;
                    this.sync_crop_angle_slider(Some(window), cx);
                    this.request_crop_canvas_render(false, cx);
                    this.set_status_message("已还原本次裁切修改");
                    cx.notify();
                    return;
                }
                // 带 folder_db：调整参数 / 识别校核类 op 要写回库（文件类 op 不用库，行为不变）
                let outcomes = this.undo_last_op();
                if !outcomes.is_empty() {
                    let success = outcomes.iter().filter(|o| o.result.is_ok()).count();
                    let failed = outcomes.len() - success;
                    let from_trash = outcomes
                        .iter()
                        .any(|o| matches!(o.op, photo_engine::undo::UndoOp::Trash { .. }));
                    let all_recognition = outcomes
                        .iter()
                        .all(|o| matches!(o.op, photo_engine::undo::UndoOp::Recognition { .. }));
                    let all_adjust = outcomes
                        .iter()
                        .all(|o| matches!(o.op, photo_engine::undo::UndoOp::Adjust { .. }));
                    let rec_refreshed = if all_recognition {
                        crate::state::review_ops::refresh_recognition_after_undo(this, &outcomes, cx)
                    } else {
                        0
                    };
                    if all_adjust {
                        this.refresh_after_adjust_undo(&outcomes, Some(window), cx);
                    }
                    let msg = if failed == 0 {
                        if from_trash {
                            format!("已从回收站恢复 {success} 项")
                        } else if all_recognition && rec_refreshed > 0 {
                            format!("已撤销识别校核 {rec_refreshed} 项")
                        } else if all_adjust {
                            format!("已撤销调整参数 {success} 项")
                        } else {
                            format!("撤销完成：{success} 项")
                        }
                    } else {
                        // 逐条原因只报第一条：状态栏只有一行，全部原因在日志里
                        let reason = outcomes
                            .iter()
                            .find_map(|o| match &o.result {
                                Err(e) => Some(e.to_string()),
                                Ok(()) => None,
                            })
                            .unwrap_or_default();
                        tracing::warn!("撤销部分失败: {reason}");
                        format!("撤销：成功 {success} 项、失败/跳过 {failed} 项（{reason}）")
                    };
                    this.set_status_message(msg);
                    if !all_recognition
                        && !all_adjust
                        && let Some(dir) = this.current_dir.clone()
                    {
                        // 撤销后的重扫同样保持当前视图模式（撤销可能恢复的是子目录里的照片）
                        let recursive = this.scan_recursive;
                        let entity = cx.entity().clone();
                        defer_entity_action(cx, entity, move |entity, cx| {
                            start_scan(entity, dir, recursive, cx);
                        });
                    }
                } else {
                    this.set_status_message("没有可撤销的批量操作");
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &CopyImage, _window, cx| {
                this.copy_current_image_to_clipboard(cx);
            }))
            .on_action(cx.listener(|_this, _: &OpenImport, window, cx| {
                let entity = cx.entity();
                window.defer(cx, move |window, cx| crate::state::engine_ops::open_import(entity, window, cx));
            }))
            .on_action(cx.listener(|_this, _: &OpenQuickIdentify, window, cx| {
                let entity = cx.entity();
                window.defer(cx, move |window, cx| {
                    crate::state::engine_ops::open_quick_identify(entity, window, cx);
                });
            }))
            .on_action(cx.listener(|_this, _: &PasteQuickIdentify, window, cx| {
                let entity = cx.entity();
                window.defer(cx, move |window, cx| {
                    crate::state::engine_ops::paste_quick_identify(entity, window, cx, true);
                });
            }))
            .on_action(cx.listener(|_this, _: &OpenDirectory, window, cx| {
                // 目录对话框统一走 folder_picker：Linux 上 rfd 的 portal 后端在 GPUI
                // executor 上会**静默卡死**（请求根本到不了 portal，也不走 rfd 自带的兜底），
                // 表现就是「打开目录」点了没反应——详见 folder_picker 模块文档。
                crate::state::folder_picker::pick_folder_async(
                    window,
                    cx,
                    |entity, _window, cx, path| {
                        let recursive = entity.read(cx).app_config.include_subdirectories;
                        start_scan(entity, path, recursive, cx);
                    },
                );
            }))
            // ── 1. 自绘标题栏（36px）：仅当窗口是客户端装饰时。
            // 系统已经画了标题栏（服务端装饰）就不要再画一条，避免两条标题栏。
            .when(
                matches!(window.window_decorations(), Decorations::Client { .. }),
                |this| {
                    this.child(crate::theme::lights_out_chrome(
                        "lights-out-scrim-titlebar",
                        render_title_bar(self, window, cx),
                        lights_out,
                        false,
                        dark_theme,
                    ))
                },
            )
            // ── 2. 统一工作区顶栏 Header (40px) ──
            // 「显示」浮层打开时自动揭幕顶栏，避免点开设置时顶栏瞬间变黑
            .child(crate::theme::lights_out_chrome(
                "lights-out-scrim-header",
                render_header(self, window, cx),
                lights_out,
                self.viewing_popover_open,
                dark_theme,
            ))
            // ── 3. 主体工作区（三栏 Dock：左停靠区 + 中央主视图 + 右停靠区） ──
            .child(
                h_flex()
                    .w_full()
                    .flex_1()
                    .overflow_hidden()
                    // Dock 工作区：左停靠区（文件树/批量操作）+ 中央主视图 + 右停靠区（信息/调整/校核/保存）
                    // 边缘可拖宽、Ctrl+[ / Ctrl+] 折叠显隐，宽度持久化到配置
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .overflow_hidden()
                            .when_some(self.dock_area.clone(), |this, area| this.child(area)),
                    ),
            )
            // ── 4. 底部状态栏 (24px) ──
            .child(crate::theme::lights_out_chrome(
                "lights-out-scrim-status",
                render_status_bar(self, window, cx),
                lights_out,
                false,
                dark_theme,
            ))
            // ── 5. 活动弹窗遮罩 ──
            .when_some(self.active_dialog.clone(), |this, dialog| {
                this.child(match dialog {
                    ActiveDialog::Import => {
                        if let Some(session) = self.import_session.clone() {
                            session.into_any_element()
                        } else {
                            div().into_any_element()
                        }
                    }
                    ActiveDialog::QuickIdentify => {
                        if let Some(session) = self.quick_identify_session.clone() {
                            session.into_any_element()
                        } else {
                            div().into_any_element()
                        }
                    }
                    ActiveDialog::Settings => {
                        render_settings_dialog(self, window, cx).into_any_element()
                    }
                    ActiveDialog::Export => {
                        render_export_dialog(self, window, cx).into_any_element()
                    }
                    ActiveDialog::Duplicates => {
                        render_duplicates_dialog(self, window, cx).into_any_element()
                    }
                    ActiveDialog::BurstConfirm => {
                        render_burst_confirm_dialog(self, window, cx).into_any_element()
                    }
                    ActiveDialog::BatchConfirm(op) => {
                        render_batch_confirm_dialog(self, op, window, cx).into_any_element()
                    }
                    ActiveDialog::DeleteConfirm => {
                        render_delete_confirm_dialog(self, window, cx).into_any_element()
                    }
                    ActiveDialog::Rename => {
                        render_rename_dialog(self, window, cx).into_any_element()
                    }
                })
            })
            // ── 6. 照片右键菜单（§13.4：键盘导航 + 最大高度滚动；画在弹窗之上）──
            .when_some(self.context_menu.clone(), |this, menu| {
                this.child(render_photo_context_menu(self, &menu, window, cx))
            })
    }
}
