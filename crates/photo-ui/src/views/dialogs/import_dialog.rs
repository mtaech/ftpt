//! 三栏极简暗房导入工作区（对应手册 §9.10 与 §10.3）。
//!
//! 布局遵循「源 → 筛 → 选 → 目标 → 执行」五步闭环：
//! - 顶栏（44px）：标题 + 来源状态标签 + Linear 分段模式切换（复制 / 移动 / 添加）+ 唯一关闭按钮
//! - 左栏（220px）：选择目录 + 刷新设备 + 包含子目录 + 设备 / 收藏 / 当前目录 / 最近（左对齐行）
//! - 中央暗房画布：单行筛选与视图工具条 + 可选日期分桶条 + 无框暗房缩略图网格 / 精确适配单张预览 + 底选择条
//! - 右栏（292px）：目标目录 + 最近目标 + 磁盘空间条 + 目录组织规则 + 命名模板与完整目标路径预览 + 选项 + 计划摘要 / 结果卡
//! - 底部固定区：执行中实时进度条带 / 移动确认条 + 单行等宽统计与单槽提示 Footer

use std::path::PathBuf;

use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName as SharedIconName;
use gpui_kit::base::ElementExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, FocusTrapElement as _, Icon, IconName, Sizable as _,
    StyledExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::Input,
    progress::Progress,
    scroll::{Scrollbar, ScrollbarHandle as _},
    v_flex,
};
use gpui_kit::{
    AnyElement, ClickEvent, Context, Hsla, IntoElement, Render, Role, SharedString, Window, div,
    img, prelude::*, px, uniform_list,
};
use photo_engine::ingest::ImportMode;

use crate::actions::*;
use crate::state::import_session::{
    ALL_SUBDIR_RULES, FormatFilter, ImportCompletionSummary, ImportPhase, ImportProgressView,
    ImportSession, NoticeTone, format_bytes, subdir_rule_key, subdir_rule_label,
};
use crate::theme::{BORDER_WIDTH, semantic_colors};
use crate::views::scroll_area::scroll_area_v;

/// 网格每行水平内边距与列间距（与 `import_thumbnail_edge` 同源，修改一处必须同步）。
const GRID_PAD_X: f32 = 12.0;
const GRID_GAP: f32 = 10.0;
/// 网格行底间距（等高约束：所有行保持一致）。
const GRID_ROW_GAP: f32 = 10.0;
/// 无框片格透明页脚固定高度（单行截断文件名 + 等宽体积，绝不换行撑破 `uniform_list`）。
const TILE_FOOTER_H: f32 = 26.0;

/// 将自然尺寸 `size` 等比适配进矩形视口 `viewport`，保证两边均不超出且至少一边贴满。
///
/// GPUI 的 `img()` 会在 `request_layout` 按原图比例撑开容器导致裁切；
/// 显式给出与原图同比例的 `.w(px(fit_w)).h(px(fit_h))` 即可彻底规避。
pub(crate) fn fit_in_rect(viewport: (f32, f32), size: (u32, u32)) -> (f32, f32) {
    let vw = viewport.0;
    let vh = viewport.1;
    if vw <= 0.0 || vh <= 0.0 {
        return (1.0, 1.0);
    }
    let width = size.0.max(1) as f32;
    let height = size.1.max(1) as f32;
    let scale = (vw / width).min(vh / height);
    (width * scale, height * scale)
}

/// 将图片等比适配进 `edge × edge` 正方形缩略图框。
fn fit_thumbnail(edge: f32, size: (u32, u32)) -> (f32, f32) {
    fit_in_rect((edge, edge), size)
}

/// 根据网格列表可用视口宽度与列数，算出每个无框正方形缩略图框的精确像素边长。
fn import_thumbnail_edge(viewport: f32, columns: usize) -> f32 {
    let cols = columns.clamp(2, 6) as f32;
    let usable = viewport - GRID_PAD_X * 2.0 - (cols - 1.0) * GRID_GAP;
    if usable <= 0.0 {
        return 1.0;
    }
    (usable / cols).floor().max(1.0)
}

fn format_speed(bps: f64) -> Option<String> {
    if !bps.is_finite() || bps < 1024.0 {
        return None;
    }
    Some(format!("{}/s", format_bytes(bps as u64)))
}

fn format_eta(eta_secs: Option<u64>) -> Option<String> {
    let secs = eta_secs?;
    if secs < 60 {
        Some(format!("剩余约 {secs} 秒"))
    } else if secs < 3600 {
        Some(format!("剩余约 {} 分 {:02} 秒", secs / 60, secs % 60))
    } else {
        Some(format!("剩余约 {} 时 {:02} 分", secs / 3600, (secs % 3600) / 60))
    }
}

fn format_short_path_tail(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn parent_dir_name(path: &std::path::Path) -> String {
    path.parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

impl Render for ImportSession {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.flush_pending_inputs(window, cx);
        let compact = f32::from(window.viewport_size().width) < 1480.0;
        let theme = cx.theme();
        let sidebar_bg = theme.sidebar;
        let border = theme.border;
        let radius_lg = theme.radius_lg;
        let overlay = theme.overlay;

        div()
            .id("import-modal-overlay")
            .test_support()
            .occlude()
            .absolute()
            .inset_0()
            .p_4()
            .bg(overlay)
            .flex()
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .id("import-workspace")
                    .role(Role::Dialog)
                    .aria_label("导入照片")
                    .test_support()
                    .size_full()
                    .min_h_0()
                    .bg(sidebar_bg)
                    .border(BORDER_WIDTH)
                    .border_color(border)
                    .rounded(radius_lg)
                    .shadow(crate::theme::overlay_shadow())
                    .overflow_hidden()
                    .key_context("ImportDialog")
                    .focus_trap("import-workspace", &self.dialog_focus)
                    .track_focus(&self.dialog_focus)
                    .on_action(cx.listener(|s, _: &Escape, window, cx| {
                        s.handle_escape(window, cx);
                    }))
                    .on_action(cx.listener(
                        |s, _: &gpui_kit::component::input::Escape, window, cx| {
                            s.handle_escape(window, cx);
                        },
                    ))
                    .on_action(cx.listener(|s, _: &ImportSubmit, window, cx| {
                        s.submit(window, cx);
                    }))
                    .child(self.render_header(cx))
                    .child(
                        h_flex()
                            .items_stretch()
                            .w_full()
                            .flex_1()
                            .min_h_0()
                            .child(self.render_sources(compact, cx))
                            .child(self.render_photos(window, cx))
                            .child(self.render_options(compact, cx)),
                    )
                    .child(self.render_bottom_dock(cx)),
            )
    }
}

impl ImportSession {
    // ── 1. 顶栏（44px）：标题 + 来源标 + Linear 分段模式 + 唯一关闭按钮 ──

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let blocked = self.is_blocked();
        let busy = self.is_busy();
        let sem = semantic_colors(cx);
        let theme = cx.theme();
        let border = theme.border;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let popover = theme.popover;
        let tab_bar = theme.tab_bar;
        let radius = theme.radius;

        let source_name = self.source.as_deref().map(format_short_path_tail);

