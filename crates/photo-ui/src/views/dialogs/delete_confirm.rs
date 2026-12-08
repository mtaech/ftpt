//! 直接删除选中项的确认弹窗（Delete / Backspace，§9.10 + `DESIGN_SYSTEM.md` §7.4E）。
//!
//! 与左栏「批量删除」同一套口径：居中模态确认、移至系统回收站、执行后 Ctrl+Z 可恢复。

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{Context, IntoElement, Window, div, prelude::*, px};

use crate::state::AppState;
use crate::state::engine_ops::{defer_entity_action, delete_selected_to_trash};
use crate::theme::{BORDER_WIDTH, semantic_colors};

pub fn render_delete_confirm_dialog(
    state: &AppState,
    _window: &mut Window,
    cx: &mut Context<AppState>,
) -> impl IntoElement {
    let indices = state.mark_indices();
    let count = indices.len();
    let preview_names: Vec<String> = indices
        .iter()
        .take(6)
        .filter_map(|&i| state.items.get(i))
        .map(|m| {
            std::path::Path::new(&m.primary_path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| m.base_name.clone())
        })
        .collect();
    let extra = count.saturating_sub(preview_names.len());

    let sem = semantic_colors(cx);
    let (overlay, popover, sidebar, tab_bar, border, fg, muted, radius, radius_lg, mono) = {
        let t = cx.theme();
        (
            t.overlay,
            t.popover,
            t.sidebar,
            t.tab_bar,
            t.border,
            t.foreground,
            t.muted_foreground,
            t.radius,
            t.radius_lg,
            t.mono_font_family.clone(),
        )
    };

    div()
        .id("delete-modal-overlay")
        .occlude()
        .absolute()
        .inset_0()
        .bg(overlay)
        .flex()
        .items_center()
        .justify_center()
        .child(
            v_flex()
                .w(px(440.))
                .bg(popover)
                .rounded(radius_lg)
                .border(BORDER_WIDTH)
                .border_color(border)
                .shadow(crate::theme::overlay_shadow())
                .overflow_hidden()
                // ── 顶栏（44px） ──
                .child(
                    h_flex()
                        .w_full()
                        .h(px(44.))
                        .px_4()
                        .items_center()
                        .gap_2()
                        .bg(sidebar)
                        .border_b(BORDER_WIDTH)
                        .border_color(border)
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .size(px(16.))
                                .text_color(sem.reject),
                        )
                        .child(
                            div()
                                .font_semibold()
                                .text_size(px(15.))
                                .text_color(fg)
                                .child("移至回收站"),
                        ),
                )
                // ── 正文 ──
                .child(
                    v_flex()
                        .w_full()
                        .p_4()
                        .gap_3()
                        .child(
                            div()
                                .text_sm()
                                .text_color(fg)
                                .child(format!(
                                    "即将把选中的 {count} 张照片及其关联的 RAW / XMP 附属文件移至系统回收站。"
                                )),
                        )
                        .when(!preview_names.is_empty(), |this| {
                            this.child(
                                v_flex()
                                    .w_full()
                                    .px_2p5()
                                    .py_2()
                                    .gap_1()
                                    .rounded(radius)
                                    .bg(tab_bar)
                                    .border(BORDER_WIDTH)
                                    .border_color(border)
                                    .children(preview_names.into_iter().map(|name| {
                                        div()
                                            .truncate()
                                            .font_family(mono.clone())
                                            .text_xs()
                                            .text_color(muted)
                                            .child(name)
                                    }))
                                    .when(extra > 0, |el| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(format!("另有 {extra} 张照片")),
                                        )
                                    }),
                            )
                        })
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child("执行后可在主工作区按 Ctrl+Z 从回收站恢复。"),
                        ),
                )
                // ── 底栏（48px） ──
                .child(
                    h_flex()
                        .w_full()
                        .h(px(48.))
                        .px_4()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .bg(sidebar)
                        .border_t(BORDER_WIDTH)
                        .border_color(border)
                        .child(
                            Button::new("cancel-delete")
                                .ghost()
                                .small()
                                .label("取消")
                                .on_click(cx.listener(|state, _, _, cx| {
                                    state.active_dialog = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("confirm-delete")
                                .danger()
                                .small()
                                .label("确认删除")
                                .on_click(cx.listener(|state, _, _, cx| {
                                    state.active_dialog = None;
                                    cx.notify();
                                    let entity = cx.entity().clone();
                                    defer_entity_action(cx, entity, |entity, cx| {
                                        delete_selected_to_trash(entity, cx);
                                    });
                                })),
                        ),
                ),
        )
}
