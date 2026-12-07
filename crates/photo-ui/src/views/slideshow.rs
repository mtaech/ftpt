//! 幻灯片视图组件（对应 §3.3、§5.3 与 §5.6）。
//!
//! - 全屏单图展示，纯净暗底
//! - 自动播放（3s 间隔），空格键暂停/继续
//! - ← / → 切张并重置计时
//! - 1–5 星评分仅作用于当前展示张
//! - Esc / G 返回来源视图

use gpui_kit::component::{
    ActiveTheme as _, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
};
use gpui_kit::{Context, IntoElement, Window, div, img, prelude::*, px};

use crate::actions::{Escape, Next, Prev, TogglePlay};
use crate::image::source_file_of;
use crate::state::AppState;
use crate::state::engine_ops::load_preview_image;

pub fn render_slideshow(
    state: &mut AppState,
    _window: &mut Window,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let canvas = crate::theme::viewing_canvas_style(state.app_config.viewing_background, cx);
    let total_count = state.display_order.len();
    if total_count == 0 {
        return div()
            .w_full()
            .h_full()
            .bg(canvas.bg)
            .flex()
            .items_center()
            .justify_center()
            .text_sm()
            .text_color(canvas.ink_muted)
            .child("当前无照片可播放")
            .into_any_element();
    }

    let pos = state.slideshow_pos.min(total_count - 1);
    let item_idx = state.display_order[pos];
    let meta = state.items.get(item_idx).cloned();

    // 优先预热当前及后 2 张幻灯片的缩略图占位
    let upcoming_sources: Vec<photo_domain::SourceFile> = (0..=2)
        .filter_map(|offset| state.display_order.get(pos + offset))
        .filter_map(|&idx| state.items.get(idx))
        .filter_map(source_file_of)
        .filter(|s| !s.format.is_other())
        .collect();
    if !upcoming_sources.is_empty() {
        state.prioritize_sources(upcoming_sources);
    }

    // 与单图预览同源：走 2560 母版（兼顾 RAW 解码且避免 39MP 原图直出泄内存），
    // 母版未就绪时回落到零系统调用的缩略图占位。
    let master = meta.as_ref().and_then(|m| {
        let has_master = state
            .preview_image
            .as_ref()
            .is_some_and(|(p, _)| p == &m.primary_path);
        if !has_master && state.preview_request.as_deref() != Some(m.primary_path.as_str()) {
            if let Some(src) = source_file_of(m).filter(|s| !s.format.is_other()) {
                state.preview_request = Some(m.primary_path.clone());
                load_preview_image(
                    cx.entity().clone(),
                    state.image_manager.clone(),
                    m.primary_path.clone(),
                    src,
                    false,
                    cx,
                );
            }
        }
        state
            .preview_image
            .as_ref()
            .filter(|(p, _)| p == &m.primary_path)
            .map(|(_, image)| image.clone())
    });
    let thumb_path = meta
        .as_ref()
        .and_then(|m| state.image_manager.ready_thumb_for_meta(m));

    let theme = cx.theme();
    let hud_bg = theme.popover.opacity(0.92);
    let hud_border = theme.border;
    let hud_fg = theme.foreground;
    let hud_muted = theme.muted_foreground;
    let hud_success = theme.success;

    div()
        .w_full()
        .h_full()
        .bg(canvas.bg)
        .relative()
        .overflow_hidden()
        // ── 居中展示照片 ──
        .child(
            div()
                .w_full()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .child(if let Some(image) = master {
                    img(image)
                        .size_full()
                        .object_fit(gpui_kit::ObjectFit::Contain)
                        .into_any_element()
                } else if let Some(path) = thumb_path {
                    img(path)
                        .when_some(state.thumb_image_cache.as_ref(), |el, c| el.image_cache(c))
                        .size_full()
                        .object_fit(gpui_kit::ObjectFit::Contain)
                        .into_any_element()
                } else {
                    div().size_full().bg(canvas.tile_well).into_any_element()
                }),
        )
        // ── 悬浮信息与控制栏（跟随当前主题确保按钮与文字高对比） ──
        .child(
            h_flex()
                .absolute()
                .bottom_6()
                .left_0()
                .right_0()
                .justify_center()
                .child(
                    h_flex()
                        .items_center()
                        .gap_3()
                        .px_4()
                        .py_1p5()
                        .rounded(px(6.))
                        .bg(hud_bg)
                        .border_1()
                        .border_color(hud_border)
                        .shadow(crate::theme::floating_toolbar_shadow(cx))
                        .text_xs()
                        // 计数
                        .child(
                            div()
                                .font_family(theme.mono_font_family.clone())
                                .font_medium()
                                .text_color(hud_muted)
                                .child(format!("{}/{}", pos + 1, total_count)),
                        )
                        // 文件名
                        .when_some(meta.as_ref(), |this, m| {
                            let fname = std::path::Path::new(&m.primary_path)
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default();
                            this.child(div().font_medium().text_color(hud_fg).child(fname))
                        })
                        // 物种
                        .when_some(
                            meta.as_ref().and_then(|m| m.taxon_name.as_ref()),
                            |this, name| {
                                this.child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded(px(3.))
                                        .bg(hud_success.opacity(0.16))
                                        .text_color(hud_success)
                                        .child(name.clone()),
                                )
                            },
                        )
                        .child(div().w(px(1.)).h(px(12.)).bg(hud_border))
                        // 上一张 (←)
                        .child(
                            Button::new("prev-slide")
                                .ghost()
                                .xsmall()
                                .icon(IconName::ChevronLeft)
                                .tooltip("上一张 (←)")
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(Prev), cx);
                                }),
                        )
                        // 播放 / 暂停 (空格)
                        .child(
                            Button::new("toggle-play")
                                .ghost()
                                .xsmall()
                                .icon(if state.slideshow_paused {
                                    IconName::Play
                                } else {
                                    IconName::Pause
                                })
                                .tooltip(if state.slideshow_paused {
                                    "播放 (空格)"
                                } else {
                                    "暂停 (空格)"
                                })
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(TogglePlay), cx);
                                }),
                        )
                        // 下一张 (→)
                        .child(
                            Button::new("next-slide")
                                .ghost()
                                .xsmall()
                                .icon(IconName::ChevronRight)
                                .tooltip("下一张 (→)")
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(Next), cx);
                                }),
                        )
                        .child(div().w(px(1.)).h(px(12.)).bg(hud_border))
                        // 退出 (Esc)
                        .child(
                            Button::new("exit-slideshow")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .label("退出")
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(Escape), cx);
                                }),
                        ),
                ),
        )
        .into_any_element()
}
