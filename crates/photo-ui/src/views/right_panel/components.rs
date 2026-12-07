//! 右侧边栏共享视觉原语（极简暗房风格：0.5px 细线、全色走 `cx.theme()`、最小 12px、零中点 `·`、零阴影、零左彩条）。
//!
//! 供右栏 4 个面板（信息 / 调整 / 校核 / 保存）共用，确保容器高度、贴边滚动条、
//! 分区节奏、分段切换器、列表行、键值行、空态与多选上下文完全一致。

use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, ClickEvent, Div, Hsla, IntoElement, ScrollHandle, SharedString,
    TestSupportExt as _, Window, div, prelude::*, px,
};

use crate::views::scroll_area::scroll_area_v;

/// 右栏统一发丝边框宽度（0.5px）。
pub const RP_BORDER_WIDTH: f32 = 0.5;

/// 分段控制器内部选中滑块圆角（外框 `theme.radius = 4px` 内缩 `1px` 几何内角，仅此处集中定义）。
const RP_SEGMENT_INNER_RADIUS: f32 = 3.0;

/// 右栏统一三段式容器壳：可选固定顶栏 + 贴右缘纵向滚区 + 可选固定底栏。
///
/// - `DockPanel::render_body` 不再额外包外层 padding；
/// - 滚动条贴面板右缘，内层滚动内容统一 `px_3() py_2p5()`；
/// - 支持继续链式挂接 `.key_context(...)` / `.track_focus(...)` / `.on_mouse_down(...)`。
pub fn rp_shell<E: IntoElement>(
    panel_id: &'static str,
    scroll_id: &'static str,
    scroll_handle: &ScrollHandle,
    sticky_top: Option<AnyElement>,
    body: E,
    sticky_footer: Option<AnyElement>,
    cx: &App,
) -> impl IntoElement + Styled + ParentElement + InteractiveElement + StatefulInteractiveElement + use<E> {
    let theme = cx.theme();
    let border_subtle = theme.border.opacity(0.6);
    let sidebar_bg = theme.sidebar;

    v_flex()
        .id(panel_id)
        .test_support()
        .size_full()
        .min_h(px(0.))
        .when_some(sticky_top, |shell, top| {
            shell.child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .px_3()
                    .py_2()
                    .border_b(px(RP_BORDER_WIDTH))
                    .border_color(border_subtle)
                    .child(top),
            )
        })
        .child(
            div()
                .flex_1()
                .w_full()
                .min_h(px(0.))
                .child(scroll_area_v(
                    scroll_id,
                    scroll_handle,
                    div().w_full().px_3().py_2p5().child(body),
                )),
        )
        .when_some(sticky_footer, |shell, footer| {
            shell.child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .px_3()
                    .py_2()
                    .bg(sidebar_bg)
                    .border_t(px(RP_BORDER_WIDTH))
                    .border_color(border_subtle)
                    .child(footer),
            )
        })
}

/// 右栏滚动正文主干纵列：统一 `w_full()` + `gap_3()`（12px）分区节奏。
pub fn rp_body() -> Div {
    v_flex().w_full().gap_3()
}

/// 右栏首段分区（无顶线，避免与 Dock Tab 底线重叠）。
pub fn rp_section_first() -> Div {
    v_flex().w_full().gap_1p5()
}

/// 右栏常规分区：0.5px 柔和顶线 + `pt_2p5()` + `gap_1p5()`。
pub fn rp_section(cx: &App) -> Div {
    v_flex()
        .w_full()
        .pt_2p5()
        .gap_1p5()
        .border_t(px(RP_BORDER_WIDTH))
        .border_color(cx.theme().border.opacity(0.6))
}

/// 右栏分区标题行：左侧 12px `font_semibold` 前景色，右侧可选操作按钮或状态 Tag。
pub fn rp_section_header(
    title: impl Into<SharedString>,
    trailing: Option<AnyElement>,
    cx: &App,
) -> Div {
    let fg = cx.theme().foreground;
    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .min_w(px(0.))
                .truncate()
                .text_xs()
                .font_semibold()
                .text_color(fg)
                .child(title.into()),
        )
        .when_some(trailing, |row, right| {
            row.child(h_flex().flex_shrink_0().items_center().gap_1().child(right))
        })
}

