//! 顶栏组件（对应 §9.1）。
//!
//! 40px 高极简工具栏：
//! - 左：左栏显隐 + 目录名与项数 + 导入入口
//! - 中：网格 / 单张 / 统计 分段控制器
//! - 右：任务进度 + 全部识别 + 导出 + 刷新 + 熄灯 + 右栏显隐 + 设置

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
};
use gpui_kit::{ClickEvent, Context, IntoElement, Window, div, prelude::*, px};

use crate::actions::{
    OpenImport, OpenSettings, RecognizeAllUnrecognized, Rescan, Stats, ToggleLeftPanel,
    ToggleLightsOut, ToggleRightPanel,
};
use crate::state::{AppState, ViewMode};

pub fn render_header(
    state: &AppState,
    _window: &mut Window,
    cx: &mut Context<AppState>,
) -> impl IntoElement {
    let dir_name = state
        .current_dir
        .as_ref()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "未打开目录".to_string());

    let total_count = state.items.len();
    let filtered_count = state.display_order.len();
    let count_text = if filtered_count < total_count {
        format!("{filtered_count} / {total_count}")
    } else {
        format!("{total_count}")
    };

    // 「全部识别」按钮：作用口径与 Ctrl+B（RecognizeAllUnrecognized）完全一致
    let unrecognized_count = state
        .items
        .iter()
        .filter(|m| m.recognition_status.is_none())
        .count();
    let (recognize_label, recognize_disabled, recognize_tip) = if state.is_recognizing {
        ("识别中…".to_string(), true, "批量识别进行中（状态栏可取消）")
    } else if unrecognized_count > 0 {
        (
            format!("全部识别 {unrecognized_count}"),
            false,
            "识别当前目录全部未识别照片（Ctrl+B）；连已识别的一起重跑用 Ctrl+Shift+B",
        )
    } else if state.items.is_empty() {
        ("全部识别".to_string(), true, "当前目录还没有照片")
    } else {
        (
            "全部已识别".to_string(),
            true,
            "没有未识别的照片；要全部重跑用 Ctrl+Shift+B",
        )
    };

    let theme = cx.theme();

    h_flex()
        .w_full()
        .h(px(40.))
        .items_center()
        .justify_between()
        .px_3()
        .bg(theme.title_bar)
        .border_b_1()
        .border_color(theme.border)
        // ── 左侧：左栏显隐 + 目录名 + 数量 + 导入 ──
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .flex_1()
                .min_w(px(0.))
                .child(
                    Button::new("header-toggle-left")
                        .ghost()
                        .small()
                        .icon(IconName::PanelLeft)
                        .tooltip("切换左侧栏 (Ctrl+[)")
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(ToggleLeftPanel), cx);
                        }),
                )
                .child(
                    div()
                        .min_w(px(0.))
                        .truncate()
                        .font_medium()
                        .text_sm()
                        .text_color(theme.foreground)
                        .child(dir_name),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(count_text),
                )
                .child(div().w(px(1.)).h(px(14.)).bg(theme.border))
                .child(
                    Button::new("open-import")
                        .small()
                        .ghost()
                        .label("导入")
                        .tooltip("复制、移动或添加照片（Ctrl+Shift+I）")
                        .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenImport), cx)),
                ),
        )
        // ── 中间：Linear 风格紧凑分段控制器 ──
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .p(px(2.))
                .gap(px(2.))
                .rounded(theme.radius)
                .bg(theme.tab_bar)
                .border_1()
                .border_color(theme.border)
                .child(render_view_mode_pill(
                    "pill-view-grid",
                    "网格",
                    IconName::LayoutGrid,
                    state.view_mode == ViewMode::Grid,
                    cx.listener(|state, _, _, cx| {
                        state.view_mode = ViewMode::Grid;
                        cx.notify();
                    }),
                    cx,
                ))
                .child(render_view_mode_pill(
                    "pill-view-preview",
                    "单张",
                    IconName::Image,
                    state.view_mode == ViewMode::Preview,
                    cx.listener(|state, _, _, cx| {
                        if state.primary_selected_meta().is_some() {
                            state.view_mode = ViewMode::Preview;
                            state.preview_zoom = 1.0;
                            state.preview_pan = (0.0, 0.0);
                            state.preview_drag_start = None;
                            cx.notify();
                        }
                    }),
                    cx,
                ))
                .child(render_view_mode_pill(
                    "pill-view-stats",
                    "统计",
                    IconName::ChartColumn,
                    state.view_mode == ViewMode::Stats,
                    |_, window, cx| {
                        window.dispatch_action(Box::new(Stats), cx);
                    },
                    cx,
                )),
        )
        // ── 右侧：进度与快捷动作 ──
        .child(
            h_flex()
                .items_center()
                .gap_1()
                .flex_1()
                .justify_end()
                .when(state.is_scanning, |this| {
                    this.child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(Icon::new(IconName::RotateCw).size(px(12.)))
                            .child(
                                state
                                    .scan_stage
                                    .clone()
                                    .unwrap_or_else(|| "扫描中".to_string()),
                            ),
                    )
                })
                .child(
                    Button::new("header-recognize-all")
                        .secondary()
                        .small()
                        .icon(IconName::Sparkles)
                        .disabled(recognize_disabled)
                        .tooltip(recognize_tip)
                        .label(recognize_label)
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(RecognizeAllUnrecognized), cx);
                        }),
                )
                .child(
                    Button::new("header-export")
                        .ghost()
                        .small()
                        .icon(IconName::ExternalLink)
                        .disabled(state.items.is_empty() || state.is_exporting)
                        .tooltip("导出当前筛选结果（Ctrl+E）")
                        .on_click(cx.listener(|state, _, window, cx| {
                            state.open_export_dialog(window, cx);
                        })),
                )
                .child(
                    Button::new("header-rescan")
                        .ghost()
                        .small()
                        .icon(IconName::RotateCw)
                        .disabled(state.is_scanning || state.current_dir.is_none())
                        .tooltip("刷新当前目录 (F5)")
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(Rescan), cx);
                        }),
                )
                .child(
                    Button::new("header-lights-out")
                        .ghost()
                        .small()
                        .icon(if state.lights_out {
                            IconName::Sun
                        } else {
                            IconName::Moon
                        })
                        .selected(state.lights_out)
                        .tooltip(if state.lights_out {
                            "退出熄灯模式 (L)"
                        } else {
                            "熄灯模式：淡出四周界面只看照片 (L)"
                        })
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(ToggleLightsOut), cx);
                        }),
                )
                .child(div().w(px(1.)).h(px(14.)).bg(cx.theme().border))
                .child(
                    Button::new("header-toggle-right")
                        .ghost()
                        .small()
                        .icon(IconName::PanelRight)
                        .tooltip("切换右侧信息栏 (Ctrl+])")
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(ToggleRightPanel), cx);
                        }),
                )
                .child(
                    Button::new("header-settings")
                        .ghost()
                        .small()
                        .icon(IconName::Settings)
                        .tooltip("设置 (Ctrl+,)")
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(OpenSettings), cx);
                        }),
                ),
        )
}

fn render_view_mode_pill(
    id: &'static str,
    label: &'static str,
    icon: IconName,
    is_active: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
    cx: &Context<AppState>,
) -> impl IntoElement {
    let theme = cx.theme();
    h_flex()
        .id(id)
        .items_center()
        .gap_1()
        .px_2p5()
        .py_0p5()
        .rounded(px(3.))
        .cursor_pointer()
        .text_xs()
        .when(is_active, |this| {
            this.bg(theme.popover)
                .text_color(theme.foreground)
                .font_medium()
                .border_1()
                .border_color(theme.border)
        })
        .when(!is_active, |this| {
            this.border_1()
                .border_color(gpui_kit::rgba(0x0000_0000))
                .text_color(theme.muted_foreground)
                .hover(move |s| s.text_color(theme.foreground))
        })
        .child(Icon::new(icon).size(px(13.)))
        .child(label)
        .on_click(on_click)
}