        h_flex()
            .w_full()
            .h(px(44.))
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .px_4()
            .gap_3()
            .bg(theme.sidebar)
            .border_b(BORDER_WIDTH)
            .border_color(border)
            // 左：标题与来源属性标签
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(15.))
                            .font_semibold()
                            .text_color(fg)
                            .child("导入照片"),
                    )
                    .when(self.source_is_removable, |el| {
                        el.child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1()
                                .px_1p5()
                                .py_0p5()
                                .rounded(radius)
                                .bg(sem.verified.opacity(0.12))
                                .border(BORDER_WIDTH)
                                .border_color(sem.verified.opacity(0.36))
                                .child(div().size(px(6.)).rounded_full().bg(sem.verified))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_medium()
                                        .text_color(sem.verified)
                                        .child("存储卡"),
                                ),
                        )
                    })
                    .when(self.source_read_only, |el| {
                        el.child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1()
                                .px_1p5()
                                .py_0p5()
                                .rounded(radius)
                                .bg(sem.review.opacity(0.14))
                                .border(BORDER_WIDTH)
                                .border_color(sem.review.opacity(0.4))
                                .child(
                                    Icon::new(SharedIconName::ShieldCheck)
                                        .size(px(12.))
                                        .text_color(sem.review),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_medium()
                                        .text_color(sem.review)
                                        .child("只读卡保护"),
                                ),
                        )
                    })
                    .when_some(source_name, |el, name| {
                        el.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(muted)
                                .child(name),
                        )
                    }),
            )
            // 中：模式分段控制器（复制 / 移动 / 添加）+ 只读卡行内禁用原因
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_2()
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .p(px(2.))
                            .gap(px(2.))
                            .rounded(radius)
                            .bg(tab_bar)
                            .border(BORDER_WIDTH)
                            .border_color(border)
                            .children(
                                [ImportMode::Copy, ImportMode::Move, ImportMode::Add]
                                    .into_iter()
                                    .map(|mode| {
                                        let active = self.mode == mode;
                                        let disabled = blocked
                                            || (mode == ImportMode::Move && self.source_read_only);
                                        let tip = match mode {
                                            ImportMode::Copy => "复制到目标目录，源照片保持不变",
                                            ImportMode::Move if self.source_read_only => {
                                                "来源介质为只读保护，无法移动"
                                            }
                                            ImportMode::Move => {
                                                "移动到目标目录，成功后移除源照片（需确认）"
                                            }
                                            ImportMode::Add => "直接浏览来源目录，不搬动任何文件",
                                        };
                                        let seg_id =
                                            SharedString::from(format!("import-mode-{mode:?}"));
                                        div()
                                            .id(seg_id)
                                            .test_support()
                                            .px_3()
                                            .py_1()
                                            .rounded(px(3.))
                                            .text_xs()
                                            .tooltip(move |window, cx| {
                                                Tooltip::new(tip).build(window, cx)
                                            })
                                            .when(active, |d| {
                                                d.bg(popover)
                                                    .text_color(fg)
                                                    .font_medium()
                                                    .border(BORDER_WIDTH)
                                                    .border_color(border)
                                            })
                                            .when(!active, |d| {
                                                d.border(BORDER_WIDTH)
                                                    .border_color(gpui_kit::rgba(0x0000_0000))
                                                    .text_color(muted)
                                            })
                                            .when(disabled, |d| d.opacity(0.45))
                                            .when(!disabled, |d| {
                                                d.cursor_pointer()
                                                    .when(!active, |d| {
                                                        d.hover(move |s| s.text_color(fg))
                                                    })
                                                    .on_click(cx.listener(
                                                        move |s, _, window, cx| {
                                                            s.set_mode(mode, cx);
                                                            s.focus_grid(window, cx);
                                                        },
                                                    ))
                                            })
                                            .child(mode.label())
                                    }),
                            ),
                    )
                    .when(self.source_read_only, |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(muted)
                                .child("只读卡不可移动"),
                        )
                    }),
            )
            // 右：唯一关闭图标按钮
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .justify_end()
                    .items_center()
                    .child(
                        Button::new("import-close")
                            .ghost()
                            .small()
                            .icon(SharedIconName::Close)
                            .disabled(busy)
                            .tooltip(if busy {
                                "导入进行中，请先停止导入"
                            } else {
                                "关闭 (Esc)"
                            })
                            .on_click(cx.listener(|s, _, window, cx| s.close(window, cx))),
                    ),
            )
            .into_any_element()
    }

    // ── 2. 左侧来源栏（220px / 窄屏 200px，全左对齐行，零左彩条） ──

    fn render_sources(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let blocked = self.is_blocked();
        let theme = cx.theme();
        let sidebar_bg = theme.sidebar;
        let border = theme.border;
        let muted = theme.muted_foreground;
        let fg = theme.foreground;
        let mono = theme.mono_font_family.clone();
        let radius = theme.radius;
        let tab_bar = theme.tab_bar;
        let left_w = if compact { px(200.) } else { px(220.) };

        let mut content = v_flex()
            .w_full()
            .gap_2p5()
            .p_3()
            // 顶部：来源标题 + 刷新设备 + 选择文件夹 + 包含子目录
            .child(
                v_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(muted)
                                    .child("照片来源"),
                            )
                            .child(
                                Button::new("import-refresh-devices")
                                    .xsmall()
                                    .ghost()
                                    .icon(SharedIconName::RefreshCw)
                                    .tooltip("刷新可移动设备列表")
                                    .disabled(blocked)
                                    .on_click(cx.listener(|s, _, window, cx| {
                                        s.refresh_devices(cx);
                                        s.focus_grid(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        Button::new("import-pick-source")
                            .small()
                            .secondary()
                            .w_full()
                            .icon(SharedIconName::FolderOpen)
                            .label("选择文件夹…")
                            .disabled(blocked)
                            .on_click(cx.listener(|s, _, _, cx| s.pick_source_folder(cx))),
                    )
                    .child(
                        Checkbox::new("import-recursive")
                            .label("包含子目录")
                            .checked(self.recursive)
                            .disabled(blocked)
                            .on_click(cx.listener(|s, value, window, cx| {
                                s.set_recursive(*value, window, cx);
                                s.focus_grid(window, cx);
                            })),
                    ),
            );

        // 分区 1：设备（存储卡 / 读卡器）
        {
            let mut sec = crate::theme::section(cx)
                .gap_1()
                .child(div().text_xs().font_semibold().text_color(muted).child("设备"));
            if self.devices.is_empty() {
                sec = sec.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(muted.opacity(0.8))
                        .child("未检测到存储卡"),
                );
            } else {
                for (idx, drive) in self.devices.iter().enumerate() {
                    let target = drive
                        .dcim_path
                        .clone()
                        .unwrap_or_else(|| PathBuf::from(&drive.path));
                    let label = drive
                        .label
                        .clone()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| format_short_path_tail(std::path::Path::new(&drive.path)));
                    let mut meta_parts = Vec::new();
                    if drive.dcim_path.is_some() {
                        meta_parts.push("DCIM".to_string());
                    }
                    if drive.is_read_only {
                        meta_parts.push("只读".to_string());
                    }
                    if let Some(avail) = drive.available_bytes {
                        meta_parts.push(format!("剩余 {}", format_bytes(avail)));
                    }
                    let subtitle = if meta_parts.is_empty() {
                        None
                    } else {
                        Some(meta_parts.join(" / "))
                    };
                    let active = self.source.as_ref().is_some_and(|s| {
                        s == &target || s == std::path::Path::new(&drive.path)
                    });
                    sec = sec.child(self.render_source_row(
                        format!("import-device-{idx}"),
                        label,
                        None,
                        subtitle,
                        SharedIconName::HardDrive,
                        target,
                        active,
                        cx,
                    ));
                }
            }
            content = content.child(sec);
        }

        // 分区 2：收藏
        if !self.favorites.is_empty() {
            let mut sec = crate::theme::section(cx)
                .gap_1()
                .child(div().text_xs().font_semibold().text_color(muted).child("收藏"));
            for (idx, path) in self.favorites.iter().enumerate() {
                let label = format_short_path_tail(path);
                let parent = parent_dir_name(path);
                let active = self.source.as_ref() == Some(path);
                sec = sec.child(self.render_source_row(
                    format!("import-fav-{idx}"),
                    label,
                    (!parent.is_empty()).then_some(parent),
                    None,
                    SharedIconName::Star,
                    path.clone(),
                    active,
                    cx,
                ));
            }
            content = content.child(sec);
        }

        // 分区 3：当前目录（截断路径 + 上一级 + 子目录）
        if let Some(root) = &self.source {
            let full_path = root.to_string_lossy().into_owned();
            let mut sec = crate::theme::section(cx)
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(muted)
                        .child("当前目录"),
                )
                .child({
                    let tip = full_path.clone();
                    div()
                        .id("import-current-source-path")
                        .w_full()
                        .px_2()
                        .py_1()
                        .rounded(radius)
                        .bg(tab_bar)
                        .border(BORDER_WIDTH)
                        .border_color(border)
                        .font_family(mono)
                        .text_xs()
                        .text_color(fg)
                        .truncate()
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .child(full_path)
                });
            if let Some(parent) = root.parent() {
                sec = sec.child(self.render_source_row(
                    "import-parent".to_string(),
                    "上一级".to_string(),
                    None,
                    None,
                    SharedIconName::ChevronUp,
                    parent.to_path_buf(),
                    false,
                    cx,
                ));
            }
            for (idx, path) in self.subdirs.iter().enumerate() {
                let label = format_short_path_tail(path);
                sec = sec.child(self.render_source_row(
                    format!("import-subdir-{idx}"),
                    label,
                    None,
                    None,
                    SharedIconName::Folder,
                    path.clone(),
                    false,
                    cx,
                ));
            }
            content = content.child(sec);
        }

        // 分区 4：最近
        if !self.recents.is_empty() {
            let mut sec = crate::theme::section(cx)
                .gap_1()
                .child(div().text_xs().font_semibold().text_color(muted).child("最近"));
            for (idx, path) in self.recents.iter().take(6).enumerate() {
                let label = format_short_path_tail(path);
                let parent = parent_dir_name(path);
                let active = self.source.as_ref() == Some(path);
                sec = sec.child(self.render_source_row(
                    format!("import-recent-{idx}"),
                    label,
                    (!parent.is_empty()).then_some(parent),
                    None,
                    SharedIconName::Clock,
                    path.clone(),
                    active,
                    cx,
                ));
            }
            content = content.child(sec);
        }

        div()
            .w(left_w)
            .flex_shrink_0()
            .h_full()
            .bg(sidebar_bg)
            .border_r(BORDER_WIDTH)
            .border_color(border)
            .child(scroll_area_v("import-sources", &self.places_scroll, content))
            .into_any_element()
    }

    /// 左对齐来源导航行（对齐 `left_panel.rs::render_dir_row`，零左彩条，0.5px 选中框）。
    #[allow(clippy::too_many_arguments)]
    fn render_source_row(
        &self,
        id: String,
        label: String,
        parent_hint: Option<String>,
        subtitle: Option<String>,
        icon: SharedIconName,
        path: PathBuf,
        active: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let disabled = self.is_blocked();
        let sem = semantic_colors(cx);
        let theme = cx.theme();
        let hover_bg = theme.accent;
        let selection_bg = theme.selection;
        let primary = theme.primary;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let radius = theme.radius;
        let full_path = path.to_string_lossy().into_owned();
        let is_device = matches!(icon, SharedIconName::HardDrive);

        v_flex()
            .id(SharedString::from(id))
            .test_support()
            .w_full()
            .px_2()
            .py_1()
            .gap_0p5()
            .rounded(radius)
            .border(BORDER_WIDTH)
            .border_color(if active {
                primary.opacity(0.45)
            } else {
                gpui_kit::rgba(0x0000_0000).into()
            })
            .aria_label(SharedString::from(full_path.clone()))
            .tooltip(move |window, cx| Tooltip::new(full_path.clone()).build(window, cx))
            .when(active, |el| el.bg(selection_bg))
            .when(disabled, |el| el.opacity(0.45))
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .when(!active, |el| el.hover(move |s| s.bg(hover_bg)))
                    .on_click(cx.listener(move |s, _, window, cx| {
                        s.set_source(path.clone(), window, cx);
                        s.focus_grid(window, cx);
                    }))
            })
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(icon)
                            .size(px(14.))
                            .text_color(if active { fg } else { muted }),
                    )
                    .when(is_device, |el| {
                        el.child(div().size(px(6.)).flex_shrink_0().rounded_full().bg(sem.verified))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .when(active, |d| d.font_medium().text_color(fg))
                            .when(!active, |d| d.text_color(fg))
                            .child(label),
                    )
                    .when_some(parent_hint, |el, parent| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(52.))
                                .truncate()
                                .text_xs()
                                .text_color(muted)
                                .child(parent),
                        )
                    }),
            )
            .when_some(subtitle, |el, sub| {
                el.child(
                    div()
                        .pl(px(22.))
                        .truncate()
                        .text_xs()
                        .text_color(muted)
                        .child(sub),
                )
            })
            .into_any_element()
    }

    // ── 3. 中央暗房审阅与筛选区 ──

    fn render_photos(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let total = self.visible_len();
        let cols = self.columns.clamp(2, 6);
        let rows = total.div_ceil(cols);
        let list_width = f32::from(self.grid_scroll.viewport_bounds().size.width);
        let viewport_w = if list_width > 10.0 {
            list_width
        } else {
            self.grid_viewport_width
        };
        let edge = import_thumbnail_edge(viewport_w, cols);

        let viewing_bg_cfg = self
            .parent
            .upgrade()
            .map(|p| p.read(cx).app_config.viewing_background)
            .unwrap_or_default();
        let canvas = crate::theme::viewing_canvas_style(viewing_bg_cfg, cx);

        let scanning_initial = matches!(self.phase, ImportPhase::Scanning { .. });

        let canvas_body: AnyElement = if scanning_initial || total == 0 {
            self.render_empty_or_status_canvas(canvas, cx)
        } else if self.preview_mode {
            self.render_single_preview(total, canvas, window, cx)
        } else {
            self.render_photo_grid(total, cols, rows, edge, canvas, cx)
        };

        let show_date_bar = self.date_buckets.len() > 1 || self.date_filter.is_some();

        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .key_context("ImportGrid")
            .track_focus(&self.grid_focus)
            .on_action(cx.listener(|s, _: &Prev, window, cx| {
                cx.stop_propagation();
                s.step_active(-1, false, window, cx);
            }))
            .on_action(cx.listener(|s, _: &Next, window, cx| {
                cx.stop_propagation();
                s.step_active(1, false, window, cx);
            }))
            .on_action(cx.listener(|s, _: &PrevMember, window, cx| {
                cx.stop_propagation();
                let step = -(s.columns.max(1) as isize);
                s.step_active(step, false, window, cx);
            }))
            .on_action(cx.listener(|s, _: &NextMember, window, cx| {
                cx.stop_propagation();
                let step = s.columns.max(1) as isize;
                s.step_active(step, false, window, cx);
            }))
            .on_action(cx.listener(|s, _: &ImportSelectPrev, window, cx| {
                cx.stop_propagation();
                s.step_active(-1, true, window, cx);
            }))
            .on_action(cx.listener(|s, _: &ImportSelectNext, window, cx| {
                cx.stop_propagation();
                s.step_active(1, true, window, cx);
            }))
            .on_action(cx.listener(|s, _: &ImportSelectUp, window, cx| {
                cx.stop_propagation();
                let step = -(s.columns.max(1) as isize);
                s.step_active(step, true, window, cx);
            }))
            .on_action(cx.listener(|s, _: &ImportSelectDown, window, cx| {
                cx.stop_propagation();
                let step = s.columns.max(1) as isize;
                s.step_active(step, true, window, cx);
            }))
            .on_action(cx.listener(|s, _: &Home, window, cx| {
                cx.stop_propagation();
                s.activate_visible(0, false, window, cx);
            }))
            .on_action(cx.listener(|s, _: &End, window, cx| {
                cx.stop_propagation();
                let last = s.visible_len().saturating_sub(1);
                s.activate_visible(last, false, window, cx);
            }))
            .on_action(cx.listener(|s, _: &SelectAll, _, cx| {
                cx.stop_propagation();
                s.select_all_visible(cx);
            }))
            .on_action(cx.listener(|s, _: &DeselectAll, _, cx| {
                cx.stop_propagation();
                s.clear_selection(cx);
            }))
            .on_action(cx.listener(|s, _: &ImportInvertSelection, _, cx| {
                cx.stop_propagation();
                s.invert_selection_visible(cx);
            }))
            .on_action(cx.listener(|s, _: &TogglePlay, window, cx| {
                cx.stop_propagation();
                if let Some(pos) = s.active_visible_pos {
                    s.toggle_select_visible(pos, false, window, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &ImportTogglePreview, window, cx| {
                cx.stop_propagation();
                s.toggle_preview(window, cx);
            }))
            // Row 1：顶部单行 36px 筛选与视图工具条
            .child(self.render_review_toolbar(total, cols, cx))
            // Row 2：筛选栏正下方严格独立的左对齐勾选动作与日期分桶栏（仅网格态显示）
            .when(!self.preview_mode, |el| {
                el.child(self.render_action_and_date_bar(total, show_date_bar, cx))
            })
            // 主审阅画布（Zone A 校准中性画布）
            .child(
                div()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .bg(canvas.bg)
                    .child(canvas_body),
            )
            .into_any_element()
    }

    fn render_review_toolbar(
        &self,
        total: usize,
        cols: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let popover = theme.popover;
        let tab_bar = theme.tab_bar;
        let selection = theme.selection;
        let primary = theme.primary;
        let radius = theme.radius;
        let mono = theme.mono_font_family.clone();

        let format_tabs = [
            (FormatFilter::All, "import-filter-all", "全部", self.format_counts[0]),
            (FormatFilter::Jpeg, "import-filter-jpeg", "JPEG", self.format_counts[1]),
            (FormatFilter::Raw, "import-filter-raw", "RAW", self.format_counts[2]),
            (FormatFilter::Video, "import-filter-video", "视频", self.format_counts[3]),
        ];

        h_flex()
            .w_full()
            .h(px(36.))
            .flex_shrink_0()
            .items_center()
            .px_3()
            .gap_2()
            .bg(theme.sidebar)
            .border_b(BORDER_WIDTH)
            .border_color(border)
            // 左侧：格式筛选分段 + 仅已选 + 隐藏重复
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .p(px(2.))
                    .gap(px(2.))
                    .rounded(radius)
                    .bg(tab_bar)
                    .border(BORDER_WIDTH)
                    .border_color(border)
                    .children(format_tabs.into_iter().map(|(filter, id, label, count)| {
                        let active = self.format_filter == filter;
                        let text = if count > 0 {
                            format!("{label} {count}")
                        } else {
                            label.to_string()
                        };
                        div()
                            .id(id)
                            .test_support()
                            .px_2()
                            .py_0p5()
                            .rounded(px(3.))
                            .cursor_pointer()
                            .text_xs()
                            .when(active, |d| {
                                d.bg(popover)
                                    .text_color(fg)
                                    .font_medium()
                                    .border(BORDER_WIDTH)
                                    .border_color(border)
                            })
                            .when(!active, |d| {
                                d.border(BORDER_WIDTH)
                                    .border_color(gpui_kit::rgba(0x0000_0000))
                                    .text_color(muted)
                                    .hover(move |s| s.text_color(fg))
                            })
                            .on_click(cx.listener(move |s, _, window, cx| {
                                s.set_format_filter(filter, cx);
                                s.focus_grid(window, cx);
                            }))
                            .child(text)
                    })),
            )
            .child(
                div()
                    .id("import-only-selected")
                    .test_support()
                    .flex_shrink_0()
                    .px_2()
                    .py_0p5()
                    .rounded(radius)
                    .cursor_pointer()
                    .border(BORDER_WIDTH)
                    .border_color(if self.only_selected {
                        primary.opacity(0.6)
                    } else {
                        border
                    })
                    .bg(if self.only_selected {
                        selection
                    } else {
                        gpui_kit::rgba(0x0000_0000).into()
                    })
                    .text_xs()
                    .text_color(if self.only_selected { fg } else { muted })
                    .hover(move |s| s.text_color(fg))
                    .on_click(cx.listener(|s, _, window, cx| {
                        s.set_only_selected(!s.only_selected, cx);
                        s.focus_grid(window, cx);
                    }))
                    .child("仅已选"),
            )
            .child(
                div()
                    .id("import-hide-duplicates")
                    .test_support()
                    .flex_shrink_0()
                    .px_2()
                    .py_0p5()
                    .rounded(radius)
                    .cursor_pointer()
                    .border(BORDER_WIDTH)
                    .border_color(if self.hide_duplicates {
                        primary.opacity(0.6)
                    } else {
                        border
                    })
                    .bg(if self.hide_duplicates {
                        selection
                    } else {
                        gpui_kit::rgba(0x0000_0000).into()
                    })
                    .text_xs()
                    .text_color(if self.hide_duplicates { fg } else { muted })
                    .hover(move |s| s.text_color(fg))
                    .on_click(cx.listener(|s, _, window, cx| {
                        s.set_hide_duplicates(!s.hide_duplicates, cx);
                        s.focus_grid(window, cx);
                    }))
                    .child(if self.duplicate_total > 0 {
                        format!("隐藏重复 ({})", self.duplicate_total)
                    } else {
                        "隐藏重复".to_string()
                    }),
            )
            // 流式扫描非阻塞状态或缩略图进度
            .when(self.scan_in_progress, |el| {
                el.child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .px_1p5()
                        .rounded(radius)
                        .bg(theme.muted.opacity(0.6))
                        .child(Icon::new(IconName::RotateCw).size(px(12.)).text_color(muted))
                        .child(
                            div()
                                .font_family(mono.clone())
                                .text_xs()
                                .text_color(muted)
                                .child(format!("发现 {}", self.photos.len())),
                        )
                        .child(
                            Button::new("import-cancel-scan")
                                .xsmall()
                                .ghost()
                                .label("停止")
                                .on_click(cx.listener(|s, _, window, cx| {
                                    s.cancel_scan(cx);
                                    s.focus_grid(window, cx);
                                })),
                        ),
                )
            })
            .when(!self.scan_in_progress && self.thumbnails_loading && self.thumb_total > 0, |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .font_family(mono.clone())
                        .text_xs()
                        .text_color(muted)
                        .child(format!("缩略图 {}/{}", self.thumb_done, self.thumb_total)),
                )
            })
            .child(div().flex_1().min_w_0())
            // 右侧：网格 / 单张 分段切换 + 缩放密度控制（− 缩小增列 / ＋ 放大减列）
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .p(px(2.))
                    .gap(px(2.))
                    .rounded(radius)
                    .bg(tab_bar)
                    .border(BORDER_WIDTH)
                    .border_color(border)
                    .child(
                        div()
                            .id("import-grid-mode")
                            .test_support()
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .py_0p5()
                            .rounded(px(3.))
                            .cursor_pointer()
                            .text_xs()
                            .when(!self.preview_mode, |d| {
                                d.bg(popover)
                                    .text_color(fg)
                                    .font_medium()
                                    .border(BORDER_WIDTH)
                                    .border_color(border)
                            })
                            .when(self.preview_mode, |d| {
                                d.border(BORDER_WIDTH)
                                    .border_color(gpui_kit::rgba(0x0000_0000))
                                    .text_color(muted)
                                    .hover(move |s| s.text_color(fg))
                            })
                            .on_click(cx.listener(|s, _, window, cx| s.exit_preview(window, cx)))
                            .child(Icon::new(SharedIconName::LayoutGrid).size(px(12.)))
                            .child("网格"),
                    )
                    .child(
                        div()
                            .id("import-preview-mode")
                            .test_support()
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .py_0p5()
                            .rounded(px(3.))
                            .text_xs()
                            .when(self.preview_mode, |d| {
                                d.bg(popover)
                                    .text_color(fg)
                                    .font_medium()
                                    .border(BORDER_WIDTH)
                                    .border_color(border)
                            })
                            .when(!self.preview_mode, |d| {
                                d.border(BORDER_WIDTH)
                                    .border_color(gpui_kit::rgba(0x0000_0000))
                                    .text_color(muted)
                            })
                            .when(total == 0, |d| d.opacity(0.4))
                            .when(total > 0, |d| {
                                d.cursor_pointer()
                                    .when(!self.preview_mode, |d| d.hover(move |s| s.text_color(fg)))
                                    .on_click(cx.listener(|s, _, window, cx| {
                                        s.enter_preview(None, window, cx);
                                    }))
                            })
                            .child(Icon::new(SharedIconName::Image).size(px(12.)))
                            .child("单张"),
                    ),
            )
            .when(!self.preview_mode, |el| {
                el.child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .child(
                            Button::new("import-thumbs-smaller")
                                .xsmall()
                                .ghost()
                                .icon(IconName::Minus)
                                .tooltip("缩小缩略图（增加列数）")
                                .disabled(cols >= 6)
                                .on_click(cx.listener(|s, _, window, cx| {
                                    s.set_columns(s.columns + 1, cx);
                                    s.focus_grid(window, cx);
                                })),
                        )
                        .child(
                            div()
                                .font_family(mono)
                                .text_xs()
                                .text_color(muted)
                                .child(format!("{cols} 列")),
                        )
                        .child(
                            Button::new("import-thumbs-larger")
                                .xsmall()
                                .ghost()
                                .icon(IconName::Plus)
                                .tooltip("放大缩略图（减少列数）")
                                .disabled(cols <= 2)
                                .on_click(cx.listener(|s, _, window, cx| {
                                    s.set_columns(s.columns.saturating_sub(1), cx);
                                    s.focus_grid(window, cx);
                                })),
                        ),
                )
            })
            .into_any_element()
    }

    /// Row 2：筛选栏正下方严格独立的左对齐勾选动作与日期分桶栏（32px，0.5px 底线）。
    fn render_action_and_date_bar(
        &self,
        total: usize,
        show_date_bar: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let bg = theme.background;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let selection = theme.selection;
        let primary = theme.primary;
        let primary_fg = theme.primary_foreground;
        let radius = theme.radius;
        let mono = theme.mono_font_family.clone();
        let busy = self.is_busy();

        h_flex()
            .w_full()
            .h(px(32.))
            .flex_shrink_0()
            .items_center()
            .px_3()
            .gap_1p5()
            .bg(bg)
            .border_b(BORDER_WIDTH)
            .border_color(border)
            .overflow_x_hidden()
            // 左：勾选操作组（全选 / 反选 / 清空）
            .child(
                Button::new("import-select-all")
                    .xsmall()
                    .ghost()
                    .label("全选")
                    .tooltip("勾选当前筛选列表全部照片 (Ctrl+A)")
                    .disabled(busy || total == 0)
                    .on_click(cx.listener(|s, _, window, cx| {
                        s.select_all_visible(cx);
                        s.focus_grid(window, cx);
                    })),
            )
            .child(
                Button::new("import-invert-selection")
                    .xsmall()
                    .ghost()
                    .label("反选")
                    .tooltip("反选当前筛选列表 (Ctrl+I)")
                    .disabled(busy || total == 0)
                    .on_click(cx.listener(|s, _, window, cx| {
                        s.invert_selection_visible(cx);
                        s.focus_grid(window, cx);
                    })),
            )
            .child(
                Button::new("import-select-none")
                    .xsmall()
                    .ghost()
                    .label("清空")
                    .tooltip("取消全部勾选 (Ctrl+D)")
                    .disabled(busy || self.selected.is_empty())
                    .on_click(cx.listener(|s, _, window, cx| {
                        s.clear_selection(cx);
                        s.focus_grid(window, cx);
                    })),
            )
            // 多拍摄日期时以 0.5px 竖线分隔后紧接日期分桶芯片（三态勾选）
            .when(show_date_bar, |bar| {
                bar.child(
                    div()
                        .flex_shrink_0()
                        .w(BORDER_WIDTH)
                        .h(px(14.))
                        .mx_1()
                        .bg(border),
                )
                .child(
                    div()
                        .id("import-date-all")
                        .test_support()
                        .flex_shrink_0()
                        .px_2()
                        .py_0p5()
                        .rounded(radius)
                        .border(BORDER_WIDTH)
                        .border_color(if self.date_filter.is_none() {
                            primary.opacity(0.6)
                        } else {
                            gpui_kit::rgba(0x0000_0000).into()
                        })
                        .cursor_pointer()
                        .text_xs()
                        .bg(if self.date_filter.is_none() {
                            selection
                        } else {
                            gpui_kit::rgba(0x0000_0000).into()
                        })
                        .text_color(if self.date_filter.is_none() { fg } else { muted })
                        .hover(move |s| s.text_color(fg))
                        .on_click(cx.listener(|s, _, window, cx| {
                            s.set_date_filter(None, cx);
                            s.focus_grid(window, cx);
                        }))
                        .child("全部日期"),
                )
                .children(self.date_buckets.iter().take(8).map(|bucket| {
                    let date = bucket.date.clone();
                    let date_for_filter = date.clone();
                    let date_for_toggle = date.clone();
                    let active = self.date_filter.as_deref() == Some(date.as_str());
                    let all_checked =
                        bucket.total_count > 0 && bucket.selected_count >= bucket.total_count;
                    let partial_checked = !all_checked && bucket.selected_count > 0;
                    let count_str = format!("{}/{}", bucket.selected_count, bucket.total_count);
                    h_flex()
                        .id(SharedString::from(format!("import-date-{date}")))
                        .test_support()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .px_1p5()
                        .py_0p5()
                        .rounded(radius)
                        .cursor_pointer()
                        .border(BORDER_WIDTH)
                        .border_color(if active { primary.opacity(0.65) } else { border })
                        .bg(if active {
                            selection
                        } else {
                            gpui_kit::rgba(0x0000_0000).into()
                        })
                        .on_click(cx.listener(move |s, _, window, cx| {
                            let next = if s.date_filter.as_deref() == Some(date_for_filter.as_str())
                            {
                                None
                            } else {
                                Some(date_for_filter.clone())
                            };
                            s.set_date_filter(next, cx);
                            s.focus_grid(window, cx);
                        }))
                        .child(
                            div()
                                .id(SharedString::from(format!("import-date-toggle-{date}")))
                                .test_support()
                                .w(px(14.))
                                .h(px(14.))
                                .rounded(px(2.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .border(BORDER_WIDTH)
                                .border_color(if all_checked || partial_checked {
                                    primary
                                } else {
                                    muted.opacity(0.65)
                                })
                                .bg(if all_checked {
                                    primary
                                } else if partial_checked {
                                    selection
                                } else {
                                    gpui_kit::rgba(0x0000_0000).into()
                                })
                                .tooltip(|window, cx| {
                                    Tooltip::new("勾选或取消勾选此日期全部照片").build(window, cx)
                                })
                                .on_click(cx.listener(move |s, _, window, cx| {
                                    cx.stop_propagation();
                                    s.toggle_date_bucket_selection(&date_for_toggle, cx);
                                    s.focus_grid(window, cx);
                                }))
                                .when(all_checked, |el| {
                                    el.child(
                                        Icon::new(SharedIconName::Check)
                                            .size(px(10.))
                                            .text_color(primary_fg),
                                    )
                                })
                                .when(partial_checked, |el| {
                                    el.child(
                                        Icon::new(SharedIconName::Minus)
                                            .size(px(10.))
                                            .text_color(primary),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .font_family(mono.clone())
                                .text_xs()
                                .text_color(if active { fg } else { muted })
                                .child(format!("{date} ({count_str})")),
                        )
                }))
            })
            .into_any_element()
    }

    /// 5 种空态与异常态（统一使用 `ViewingCanvasStyle` 确保浅色/深色与暗房画布均高对比可读）。
    fn render_empty_or_status_canvas(
        &self,
        canvas: crate::theme::ViewingCanvasStyle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ink = canvas.ink;
        let ink_muted = canvas.ink_muted;
        let danger = canvas.danger;
        let blocked = self.is_blocked();

        if let ImportPhase::Scanning { found } = self.phase {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .p_6()
                .child(Icon::new(IconName::RotateCw).size(px(26.)).text_color(ink_muted))
                .child(
                    div()
                        .text_sm()
                        .font_medium()
                        .text_color(ink)
                        .child(if found > 0 {
                            format!("正在扫描来源，已发现 {found} 张照片…")
                        } else {
                            "正在扫描来源文件夹…".to_string()
                        }),
                )
                .child(
                    Button::new("import-empty-cancel-scan")
                        .small()
                        .secondary()
                        .label("停止扫描")
                        .on_click(cx.listener(|s, _, window, cx| {
                            s.cancel_scan(cx);
                            s.focus_grid(window, cx);
                        })),
                )
                .into_any_element();
        }

        if let Some(err) = self.scan_error.clone() {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .p_6()
                .child(
                    Icon::new(SharedIconName::TriangleAlert)
                        .size(px(26.))
                        .text_color(danger),
                )
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .text_color(ink)
                        .child("扫描来源失败"),
                )
                .child(
                    div()
                        .max_w(px(420.))
                        .text_xs()
                        .text_color(ink_muted)
                        .child(err),
                )
                .child(
                    Button::new("import-retry-scan")
                        .small()
                        .secondary()
                        .label("重试扫描")
                        .disabled(blocked)
                        .on_click(cx.listener(|s, _, window, cx| s.retry_scan(window, cx))),
                )
                .into_any_element();
        }

        if self.source.is_none() {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .p_6()
                .child(
                    Icon::new(SharedIconName::FolderOpen)
                        .size(px(28.))
                        .text_color(ink_muted),
                )
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .text_color(ink)
                        .child("选择要导入的照片来源"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(ink_muted)
                        .child("从左侧选择存储卡或本机目录，审阅勾选后再复制、移动或直接浏览"),
                )
                .child(
                    Button::new("import-empty-pick-source")
                        .small()
                        .primary()
                        .icon(SharedIconName::FolderOpen)
                        .label("选择文件夹…")
                        .disabled(blocked)
                        .on_click(cx.listener(|s, _, _, cx| s.pick_source_folder(cx))),
                )
                .into_any_element();
        }

        if !self.photos.is_empty() && self.has_active_filters() {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .p_6()
                .child(
                    Icon::new(SharedIconName::SlidersHorizontal)
                        .size(px(26.))
                        .text_color(ink_muted),
                )
                .child(
                    div()
                        .text_sm()
                        .font_medium()
                        .text_color(ink)
                        .child("当前筛选条件下没有照片"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(ink_muted)
                        .child(format!("来源共 {} 组照片被当前筛选条件隐藏", self.photos.len())),
                )
                .child(
                    Button::new("import-reset-filters")
                        .small()
                        .secondary()
                        .label("重置全部筛选")
                        .on_click(cx.listener(|s, _, window, cx| {
                            s.reset_filters(cx);
                            s.focus_grid(window, cx);
                        })),
                )
                .into_any_element();
        }

        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .p_6()
            .child(
                Icon::new(SharedIconName::Image)
                    .size(px(26.))
                    .text_color(ink_muted),
            )
            .child(
                div()
                    .text_sm()
                    .font_medium()
                    .text_color(ink)
                    .child("此来源没有可导入的照片"),
            )
            .when(!self.recursive, |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(ink_muted)
                        .child("照片可能位于子目录中"),
                )
                .child(
                    Button::new("import-enable-recursive")
                        .small()
                        .secondary()
                        .label("包含子目录并重新扫描")
                        .disabled(blocked)
                        .on_click(cx.listener(|s, _, window, cx| {
                            s.set_recursive(true, window, cx);
                            s.focus_grid(window, cx);
                        })),
                )
            })
            .into_any_element()
    }

    /// 虚拟化无框网格。
    fn render_photo_grid(
        &self,
        total: usize,
        cols: usize,
        rows: usize,
        edge: f32,
        canvas: crate::theme::ViewingCanvasStyle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .size_full()
            .relative()
            .id("import-grid")
            .role(Role::Grid)
            .aria_label(format!(
                "导入照片：{total} 组，{cols} 列，已选 {} 组",
                self.selected.len()
            ))
            .aria_row_count(rows)
            .aria_column_count(cols)
            .test_support()
            .on_prepaint({
                let entity = cx.entity();
                move |bounds, _, cx| {
                    let width = f32::from(bounds.size.width);
                    entity.update(cx, |s, cx| {
                        if width > 10.0 && (s.grid_viewport_width - width).abs() >= 1.0 {
                            s.grid_viewport_width = width;
                            cx.notify();
                        }
                    });
                }
            })
            .child(
                uniform_list(
                    "import-photo-rows",
                    rows,
                    cx.processor(move |s, range: std::ops::Range<usize>, _, cx| {
                        s.prioritize_visible_rows(range.clone());
                        let total_vis = s.visible_len();
                        range
                            .map(|row| {
                                let row_id = s
                                    .photo_at_visible(row * cols)
                                    .map(|(_, p)| p.id)
                                    .unwrap_or(row as u64);
                                h_flex()
                                    .id(("import-row", row_id))
                                    .role(Role::Row)
                                    .aria_row_index(row)
                                    .items_start()
                                    .w_full()
                                    .px(px(GRID_PAD_X))
                                    .py(px(GRID_ROW_GAP * 0.5))
                                    .gap(px(GRID_GAP))
                                    .children(
                                        (row * cols..((row + 1) * cols).min(total_vis)).map(|vis| {
                                            s.render_import_photo(vis, edge, canvas, cx)
                                        }),
                                    )
                                    .children(
                                        (0..cols
                                            .saturating_sub((total_vis - row * cols).min(cols)))
                                        .map(|_| div().flex_1().min_w_0()),
                                    )
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .h_full()
                .track_scroll(&self.grid_scroll),
            )
            .child(Scrollbar::vertical(&self.grid_scroll))
            .into_any_element()
    }

    /// 无框片格：2px 微圆角 + 非侵入 2px 焦点/选中框 + 角落复选/格式/重复标 + 固定高透明页脚。
    fn render_import_photo(
        &self,
        vis: usize,
        edge: f32,
        canvas: crate::theme::ViewingCanvasStyle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some((ix, photo)) = self.photo_at_visible(vis) else {
            return div().flex_1().min_w_0().into_any_element();
        };
        let photo_id = photo.id;
        let label = photo.display_name.clone();
        let size_label = photo.size_label.clone();
        let badge = if photo.xmp_sidecar.is_some() {
            SharedString::from(format!("{}+XMP", photo.format_badge))
        } else {
            photo.format_badge.clone()
        };
        let is_video = photo.primary.format.is_other();
        let show_format_badge = is_video
            || photo.paired_raw.is_some()
            || photo.xmp_sidecar.is_some()
            || photo.format_badge.as_ref() != "JPG";
        let is_active = self.active_visible_pos == Some(vis);
        let is_selected = self.selected.contains(&ix);
        let is_duplicate = photo.is_duplicate;
        let is_symlink = photo.is_symlink;
        let thumb = photo.thumb.clone();
        let thumb_size = photo.thumb_size;

        let mono = cx.theme().mono_font_family.clone();
        let busy = self.is_busy();
        let ink = canvas.ink;
        let ink_muted = canvas.ink_muted;

        let ring_color: Hsla = if is_active {
            canvas.accent
        } else if is_selected {
            canvas.accent.opacity(0.6)
        } else {
            gpui_kit::rgba(0x0000_0000).into()
        };
        let hover_ring: Hsla = if is_active {
            canvas.accent
        } else {
            canvas.hover_border
        };

        let tooltip_text = if let Some(ref date) = photo.capture_date {
            format!("{label}  {size_label}  {date}")
        } else {
            format!("{label}  {size_label}")
        };

        v_flex()
            .id(SharedString::from(format!("import-photo-{photo_id}")))
            .role(Role::GridCell)
            .aria_label(label.clone())
            .aria_selected(is_selected)
            .test_support()
            .flex_1()
            .min_w_0()
            .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
            // ── 1. 正方形无框缩略图区（精确 edge × edge，绝不被 img 撑爆） ──
            .child(
                div()
                    .id(SharedString::from(format!("import-activate-{photo_id}")))
                    .test_support()
                    .w(px(edge))
                    .h(px(edge))
                    .self_center()
                    .flex_shrink_0()
                    .relative()
                    .overflow_hidden()
                    .rounded(px(2.))
                    .bg(canvas.tile_well)
                    .cursor_pointer()
                    .on_click(cx.listener(move |s, event: &ClickEvent, window, cx| {
                        if event.click_count() >= 2 {
                            s.enter_preview(Some(vis), window, cx);
                        } else if event.modifiers().control || event.modifiers().platform {
                            s.toggle_select_visible(vis, false, window, cx);
                        } else {
                            s.activate_visible(vis, event.modifiers().shift, window, cx);
                        }
                    }))
                    // 图片层或视频/加载占位层
                    .child(if is_video {
                        v_flex()
                            .size_full()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .text_color(ink_muted)
                            .child(Icon::new(IconName::Play).size(px(24.)))
                            .child(div().text_xs().font_medium().child("视频"))
                            .into_any_element()
                    } else if let Some(thumb_path) = thumb {
                        let (fit_w, fit_h) = thumb_size
                            .map(|sz| fit_thumbnail(edge, sz))
                            .unwrap_or((edge, edge));
                        div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(!is_selected && !is_active && is_duplicate, |d| d.opacity(0.65))
                            .when(!is_selected && !is_active && !is_duplicate, |d| d.opacity(0.86))
                            .child(
                                img(thumb_path)
                                    .image_cache(&self.thumb_cache)
                                    .w(px(fit_w))
                                    .h(px(fit_h))
                                    .object_fit(gpui_kit::ObjectFit::Contain)
                                    .id(SharedString::from(format!(
                                        "import-thumbnail-{photo_id}"
                                    )))
                                    .test_support(),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(SharedIconName::Image)
                                    .size(px(20.))
                                    .text_color(ink_muted.opacity(0.45)),
                            )
                            .into_any_element()
                    })
                    // 非侵入 2px 焦点/选中描边叠加层（不压缩内部 edge×edge 图片空间）
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded(px(2.))
                            .border_2()
                            .border_color(ring_color)
                            .hover(move |s| s.border_color(hover_ring)),
                    )
                    // 左上角：复选角标（点击直接勾选/Shift 连选，阻断冒泡）
                    .child(
                        div()
                            .id(SharedString::from(format!("import-check-{photo_id}")))
                            .role(Role::CheckBox)
                            .aria_label(format!("勾选 {label}"))
                            .aria_selected(is_selected)
                            .test_support()
                            .absolute()
                            .top_1p5()
                            .left_1p5()
                            .w(px(20.))
                            .h(px(20.))
                            .rounded(px(3.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .border(BORDER_WIDTH)
                            .border_color(if is_selected {
                                canvas.accent
                            } else {
                                canvas.checkbox_unchecked_border
                            })
                            .bg(if is_selected {
                                canvas.accent
                            } else {
                                canvas.checkbox_unchecked_bg
                            })
                            .when(busy || is_symlink, |d| d.opacity(0.45))
                            .when(!busy && !is_symlink, |d| {
                                d.cursor_pointer().on_click(cx.listener(
                                    move |s, event: &ClickEvent, window, cx| {
                                        cx.stop_propagation();
                                        s.toggle_select_visible(
                                            vis,
                                            event.modifiers().shift,
                                            window,
                                            cx,
                                        );
                                    },
                                ))
                            })
                            .when(is_selected, |d| {
                                d.child(
                                    Icon::new(SharedIconName::Check)
                                        .size(px(12.))
                                        .text_color(canvas.accent_fg),
                                )
                            }),
                    )
                    // 右上角：软链接 / 已导入重复徽标（0.5px 描边 + 暗底高对比）
                    .when(is_symlink || is_duplicate, |el| {
                        let badge_fg = if is_symlink {
                            canvas.badge_danger
                        } else {
                            canvas.badge_warning
                        };
                        el.child(
                            div()
                                .absolute()
                                .top_1p5()
                                .right_1p5()
                                .px_1p5()
                                .py_0p5()
                                .rounded(px(2.))
                                .bg(gpui_kit::rgba(0x0d0d_0fd6))
                                .border(BORDER_WIDTH)
                                .border_color(badge_fg.opacity(0.45))
                                .text_xs()
                                .font_medium()
                                .text_color(badge_fg)
                                .child(if is_symlink { "软链接" } else { "已导入" }),
                        )
                    })
                    // 左下角：格式徽标（JPG+RAW+XMP / NEF / CR3 / MP4 等，中性暗底 0.5px 描边）
                    .when(show_format_badge, |el| {
                        el.child(
                            div()
                                .absolute()
                                .bottom_1p5()
                                .left_1p5()
                                .px_1p5()
                                .py_0p5()
                                .rounded(px(2.))
                                .bg(gpui_kit::rgba(0x0d0d_0fd4))
                                .border(BORDER_WIDTH)
                                .border_color(gpui_kit::rgba(0xffff_ff2e))
                                .font_family(mono.clone())
                                .text_xs()
                                .font_medium()
                                .text_color(gpui_kit::white())
                                .child(badge),
                        )
                    }),
            )
            // ── 2. 透明固定高页脚（26px）：单行截断文件名 + 等宽体积 ──
            .child(
                h_flex()
                    .w(px(edge))
                    .self_center()
                    .h(px(TILE_FOOTER_H))
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .pt_1()
                    .gap_1p5()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .when(is_active || is_selected, |d| d.font_medium().text_color(ink))
                            .when(!is_active && !is_selected, |d| d.text_color(ink.opacity(0.86)))
                            .child(label),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(mono)
                            .text_xs()
                            .text_color(ink_muted)
                            .child(size_label),
                    ),
            )
            .into_any_element()
    }

    /// 单张高清预览：按 `on_prepaint` 实测舞台尺寸调用 `fit_in_rect` 显式给 `.w().h()` 避开 GPUI 陷阱，
    /// 母版就绪即卸载缩略图，底部控制条落在主题 `sidebar` 面确保亮/暗双主题清晰可读。
    fn render_single_preview(
        &self,
        total: usize,
        canvas: crate::theme::ViewingCanvasStyle,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ink = canvas.ink;
        let ink_muted = canvas.ink_muted;
        let active = self.active_photo();
        let active_vis = self.active_visible_pos.unwrap_or(0);
        let active_is_video = active.is_some_and(|(_, p)| p.primary.format.is_other());
        let active_name = active
            .map(|(_, p)| p.display_name.to_string())
            .unwrap_or_default();
        let active_badge = active.map(|(_, p)| p.format_badge.clone()).unwrap_or_default();
        let active_size = active.map(|(_, p)| p.size_label.clone()).unwrap_or_default();
        let active_date = active.and_then(|(_, p)| p.capture_date.clone());
        let active_selected = active.is_some_and(|(ix, _)| self.selected.contains(&ix));
        let active_symlink = active.is_some_and(|(_, p)| p.is_symlink);

        let master_asset = active.and_then(|(_, photo)| {
            self.preview
                .as_ref()
                .filter(|p| p.source_path == photo.primary.path)
                .cloned()
        });
        let thumb_info = active.and_then(|(_, p)| p.thumb.clone().map(|path| (path, p.thumb_size)));

        // 首帧兜底舞台尺寸：一旦 prepaint 跑过即使用精确 `preview_viewport_size`。
        let fallback_w = (self.grid_viewport_width.max(480.0) - 24.0).max(120.0);
        let fallback_h = (f32::from(window.viewport_size().height) - 240.0).max(160.0);
        let stage_size = if self.preview_viewport_size.0 > 10.0 && self.preview_viewport_size.1 > 10.0
        {
            self.preview_viewport_size
        } else {
            (fallback_w, fallback_h)
        };

        let image_el: Option<AnyElement> = if active_is_video {
            Some(
                v_flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .text_color(ink_muted)
                    .child(Icon::new(IconName::Play).size(px(36.)))
                    .child(div().text_sm().text_color(ink).child(active_name.clone()))
                    .child(div().text_xs().text_color(ink_muted).child("视频文件不解码单张预览"))
                    .into_any_element(),
            )
        } else if let Some(asset) = master_asset {
            let (fit_w, fit_h) = fit_in_rect(stage_size, asset.dimensions);
            Some(
                img(asset.master_path)
                    .image_cache(&self.preview_cache)
                    .w(px(fit_w))
                    .h(px(fit_h))
                    .object_fit(gpui_kit::ObjectFit::Contain)
                    .id("import-preview-image")
                    .test_support()
                    .into_any_element(),
            )
        } else if let Some((thumb_path, thumb_dims)) = thumb_info {
            let (fit_w, fit_h) = fit_in_rect(stage_size, thumb_dims.unwrap_or((4, 3)));
            Some(
                img(thumb_path)
                    .image_cache(&self.thumb_cache)
                    .w(px(fit_w))
                    .h(px(fit_h))
                    .object_fit(gpui_kit::ObjectFit::Contain)
                    .id("import-preview-image")
                    .test_support()
                    .into_any_element(),
            )
        } else {
            None
        };

        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let danger = canvas.danger;
        let radius_lg = theme.radius_lg;
        let mono = theme.mono_font_family.clone();

        v_flex()
            .size_full()
            .min_h_0()
            // ── 预览舞台（严格 overflow_hidden + 居中 + 实测宽高） ──
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p_3()
                    .child(
                        div()
                            .id("import-preview-stage")
                            .test_support()
                            .size_full()
                            .relative()
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_prepaint({
                                let entity = cx.entity();
                                move |bounds, _, cx| {
                                    let w = f32::from(bounds.size.width);
                                    let h = f32::from(bounds.size.height);
                                    entity.update(cx, |s, cx| {
                                        s.set_preview_viewport_size((w, h), cx);
                                    });
                                }
                            })
                            .when_some(image_el, |el, child| el.child(child))
                            .when(self.preview_loading, |el| {
                                el.child(
                                    div()
                                        .absolute()
                                        .bottom_3()
                                        .px_3()
                                        .py_1p5()
                                        .rounded(radius_lg)
                                        .bg(canvas.hud_bg)
                                        .border(BORDER_WIDTH)
                                        .border_color(canvas.hud_border)
                                        .shadow(crate::theme::floating_toolbar_shadow(cx))
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_1p5()
                                                .child(
                                                    Icon::new(IconName::RotateCw)
                                                        .size(px(12.))
                                                        .text_color(ink),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(ink)
                                                        .child("正在载入高清预览…"),
                                                ),
                                        ),
                                )
                            })
                            .when_some(self.preview_error.clone(), |el, err| {
                                el.child(
                                    div()
                                        .absolute()
                                        .top_3()
                                        .px_3()
                                        .py_1p5()
                                        .rounded(radius_lg)
                                        .bg(canvas.hud_bg)
                                        .border(BORDER_WIDTH)
                                        .border_color(danger.opacity(0.6))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(danger)
                                                .child(format!("预览加载失败：{err}")),
                                        ),
                                )
                            }),
                    ),
            )
            // ── 预览底部独立控制条（独立 sidebar 底，彻底隔绝暗画布与浅主题文字冲突） ──
            .child(
                h_flex()
                    .id("import-preview-bar")
                    .test_support()
                    .w_full()
                    .h(px(40.))
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .gap_3()
                    .bg(theme.sidebar)
                    .border_t(BORDER_WIDTH)
                    .border_color(border)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(mono.clone())
                                    .text_xs()
                                    .text_color(muted)
                                    .child(format!("{} / {}", active_vis + 1, total)),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(mono.clone())
                                    .text_xs()
                                    .text_color(muted)
                                    .child(active_badge),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(mono)
                                    .text_xs()
                                    .text_color(muted)
                                    .child(active_size),
                            )
                            .when_some(active_date, |el, date| {
                                el.child(
                                    div()
                                        .truncate()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(date),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("import-preview-prev")
                                    .small()
                                    .ghost()
                                    .icon(IconName::ChevronLeft)
                                    .label("上一张")
                                    .disabled(active_vis == 0)
                                    .on_click(cx.listener(|s, _, window, cx| {
                                        s.step_preview(-1, window, cx);
                                    })),
                            )
                            .child(
                                div().max_w(px(220.)).overflow_hidden().child(
                                    Checkbox::new("import-preview-check")
                                        .label(active_name)
                                        .checked(active_selected)
                                        .disabled(self.is_busy() || active_symlink)
                                        .on_click(cx.listener(move |s, _, window, cx| {
                                            s.toggle_select_visible(active_vis, false, window, cx);
                                        })),
                                ),
                            )
                            .child(
                                Button::new("import-preview-next")
                                    .small()
                                    .ghost()
                                    .icon(IconName::ChevronRight)
                                    .label("下一张")
                                    .disabled(active_vis + 1 >= total)
                                    .on_click(cx.listener(|s, _, window, cx| {
                                        s.step_preview(1, window, cx);
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .justify_end()
                            .child(
                                Button::new("import-preview-back")
                                    .small()
                                    .ghost()
                                    .label("返回网格 (Esc)")
                                    .on_click(cx.listener(|s, _, window, cx| {
                                        s.exit_preview(window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    // ── 4. 右侧目标与规则栏（292px / 窄屏 276px） ──

    fn render_options(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let disabled = self.is_busy() || self.mode == ImportMode::Add;
        let sem = semantic_colors(cx);
        let theme = cx.theme();
        let sidebar_bg = theme.sidebar;
        let border = theme.border;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let primary = theme.primary;
        let selection = theme.selection;
        let danger = sem.reject;
        let warning = sem.review;
        let success = sem.verified;
        let radius = theme.radius;
        let tab_bar = theme.tab_bar;
        let popover = theme.popover;
        let mono = theme.mono_font_family.clone();
        let right_w = if compact { px(276.) } else { px(292.) };

        let finished_summary = match &self.phase {
            ImportPhase::Finished(summary) => Some(summary.clone()),
            _ => None,
        };

        let mut content = v_flex().w_full().p_3().gap_3();

        // 完成结果结构化卡置顶展示（仅 Finished 态显示；无失败时绝不留空失败标题）
        if let Some(summary) = finished_summary {
            content = content.child(self.render_completion_card(&summary, popover, cx));
        }

        if self.mode == ImportMode::Add {
            content = content.child(
                crate::theme::section_first(cx)
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(fg)
                            .child("直接浏览原目录"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("不复制也不移动任何照片，打开来源目录并将当前勾选的照片设为选中集。"),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .pt_1()
                            .child(
                                Icon::new(SharedIconName::ShieldCheck)
                                    .size(px(14.))
                                    .text_color(success),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("存储卡源目录保持只读，不创建 .pt 缓存"),
                            ),
                    ),
            );
        } else {
            // ① 目标文件夹 + 最近目标 + 磁盘空间条
            let mut dest_sec = crate::theme::section_first(cx)
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(fg)
                        .child("目标文件夹"),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.dest_input)
                                    .id("import-destination")
                                    .small()
                                    .disabled(disabled),
                            ),
                        )
                        .child(
                            Button::new("import-pick-destination")
                                .small()
                                .secondary()
                                .flex_shrink_0()
                                .icon(SharedIconName::FolderOpen)
                                .label("选择…")
                                .disabled(disabled || self.picker_open)
                                .on_click(cx.listener(|s, _, _, cx| s.pick_dest_folder(cx))),
                        ),
                );

            if !self.recent_destinations.is_empty() {
                dest_sec = dest_sec.child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap_1()
                        .children(self.recent_destinations.iter().take(4).enumerate().map(
                            |(idx, path)| {
                                let name = format_short_path_tail(path);
                                let full = path.to_string_lossy().into_owned();
                                let target = path.clone();
                                div()
                                    .id(SharedString::from(format!("import-recent-dest-{idx}")))
                                    .test_support()
                                    .max_w(px(124.))
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(radius)
                                    .border(BORDER_WIDTH)
                                    .border_color(border)
                                    .bg(tab_bar)
                                    .text_xs()
                                    .text_color(muted)
                                    .truncate()
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(full.clone()).build(window, cx)
                                    })
                                    .when(!disabled, |d| {
                                        d.cursor_pointer()
                                            .hover(move |s| s.text_color(fg))
                                            .on_click(cx.listener(move |s, _, window, cx| {
                                                s.apply_recent_destination(
                                                    target.clone(),
                                                    window,
                                                    cx,
                                                );
                                            }))
                                    })
                                    .child(name)
                            },
                        )),
                );
            }

            // 单行磁盘空间预检遥测（余 X / 需 Y + 4px 占用条）
            if let Some(avail) = self.plan.available_bytes {
                let need = self.plan.total_bytes;
                let ratio = if avail == 0 {
                    1.0
                } else {
                    (need as f64 / avail as f64).clamp(0.0, 1.0) as f32
                };
                let bar_color = if self.plan.insufficient_space {
                    danger
                } else if ratio > 0.85 {
                    warning
                } else {
                    primary
                };
                let space_color = if self.plan.insufficient_space {
                    danger
                } else {
                    muted
                };
                dest_sec = dest_sec.child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(
                            div()
                                .w_full()
                                .truncate()
                                .font_family(mono.clone())
                                .text_xs()
                                .text_color(space_color)
                                .child(format!(
                                    "余 {} / 需 {}",
                                    format_bytes(avail),
                                    format_bytes(need)
                                )),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(4.))
                                .rounded(px(2.))
                                .bg(tab_bar)
                                .border(BORDER_WIDTH)
                                .border_color(border.opacity(0.6))
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .rounded(px(2.))
                                        .bg(bar_color)
                                        .w(gpui_kit::relative(ratio)),
                                ),
                        ),
                );
            }
            content = content.child(dest_sec);

            // ② 目录组织规则（ALL_SUBDIR_RULES）
            content = content.child(
                crate::theme::section(cx)
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(fg)
                            .child("目录组织"),
                    )
                    .child(
                        h_flex().w_full().flex_wrap().gap_1().children(
                            ALL_SUBDIR_RULES.into_iter().map(|rule| {
                                let selected = self.subdir_rule == rule;
                                let id = SharedString::from(format!(
                                    "import-subdir-rule-{}",
                                    subdir_rule_key(rule)
                                ));
                                div()
                                    .id(id)
                                    .test_support()
                                    .px_2()
                                    .py_1()
                                    .rounded(radius)
                                    .border(BORDER_WIDTH)
                                    .border_color(if selected {
                                        primary.opacity(0.75)
                                    } else {
                                        border
                                    })
                                    .bg(if selected {
                                        selection
                                    } else {
                                        gpui_kit::rgba(0x0000_0000).into()
                                    })
                                    .text_xs()
                                    .when(selected, |d| d.font_medium().text_color(fg))
                                    .when(!selected, |d| d.text_color(muted))
                                    .when(disabled, |d| d.opacity(0.45))
                                    .when(!disabled, |d| {
                                        d.cursor_pointer()
                                            .when(!selected, |d| d.hover(move |s| s.text_color(fg)))
                                            .on_click(cx.listener(move |s, _, window, cx| {
                                                s.set_subdir_rule(rule, cx);
                                                s.focus_grid(window, cx);
                                            }))
                                    })
                                    .child(subdir_rule_label(rule))
                            }),
                        ),
                    ),
            );

            // ③ 文件命名 + 完整目标路径实时预览
            let mut naming_sec = crate::theme::section(cx)
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(fg)
                        .child("文件命名"),
                )
                .child(
                    Input::new(&self.template_input)
                        .id("import-template")
                        .small()
                        .disabled(disabled),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("占位符：{name} 原名 / {seq} 序号 / {date} 日期 / {camera} 机型"),
                );

            if let Some(sample) = self.plan.sample_destination.clone() {
                let full_sample = sample.clone();
                naming_sec = naming_sec.child(
                    v_flex()
                        .id("import-sample-destination")
                        .test_support()
                        .w_full()
                        .px_2()
                        .py_1p5()
                        .gap_0p5()
                        .rounded(radius)
                        .bg(tab_bar)
                        .border(BORDER_WIDTH)
                        .border_color(border)
                        .tooltip(move |window, cx| {
                            Tooltip::new(full_sample.clone()).build(window, cx)
                        })
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child("目标路径预览"),
                        )
                        .child(
                            div()
                                .font_family(mono.clone())
                                .text_xs()
                                .text_color(fg)
                                .child(sample),
                        ),
                );
            }
            content = content.child(naming_sec);

            // ④ 配对、去重与完成后动作
            content = content.child(
                crate::theme::section(cx)
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(fg)
                            .child("文件与去重"),
                    )
                    .child(
                        Checkbox::new("import-pair-raw")
                            .label("同时处理配对 RAW 与 XMP")
                            .checked(self.pair_raw_and_xmp)
                            .disabled(disabled)
                            .on_click(cx.listener(|s, value, window, cx| {
                                s.set_pair_raw_and_xmp(*value, cx);
                                s.focus_grid(window, cx);
                            })),
                    )
                    .child(
                        Checkbox::new("import-skip-duplicates")
                            .label("跳过已导入或内容相同的文件")
                            .checked(self.skip_duplicates)
                            .disabled(disabled)
                            .on_click(cx.listener(|s, value, window, cx| {
                                s.set_skip_duplicates(*value, cx);
                                s.focus_grid(window, cx);
                            })),
                    )
                    .child(
                        Checkbox::new("import-auto-open")
                            .label("完成后自动打开目标目录")
                            .checked(self.auto_open_destination)
                            .disabled(disabled)
                            .on_click(cx.listener(|s, value, window, cx| {
                                s.set_auto_open_destination(*value, cx);
                                s.focus_grid(window, cx);
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("同名不同内容自动加 _1 后缀，绝不覆盖已有文件"),
                    ),
            );

            // ⑤ 计划摘要（仅勾选非空时展示）
            if !self.selected.is_empty() {
                let mut plan_sec = crate::theme::section(cx)
                    .gap_1p5()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(fg)
                                    .child("计划摘要"),
                            )
                            .when(self.plan.computing, |el| {
                                el.child(div().text_xs().text_color(muted).child("计算中…"))
                            }),
                    );

                if let Some(err) = self.plan.error.clone() {
                    plan_sec = plan_sec.child(div().text_xs().text_color(danger).child(err));
                } else if self.dest_input.read(cx).value().trim().is_empty() {
                    plan_sec = plan_sec.child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("选择目标目录后自动计算计划、去重与空间预估"),
                    );
                } else {
                    plan_sec = plan_sec
                        .child(self.render_kv_row(
                            "预计写入",
                            format!(
                                "{} 组 ({} 文件)",
                                self.plan.to_write_groups, self.plan.to_write_files
                            ),
                            fg,
                            cx,
                        ))
                        .child(self.render_kv_row(
                            "预计体积",
                            format_bytes(self.plan.total_bytes),
                            fg,
                            cx,
                        ))
                        .when(self.plan.duplicate_count > 0, |el| {
                            el.child(self.render_kv_row(
                                "跳过重复",
                                format!("{} 个", self.plan.duplicate_count),
                                muted,
                                cx,
                            ))
                        })
                        .when(self.plan.conflict_rename_count > 0, |el| {
                            el.child(self.render_kv_row(
                                "同名改名",
                                format!("{} 个", self.plan.conflict_rename_count),
                                warning,
                                cx,
                            ))
                        })
                        .when(self.plan.skipped_symlink_count > 0, |el| {
                            el.child(self.render_kv_row(
                                "跳过软链接",
                                format!("{} 个", self.plan.skipped_symlink_count),
                                warning,
                                cx,
                            ))
                        });
                }
                content = content.child(plan_sec);
            }
        }

        div()
            .w(right_w)
            .flex_shrink_0()
            .h_full()
            .bg(sidebar_bg)
            .border_l(BORDER_WIDTH)
            .border_color(border)
            .child(scroll_area_v("import-options", &self.options_scroll, content))
            .into_any_element()
    }

    fn render_kv_row(
        &self,
        label: &'static str,
        value: String,
        value_color: Hsla,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .child(div().text_xs().text_color(theme.muted_foreground).child(label))
            .child(
                div()
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .text_color(value_color)
                    .child(value),
            )
            .into_any_element()
    }

    fn render_completion_card(
        &self,
        summary: &ImportCompletionSummary,
        surface: Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sem = semantic_colors(cx);
        let theme = cx.theme();
        let border = theme.border;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let success = sem.verified;
        let warning = sem.review;
        let danger = sem.reject;
        let radius = theme.radius;

        let is_clean_success = !summary.cancelled && !summary.has_failures();
        let title = if summary.cancelled {
            "导入已取消"
        } else if summary.has_failures() {
            "导入完成（含失败项）"
        } else {
            "导入已完成"
        };
        let title_color = if is_clean_success { success } else { warning };
        let status_icon = if is_clean_success {
            SharedIconName::Check
        } else {
            SharedIconName::TriangleAlert
        };

        let mut card = v_flex()
            .id("import-results-summary")
            .test_support()
            .w_full()
            .p_2p5()
            .gap_2()
            .rounded(radius)
            .bg(surface)
            .border(BORDER_WIDTH)
            .border_color(title_color.opacity(0.45))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(status_icon)
                                    .size(px(14.))
                                    .text_color(title_color),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(title_color)
                                    .child(title),
                            ),
                    )
                    .child(
                        Button::new("import-dismiss-results")
                            .xsmall()
                            .ghost()
                            .label("收起")
                            .on_click(cx.listener(|s, _, window, cx| {
                                s.dismiss_results(cx);
                                s.focus_grid(window, cx);
                            })),
                    ),
            )
            .child(self.render_kv_row(
                "成功处理",
                format!("{} 个文件", summary.succeeded_files),
                success,
                cx,
            ))
            .when(summary.skipped_duplicates > 0, |el| {
                el.child(self.render_kv_row(
                    "跳过重复",
                    format!("{} 个", summary.skipped_duplicates),
                    muted,
                    cx,
                ))
            })
            .child(self.render_kv_row(
                "传输体积",
                format_bytes(summary.transferred_bytes),
                fg,
                cx,
            ));

        // 严格守卫：仅真正存在失败项时才渲染失败标题与明细
        if summary.has_failures() {
            let extra = summary.failed.len().saturating_sub(30);
            card = card.child(
                v_flex()
                    .id("import-failures-section")
                    .test_support()
                    .w_full()
                    .pt_2()
                    .gap_1p5()
                    .border_t(BORDER_WIDTH)
                    .border_color(border)
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(danger)
                            .child(format!("失败明细 ({})", summary.failed.len())),
                    )
                    .children(summary.failed.iter().take(30).map(|item| {
                        div()
                            .text_xs()
                            .text_color(danger)
                            .child(format!("{}：{}", item.display_name, item.reason))
                    }))
                    .when(extra > 0, |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(format!("另有 {extra} 项未展开，请复制明细查看完整列表")),
                        )
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .pt_1()
                            .gap_2()
                            .child(
                                Button::new("import-retry-failed")
                                    .xsmall()
                                    .secondary()
                                    .label("重试失败项")
                                    .on_click(cx.listener(|s, _, _, cx| s.retry_failed(cx))),
                            )
                            .child(
                                Button::new("import-copy-failures")
                                    .xsmall()
                                    .ghost()
                                    .label("复制明细")
                                    .on_click(cx.listener(|s, _, _, cx| s.copy_failure_log(cx))),
                            ),
                    ),
            );
        }

        card.into_any_element()
    }

    // ── 5. 底部固定区：实时进度条带 / 移动确认条 + 单槽 Footer（零 O(N)） ──

    fn render_bottom_dock(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let warning = theme.warning;
        let danger = theme.danger;
        let success = theme.success;
        let mono = theme.mono_font_family.clone();

        let notice = self.footer_notice(cx);
        let notice_color = match notice.tone {
            NoticeTone::Muted => muted,
            NoticeTone::Warning => warning,
            NoticeTone::Danger => danger,
            NoticeTone::Success => success,
        };

        let active_progress: Option<(&ImportProgressView, bool)> = match &self.phase {
            ImportPhase::Running(p) => Some((p, false)),
            ImportPhase::Cancelling(p) => Some((p, true)),
            _ => None,
        };
        let confirm_move = matches!(self.phase, ImportPhase::ConfirmMove);
        let can_open_target = matches!(
            &self.phase,
            ImportPhase::Finished(summary) if summary.can_open_destination()
        );
        let has_paired_files = self.selected_file_count > self.selected.len();
        let submit_label = match &self.phase {
            ImportPhase::Running(p) | ImportPhase::Cancelling(p) => {
                format!("{} / {}", p.done_files, p.total_files)
            }
            _ if has_paired_files => format!("{} {} 组", self.mode.label(), self.selected.len()),
            _ => format!("{} {} 张", self.mode.label(), self.selected.len()),
        };

        let footer_sub_text = if active_progress.is_some() {
            "写入期间请勿拔出存储卡，完成后可在主工作区按 Ctrl+Z 撤销".to_string()
        } else {
            notice.text
        };
        let footer_sub_color = if active_progress.is_some() {
            muted
        } else {
            notice_color
        };

        let stats_text = if has_paired_files {
            format!(
                "已选 {} / {} 组  {} 个文件  {}",
                self.selected.len(),
                self.photos.len(),
                self.selected_file_count,
                format_bytes(self.selected_bytes)
            )
        } else {
            format!(
                "已选 {} / {} 张  {}",
                self.selected.len(),
                self.photos.len(),
                format_bytes(self.selected_bytes)
            )
        };

        v_flex()
            .w_full()
            .flex_shrink_0()
            .bg(theme.sidebar)
            // 执行中固定进度条带（永不滚出视口）
            .when_some(active_progress, |el, (progress, cancelling)| {
                el.child(self.render_progress_strip(progress, cancelling, cx))
            })
            // 移动二次确认警示条
            .when(confirm_move, |el| {
                el.child(
                    h_flex()
                        .w_full()
                        .px_4()
                        .py_2p5()
                        .gap_3()
                        .items_center()
                        .bg(warning.opacity(0.12))
                        .border_t(BORDER_WIDTH)
                        .border_color(warning.opacity(0.35))
                        .child(
                            Icon::new(SharedIconName::TriangleAlert)
                                .size(px(15.))
                                .text_color(warning),
                        )
                        .child(div().flex_1().min_w_0().text_xs().text_color(fg).child(
                            format!(
                                "确认移动勾选的 {} 组照片（{} 个文件）？成功后源文件将离开来源位置。",
                                self.selected.len(),
                                self.selected_file_count
                            ),
                        ))
                        .child(
                            Button::new("import-back-from-confirm")
                                .small()
                                .ghost()
                                .label("返回")
                                .on_click(cx.listener(|s, _, window, cx| {
                                    s.cancel_move_confirm(cx);
                                    s.focus_grid(window, cx);
                                })),
                        )
                        .child(
                            Button::new("import-confirm-move")
                                .small()
                                .danger()
                                .label("确认移动")
                                .on_click(cx.listener(|s, _, _, cx| s.confirm_move(cx))),
                        ),
                )
            })
            // 底部主 Footer（单行等宽统计 + 单槽提示 + 操作按钮，无冗余关闭按钮）
            .child(
                h_flex()
                    .w_full()
                    .min_h(px(54.))
                    .items_center()
                    .px_4()
                    .py_2()
                    .gap_3()
                    .border_t(BORDER_WIDTH)
                    .border_color(border)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div()
                                    .font_family(mono)
                                    .text_xs()
                                    .font_medium()
                                    .text_color(fg)
                                    .truncate()
                                    .child(stats_text),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(footer_sub_color)
                                    .truncate()
                                    .child(footer_sub_text),
                            ),
                    )
                    .when(can_open_target, |el| {
                        el.child(
                            Button::new("import-open-target")
                                .small()
                                .secondary()
                                .icon(SharedIconName::FolderOpen)
                                .label("打开目标")
                                .on_click(cx.listener(|s, _, window, cx| {
                                    s.open_completed_destination(window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("import-submit")
                            .small()
                            .primary()
                            .label(submit_label)
                            .disabled(!self.can_submit(cx))
                            .on_click(cx.listener(|s, _, window, cx| s.submit(window, cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_progress_strip(
        &self,
        progress: &ImportProgressView,
        cancelling: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let warning = theme.warning;
        let mono = theme.mono_font_family.clone();
        let pct = progress.percent();

        let mut metrics = vec![
            format!("{} / {}", progress.done_files, progress.total_files),
            format!(
                "{} / {}",
                format_bytes(progress.done_bytes),
                format_bytes(progress.total_bytes)
            ),
            format!("{pct:.0}%"),
        ];
        if let Some(speed) = format_speed(progress.speed_bps) {
            metrics.push(speed);
        }
        if let Some(eta) = format_eta(progress.eta_secs) {
            metrics.push(eta);
        }

        let current_label = if cancelling {
            "正在安全停止，等待当前文件落盘…".to_string()
        } else if progress.current_file.is_empty() {
            format!("正在{}照片…", self.mode.label())
        } else {
            format!("正在{} {}", self.mode.label(), progress.current_file)
        };

        v_flex()
            .id("import-progress-strip")
            .test_support()
            .w_full()
            .flex_shrink_0()
            .px_4()
            .py_2()
            .gap_1p5()
            .bg(theme.popover)
            .border_t(BORDER_WIDTH)
            .border_color(border)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(if cancelling { warning } else { fg })
                            .child(current_label),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .font_family(mono)
                                    .text_xs()
                                    .text_color(muted)
                                    .child(metrics.join("  ")),
                            )
                            .child(
                                Button::new("import-cancel")
                                    .xsmall()
                                    .secondary()
                                    .disabled(cancelling)
                                    .label(if cancelling { "正在停止…" } else { "停止" })
                                    .on_click(cx.listener(|s, _, _, cx| s.cancel_import(cx))),
                            ),
                    ),
            )
            .child(Progress::new("import-progress").value(pct))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        GRID_GAP, GRID_PAD_X, fit_in_rect, fit_thumbnail, format_eta, format_speed,
        import_thumbnail_edge,
    };

    #[test]
    fn test_fit_thumbnail_keeps_ratio_and_stays_inside_preview() {
        for size in [(320, 240), (240, 320), (480, 240), (100, 100)] {
            let (width, height) = fit_thumbnail(373.0, size);
            assert!(
                width <= 373.0 + 0.01 && height <= 373.0 + 0.01,
                "{size:?} 超出预览区"
            );
            assert!(
                (width - 373.0).abs() < 0.01 || (height - 373.0).abs() < 0.01,
                "{size:?} 没铺满"
            );
            assert!(
                (width / height - size.0 as f32 / size.1 as f32).abs() < 0.001,
                "{size:?} 比例不保"
            );
        }
    }

    #[test]
    fn test_fit_in_rect_covers_portrait_landscape_and_degenerate_viewports() {
        // 宽屏舞台放竖图：高贴满 500，宽按 2:3 缩放为 333.33
        let (w, h) = fit_in_rect((800.0, 500.0), (2000, 3000));
        assert!((h - 500.0).abs() < 0.01);
        assert!((w - 500.0 * 2.0 / 3.0).abs() < 0.05);
        assert!(w <= 800.0);

        // 窄舞台放超宽图：宽贴满 600，高按 2:1 缩放为 300
        let (w, h) = fit_in_rect((600.0, 500.0), (4000, 2000));
        assert!((w - 600.0).abs() < 0.01);
        assert!((h - 300.0).abs() < 0.01);

        // 零或负尺寸安全兜底
        assert_eq!(fit_in_rect((0.0, 500.0), (320, 240)), (1.0, 1.0));
        assert_eq!(fit_in_rect((800.0, -1.0), (320, 240)), (1.0, 1.0));
    }

    #[test]
    fn test_import_thumbnail_edge_fits_viewport_across_columns() {
        for viewport in [400.0, 780.0, 950.0, 1500.0] {
            for columns in 2..=6 {
                let edge = import_thumbnail_edge(viewport, columns);
                let total_row =
                    edge * columns as f32 + (columns - 1) as f32 * GRID_GAP + GRID_PAD_X * 2.0;
                assert!(
                    total_row <= viewport + 0.01,
                    "总宽不应超出视口：{total_row} > {viewport}"
                );
                assert!(
                    viewport - total_row <= columns as f32 + 0.01,
                    "地板舍入损耗应小于列数：{total_row} vs {viewport}"
                );
            }
        }
        assert!(import_thumbnail_edge(1500.0, 4) > import_thumbnail_edge(780.0, 4));
        assert!(import_thumbnail_edge(950.0, 3) > import_thumbnail_edge(950.0, 5));
    }

    #[test]
    fn test_import_thumbnail_edge_unlaid_out_viewport_is_positive() {
        assert_eq!(import_thumbnail_edge(0.0, 4), 1.0);
        assert_eq!(import_thumbnail_edge(10.0, 4), 1.0);
    }

    #[test]
    fn test_format_speed_and_eta_helpers() {
        assert_eq!(format_speed(0.0), None);
        assert_eq!(format_speed(500.0), None);
        assert_eq!(format_speed(52.5 * 1024.0 * 1024.0).as_deref(), Some("52.5 MB/s"));
        assert_eq!(format_eta(None), None);
        assert_eq!(format_eta(Some(18)).as_deref(), Some("剩余约 18 秒"));
        assert_eq!(format_eta(Some(125)).as_deref(), Some("剩余约 2 分 05 秒"));
        assert_eq!(format_eta(Some(3665)).as_deref(), Some("剩余约 1 时 01 分"));
    }
}
