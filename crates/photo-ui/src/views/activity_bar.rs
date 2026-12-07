use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    v_flex,
};
use gpui_kit::{Context, IntoElement, Window, div, prelude::*, px};

use crate::actions::{OpenDirectory, Stats, ToggleThemeMode, ToggleView};
use crate::state::{AppState, ViewMode};

/// 左侧活动栏（40px 极简工具条）。
pub fn render_left_activity_bar(
    state: &AppState,
    _window: &mut Window,
    cx: &mut Context<AppState>,
) -> impl IntoElement {
    let is_preview = state.view_mode == ViewMode::Preview;
    let is_stats = state.view_mode == ViewMode::Stats;

    v_flex()
        .w(px(40.))
        .h_full()
        .items_center()
        .py_2()
        .gap_1()
        .bg(cx.theme().sidebar)
        .border_r_1()
        .border_color(cx.theme().border)
        .child(render_rail_item(
            "rail-open-dir",
            IconName::FolderOpen,
            "打开目录 (Ctrl+O)",
            false,
            false,
            |_, window, cx| {
                window.dispatch_action(Box::new(OpenDirectory), cx);
            },
            cx,
        ))
        .child(render_rail_item(
            "rail-toggle-preview",
            if is_preview {
                IconName::LayoutGrid
            } else {
                IconName::Image
            },
            if is_preview {
                "返回网格 (G / Esc)"
            } else {
                "单图预览 (G)"
            },
            is_preview,
            false,
            |_, window, cx| {
                window.dispatch_action(Box::new(ToggleView), cx);
            },
            cx,
        ))
        .child(render_rail_item(
            "rail-stats",
            IconName::ChartColumn,
            "物种统计 (T)",
            is_stats,
            false,
            |_, window, cx| {
                window.dispatch_action(Box::new(Stats), cx);
            },
            cx,
        ))
        .child(div().flex_1())
        .child(render_rail_item(
            "rail-toggle-theme",
            if cx.theme().mode.is_dark() {
                IconName::Sun
            } else {
                IconName::Moon
            },
            if cx.theme().mode.is_dark() {
                "切换至浅色模式"
            } else {
                "切换至深色模式"
            },
            false,
            false,
            |_, window, cx| {
                window.dispatch_action(Box::new(ToggleThemeMode), cx);
            },
            cx,
        ))
}

fn render_rail_item(
    id: &'static str,
    icon: IconName,
    tooltip: &'static str,
    is_active: bool,
    disabled: bool,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
    cx: &Context<AppState>,
) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .w(px(30.))
        .h(px(30.))
        .rounded(theme.radius)
        .flex()
        .items_center()
        .justify_center()
        .when(is_active, |this| this.bg(theme.selection))
        .child(
            Button::new(id)
                .ghost()
                .small()
                .icon(icon)
                .selected(is_active)
                .disabled(disabled)
                .tooltip(tooltip)
                .on_click(on_click),
        )
}
