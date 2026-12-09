//! 幻灯片视图组件（对应 §3.3、§5.3 与 §5.6）。
//!
//! - 全屏单图展示，Zone A 校准中性画布
//! - 极简悬浮控制条（0.5px 发丝边框、零模糊、零中点 `·`、斜体拉丁学名、>=12px 字号）
//! - 自动播放（3s 间隔），空格键暂停/继续；← / → 切张；Esc / G 返回来源视图

use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme as _, Icon, StyledExt as _, h_flex, tooltip::Tooltip};
use gpui_kit::{Context, Hsla, IntoElement, Window, div, img, prelude::*, px};
use photo_domain::{Flag, RecognitionStatus};

use crate::actions::{Escape, Next, Prev, TogglePlay};
use crate::image::source_file_of;
use crate::state::AppState;
use crate::state::engine_ops::{load_adjustments, load_preview_image_with_params};
use crate::theme::{
    BORDER_WIDTH, lights_out_floating, semantic_colors, viewing_canvas_style_for,
};

pub fn render_slideshow(
    state: &mut AppState,
    _window: &mut Window,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let lights_out = state.lights_out;
    let canvas = viewing_canvas_style_for(state.app_config.viewing_background, lights_out, cx);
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
                let params = if state.adjust_path.as_deref() == Some(m.primary_path.as_str()) {
                    state.adjust
                } else {
                    load_adjustments(state, &m.primary_path)
                };
                state.preview_request = Some(m.primary_path.clone());
                load_preview_image_with_params(
                    cx.entity().clone(),
                    state.image_manager.clone(),
                    m.primary_path.clone(),
                    src,
                    params,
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
    let sem = semantic_colors(cx);
    let (hud_bg, hud_border, hud_fg, hud_muted, hud_hover): (Hsla, Hsla, Hsla, Hsla, Hsla) =
        if lights_out.is_active() {
            (
                gpui_kit::rgba(0x1416_15eb).into(),
                gpui_kit::rgba(0xffff_ff28).into(),
                gpui_kit::rgba(0xeded_efff).into(),
                gpui_kit::rgba(0xa0a2_a8ff).into(),
                gpui_kit::rgba(0xffff_ff1a).into(),
            )
        } else {
            (
                theme.popover.opacity(0.92),
                theme.border,
                theme.foreground,
                theme.muted_foreground,
                theme.secondary_hover,
            )
        };
    let radius = theme.radius;
    let mono = theme.mono_font_family.clone();

    let species_name = meta.as_ref().and_then(|m| m.taxon_name.clone());
    let latin_name = meta.as_ref().and_then(|m| {
        let primary = m.subjects.first()?;
        let latin = primary.latin_name.trim();
        if !latin.is_empty() && Some(latin) != species_name.as_deref() {
            Some(latin.to_string())
        } else {
            None
        }
    });
    let species_color = match meta.as_ref().and_then(|m| m.recognition_status) {
        Some(RecognitionStatus::NeedsReview) => sem.review,
        _ => sem.verified,
    };
    let flag_badge = meta.as_ref().and_then(|m| match m.flag {
        Some(Flag::Pick) => Some(("入选", sem.pick)),
        Some(Flag::Reject) => Some(("淘汰", sem.reject)),
        None => None,
    });
    let fname = meta.as_ref().map(|m| m.display_name());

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
        // ── 极简悬浮信息与控制栏（0.5px 发丝边框、零模糊、零中点；关灯态隐退、悬停唤醒） ──
        .child(
            h_flex()
                .absolute()
                .bottom_6()
                .left_0()
                .right_0()
                .justify_center()
                .px_4()
                .child(lights_out_floating(
                    "lights-out-hud-slideshow",
                    h_flex()
                        .max_w(px(640.))
                        .items_center()
                        .gap_2p5()
                        .px_3()
                        .py_1p5()
                        .rounded(px(6.))
                        .bg(hud_bg)
                        .border(BORDER_WIDTH)
                        .border_color(hud_border)
                        .shadow(crate::theme::floating_toolbar_shadow(cx))
                        .text_xs()
                        // 计数
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(mono)
                                .font_medium()
                                .text_color(hud_muted)
                                .child(format!("{}/{}", pos + 1, total_count)),
                        )
                        // 物种中文名 + 斜体拉丁学名（未识别时回落文件名）
                        .when_some(species_name.clone(), |this, name| {
                            this.child(
                                h_flex()
                                    .min_w(px(0.))
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px_1p5()
                                            .py(px(1.))
                                            .rounded(px(3.))
                                            .bg(species_color.opacity(0.14))
                                            .border(BORDER_WIDTH)
                                            .border_color(species_color.opacity(0.38))
                                            .font_medium()
                                            .text_color(species_color)
                                            .child(name),
                                    )
                                    .when_some(latin_name.clone(), |row, latin| {
                                        row.child(
                                            div()
                                                .min_w(px(0.))
                                                .max_w(px(160.))
                                                .truncate()
                                                .italic()
                                                .text_xs()
                                                .text_color(hud_muted)
                                                .child(latin),
                                        )
                                    }),
                            )
                        })
                        .when(species_name.is_none(), |this| {
                            this.when_some(fname.clone(), |row, name| {
                                row.child(
                                    div()
                                        .min_w(px(0.))
                                        .max_w(px(180.))
                                        .truncate()
                                        .font_medium()
                                        .text_color(hud_fg)
                                        .child(name),
                                )
                            })
                        })
                        .when_some(flag_badge, |this, (label, color)| {
                            this.child(
                                div()
                                    .flex_shrink_0()
                                    .px_1p5()
                                    .py(px(1.))
                                    .rounded(px(3.))
                                    .bg(color.opacity(0.14))
                                    .border(BORDER_WIDTH)
                                    .border_color(color.opacity(0.38))
                                    .text_xs()
                                    .text_color(color)
                                    .child(label),
                            )
                        })
                        .child(div().flex_shrink_0().w(BORDER_WIDTH).h(px(14.)).bg(hud_border))
                        // 上一张 (←)
                        .child(
                            div()
                                .id("prev-slide")
                                .w(px(22.))
                                .h(px(22.))
                                .rounded(radius)
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hud_hover))
                                .tooltip(|window, cx| Tooltip::new("上一张 (←)").build(window, cx))
                                .child(Icon::new(IconName::ChevronLeft).size(px(13.)).text_color(hud_fg))
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(Prev), cx);
                                }),
                        )
                        // 播放 / 暂停 (空格)
                        .child({
                            let paused = state.slideshow_paused;
                            div()
                                .id("toggle-play")
                                .w(px(22.))
                                .h(px(22.))
                                .rounded(radius)
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hud_hover))
                                .tooltip(move |window, cx| {
                                    Tooltip::new(if paused {
                                        "播放 (空格)"
                                    } else {
                                        "暂停 (空格)"
                                    })
                                    .build(window, cx)
                                })
                                .child(
                                    Icon::new(if paused {
                                        IconName::Play
                                    } else {
                                        IconName::Pause
                                    })
                                    .size(px(13.))
                                    .text_color(hud_fg),
                                )
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(TogglePlay), cx);
                                })
                        })
                        // 下一张 (→)
                        .child(
                            div()
                                .id("next-slide")
                                .w(px(22.))
                                .h(px(22.))
                                .rounded(radius)
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hud_hover))
                                .tooltip(|window, cx| Tooltip::new("下一张 (→)").build(window, cx))
                                .child(
                                    Icon::new(IconName::ChevronRight)
                                        .size(px(13.))
                                        .text_color(hud_fg),
                                )
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(Next), cx);
                                }),
                        )
                        .child(div().flex_shrink_0().w(BORDER_WIDTH).h(px(14.)).bg(hud_border))
                        // 退出 (Esc)
                        .child(
                            h_flex()
                                .id("exit-slideshow")
                                .h(px(22.))
                                .px_1p5()
                                .gap_1()
                                .items_center()
                                .rounded(radius)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hud_hover))
                                .text_color(hud_fg)
                                .tooltip(|window, cx| Tooltip::new("退出幻灯片 (Esc)").build(window, cx))
                                .child(Icon::new(IconName::X).size(px(12.)).text_color(hud_fg))
                                .child("退出")
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(Escape), cx);
                                }),
                        ),
                    lights_out,
                )),
        )
        .into_any_element()
}
