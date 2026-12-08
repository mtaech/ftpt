//! 标题栏组件（仅客户端装饰窗口启用）。
//!
//! 34px 高，无边框窗口拖拽区：图标 + 产品名 + 窗口控制按钮；0.5px 底部发丝线。

use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme as _, Icon, TitleBar as GpuiTitleBar, h_flex};
use gpui_kit::{Context, IntoElement, Window, div, prelude::*, px};

use crate::state::AppState;
use crate::theme::BORDER_WIDTH;

pub fn render_title_bar(
    _state: &AppState,
    _window: &mut Window,
    cx: &mut Context<AppState>,
) -> impl IntoElement {
    let theme = cx.theme();
    GpuiTitleBar::new().child(
        h_flex()
            .w_full()
            .h(px(34.))
            .items_center()
            .px_3()
            .bg(theme.title_bar)
            .border_b(BORDER_WIDTH)
            .border_color(theme.border)
            .text_xs()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(IconName::Aperture)
                            .size(px(14.))
                            .text_color(theme.primary),
                    )
                    .child(
                        div()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child("Photo Tool"),
                    ),
            ),
    )
}