/// 右栏线性分段控制器单项配置。
pub struct SegmentedItem {
    pub id: SharedString,
    pub label: SharedString,
    pub active: bool,
    pub disabled: bool,
    pub tooltip: Option<SharedString>,
    pub on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
}

impl SegmentedItem {
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        active: bool,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            active,
            disabled: false,
            tooltip: None,
            on_click: None,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn tooltip(mut self, tip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tip.into());
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

/// 右栏统一线性分段控制器：0.5px 外框与激活滑块、零硬编码色、240px 宽度不溢出。
pub fn rp_segmented(items: Vec<SegmentedItem>, cx: &App) -> Div {
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let popover = theme.popover;
    let border = theme.border;
    let transparent_border = border.opacity(0.0);
    let tab_bar = theme.tab_bar;
    let radius = theme.radius;

    h_flex()
        .w_full()
        .p(px(2.))
        .gap(px(2.))
        .rounded(radius)
        .bg(tab_bar)
        .border(px(RP_BORDER_WIDTH))
        .border_color(border)
        .children(items.into_iter().map(move |item| {
            let active = item.active;
            let disabled = item.disabled;
            let handler = item.on_click;
            let tip = item.tooltip;

            div()
                .id(item.id)
                .test_support()
                .flex_1()
                .min_w(px(0.))
                .px_1p5()
                .py_1()
                .rounded(px(RP_SEGMENT_INNER_RADIUS))
                .border(px(RP_BORDER_WIDTH))
                .text_xs()
                .text_center()
                .truncate()
                .when(active, |d| {
                    d.bg(popover)
                        .text_color(fg)
                        .font_medium()
                        .border_color(border)
                })
                .when(!active, |d| {
                    d.border_color(transparent_border).text_color(muted)
                })
                .when(disabled, |d| d.opacity(0.45))
                .when_some(tip, |d, t| {
                    d.tooltip(move |window, cx| Tooltip::new(t.clone()).build(window, cx))
                })
                .when(!disabled, |d| {
                    let d = d
                        .cursor_pointer()
                        .when(!active, |d| d.hover(move |s| s.text_color(fg)));
                    if let Some(f) = handler {
                        d.on_click(move |ev, window, cx| f(ev, window, cx))
                    } else {
                        d
                    }
                })
                .child(item.label)
        }))
}

/// 右栏紧凑键值行：左侧弱灰标签，右侧数值（支持等宽字体与截断）。
pub fn rp_kv_row(
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
    value_color: Option<Hsla>,
    mono: bool,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    let val_color = value_color.unwrap_or(theme.foreground);
    let mono_font = theme.mono_font_family.clone();

    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex_shrink_0()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(label.into()),
        )
        .child(
            div()
                .min_w(px(0.))
                .truncate()
                .text_xs()
                .text_color(val_color)
                .when(mono, |d| d.font_family(mono_font))
                .child(value.into()),
        )
}

/// 带悬停完整值 tooltip 的紧凑键值行（用于可能截断的长值，如镜头/机身/GPS）。
pub fn rp_kv_row_with_tooltip(
    value_id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
    value_color: Option<Hsla>,
    mono: bool,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    let val_color = value_color.unwrap_or(theme.foreground);
    let mono_font = theme.mono_font_family.clone();
    let val_str: SharedString = value.into();
    let tip_str = val_str.clone();

    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex_shrink_0()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(label.into()),
        )
        .child(
            div()
                .id(value_id.into())
                .min_w(px(0.))
                .truncate()
                .text_xs()
                .text_color(val_color)
                .when(mono, |d| d.font_family(mono_font))
                .tooltip(move |window, cx| Tooltip::new(tip_str.clone()).build(window, cx))
                .child(val_str),
        )
}

/// 右栏内嵌数据盒：0.5px 边框 + `theme.radius` + 柔和次级表面（无阴影、无左彩条）。
pub fn rp_inset_box(cx: &App) -> Div {
    let theme = cx.theme();
    v_flex()
        .w_full()
        .rounded(theme.radius)
        .bg(theme.muted.opacity(0.35))
        .border(px(RP_BORDER_WIDTH))
        .border_color(theme.border.opacity(0.6))
}

