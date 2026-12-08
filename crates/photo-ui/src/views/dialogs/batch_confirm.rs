//! 批量操作二次确认弹窗（对应 §8.4、§9.10、§10.4 与 `DESIGN_SYSTEM.md` §7.4E）。
//!
//! 筛选驱动：作用于当前可见顺序（display_order）；无筛选时按钮在左栏被锁住，
//! 只有用户显式解锁后才允许作用全目录。确认后走 `engine_ops::start_batch_op`。

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{Context, IntoElement, Window, div, prelude::*, px};
use photo_domain::BatchOpType;

use crate::state::AppState;
use crate::state::engine_ops::{defer_entity_action, start_batch_op};
use crate::theme::{BORDER_WIDTH, semantic_colors};

pub fn render_batch_confirm_dialog(
    state: &AppState,
    op_type: BatchOpType,
    _window: &mut Window,
    cx: &mut Context<AppState>,
) -> impl IntoElement {
    let affected_count = state.display_order.len();
    let title = match op_type {
        BatchOpType::Delete => "批量删除确认",
        BatchOpType::Move => "批量移动确认",
        BatchOpType::Copy => "批量复制确认",
    };

    let dest_path = state
        .batch_target_dir
        .as_ref()
        .map(|p| p.display().to_string());
    let dest_ready = !op_type.needs_target_dir() || dest_path.is_some();

    let summary = match op_type {
        BatchOpType::Delete => format!(
            "即将把当前筛选出的 {affected_count} 张照片及其关联的 RAW / XMP 附属文件移至系统回收站。"
        ),
        BatchOpType::Move => format!("即将把当前筛选出的 {affected_count} 张照片移动至目标目录。"),
        BatchOpType::Copy => format!("即将把当前筛选出的 {affected_count} 张照片复制至目标目录。"),
    };
    let undo_hint = match op_type {
        BatchOpType::Delete => "执行后可在主工作区按 Ctrl+Z 从回收站恢复。",
        BatchOpType::Move => "执行后可在主工作区按 Ctrl+Z 移回原位。",
        BatchOpType::Copy => "源照片保持不变，可在执行后按 Ctrl+Z 删除副本。",
    };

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
    let icon_color = if op_type == BatchOpType::Delete {
        sem.reject
    } else {
        sem.review
    };

    div()
        .id("batch-modal-overlay")
        .occlude()
        .absolute()
        .inset_0()
        .bg(overlay)
        .flex()
        .items_center()
        .justify_center()
        .child(
            v_flex()
                .w(px(480.))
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
                                .text_color(icon_color),
                        )
                        .child(
                            div()
                                .font_semibold()
                                .text_size(px(15.))
                                .text_color(fg)
                                .child(title),
                        ),
                )
                // ── 正文 ──
                .child(
                    v_flex()
                        .w_full()
                        .p_4()
                        .gap_3()
                        .child(div().text_sm().text_color(fg).child(summary))
                        .when(op_type.needs_target_dir(), |this| {
                            this.child(
                                v_flex()
                                    .w_full()
                                    .px_3()
                                    .py_2()
                                    .gap_1()
                                    .rounded(radius)
                                    .bg(tab_bar)
                                    .border(BORDER_WIDTH)
                                    .border_color(if dest_ready { border } else { sem.reject })
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_semibold()
                                            .text_color(muted)
                                            .child("目标目录"),
                                    )
                                    .child(
                                        div()
                                            .font_family(mono.clone())
                                            .text_xs()
                                            .text_color(if dest_ready { fg } else { sem.reject })
                                            .child(
                                                dest_path
                                                    .clone()
                                                    .unwrap_or_else(|| "未选择目标目录".to_string()),
                                            ),
                                    ),
                            )
                        })
                        .when(!dest_ready, |this| {
                            this.child(
                                div()
                                    .text_xs()
                                    .text_color(sem.reject)
                                    .child("没有目标目录，无法执行；请重新点击左栏按钮并选择目录。"),
                            )
                        })
                        .child(div().text_xs().text_color(muted).child(undo_hint)),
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
                            Button::new("cancel-batch-op")
                                .ghost()
                                .small()
                                .label("取消")
                                .on_click(cx.listener(|state, _, _, cx| {
                                    state.active_dialog = None;
                                    state.batch_target_dir = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("confirm-batch-op")
                                .small()
                                .disabled(!dest_ready)
                                .when(op_type == BatchOpType::Delete, |btn| btn.danger())
                                .when(op_type != BatchOpType::Delete, |btn| btn.primary())
                                .label(if op_type == BatchOpType::Delete {
                                    "确认删除"
                                } else {
                                    "确认执行"
                                })
                                .on_click(cx.listener(move |state, _, _window, cx| {
                                    if !dest_ready {
                                        return;
                                    }
                                    let target = state.batch_target_dir.clone();
                                    state.active_dialog = None;
                                    state.batch_target_dir = None;
                                    cx.notify();

                                    let entity = cx.entity().clone();
                                    defer_entity_action(cx, entity, move |entity, cx| {
                                        start_batch_op(entity, op_type, target, cx);
                                    });
                                })),
                        ),
                ),
        )
}