/// 右栏可点击列表行：0.5px 边框 + `theme.radius` + 选中/悬浮反馈 + `test_support()`。
pub fn rp_list_row<S: Into<SharedString>>(
    id: S,
    selected: bool,
    cx: &App,
) -> impl IntoElement + Styled + ParentElement + InteractiveElement + StatefulInteractiveElement + use<S> {
    let theme = cx.theme();
    let hover_bg = theme.list_hover;

    h_flex()
        .id(id.into())
        .test_support()
        .w_full()
        .items_center()
        .justify_between()
        .gap_1p5()
        .px_2()
        .py_1()
        .rounded(theme.radius)
        .cursor_pointer()
        .border(px(RP_BORDER_WIDTH))
        .border_color(if selected {
            theme.primary
        } else {
            theme.border.opacity(0.6)
        })
        .bg(if selected {
            theme.selection
        } else {
            theme.popover
        })
        .hover(move |el| el.bg(hover_bg))
}

/// 右栏统一全高居中空态，可选附带一枚引导操作按钮（支持继续挂接 `key_context` / `track_focus`）。
pub fn rp_empty_state<S: Into<SharedString>>(
    id: &'static str,
    message: S,
    action: Option<AnyElement>,
    cx: &App,
) -> impl IntoElement + Styled + ParentElement + InteractiveElement + StatefulInteractiveElement + use<S> {
    let muted = cx.theme().muted_foreground;

    v_flex()
        .id(id)
        .test_support()
        .size_full()
        .min_h(px(0.))
        .px_4()
        .gap_2()
        .items_center()
        .justify_center()
        .child(
            div()
                .text_xs()
                .text_color(muted)
                .text_center()
                .child(message.into()),
        )
        .when_some(action, |col, btn| col.child(btn))
}

/// 多选态顶部上下文提示条（`selected_count > 1` 时供信息/调整面板 `sticky_top` 使用）。
pub fn rp_multi_select_banner(selected_count: usize, cx: &App) -> AnyElement {
    let theme = cx.theme();

    h_flex()
        .id("rp-multi-select-banner")
        .test_support()
        .w_full()
        .items_center()
        .justify_between()
        .gap_1p5()
        .px_2()
        .py_1()
        .rounded(theme.radius)
        .bg(theme.selection)
        .border(px(RP_BORDER_WIDTH))
        .border_color(theme.border.opacity(0.6))
        .child(
            div()
                .text_xs()
                .font_medium()
                .text_color(theme.foreground)
                .child(format!("已选 {selected_count} 张")),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("编辑应用于全部"),
        )
        .into_any_element()
}

/// 只读紧凑关键词标签流（普通分类中性标签，0.5px 边框，零中点 `·`）。
pub fn rp_keyword_chips(keywords: &[String], cx: &App) -> Div {
    let theme = cx.theme();
    let fg = theme.foreground;
    let bg = theme.muted.opacity(0.45);
    let border = theme.border.opacity(0.6);
    let radius = theme.radius;

    h_flex()
        .w_full()
        .flex_wrap()
        .gap_1()
        .children(keywords.iter().map(move |kw| {
            div()
                .px_1p5()
                .py(px(1.))
                .rounded(radius)
                .bg(bg)
                .border(px(RP_BORDER_WIDTH))
                .border_color(border)
                .text_xs()
                .text_color(fg)
                .child(kw.clone())
        }))
}

/// 中性等宽微标签（格式标记 / 滑杆数值芯片 / 键位提示；0.5px 边框，12px）。
pub fn rp_mono_badge(
    text: impl Into<SharedString>,
    text_color: Option<Hsla>,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    div()
        .flex_shrink_0()
        .px_1p5()
        .py(px(1.))
        .rounded(theme.radius)
        .bg(theme.muted.opacity(0.5))
        .border(px(RP_BORDER_WIDTH))
        .border_color(theme.border.opacity(0.6))
        .font_family(theme.mono_font_family.clone())
        .text_xs()
        .text_color(text_color.unwrap_or(theme.muted_foreground))
        .child(text.into())
}
