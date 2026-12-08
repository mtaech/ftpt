//! 连拍选优确认弹窗（对应 §9.10、§4.5 与 `DESIGN_SYSTEM.md` §7.4C）。
//!
//! 规则说明：按「文件大小降序 -> 路径字典序」确定每组最优帧，
//! 将连拍组内其余非最优帧标记为「淘汰」(Reject)。

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{Context, IntoElement, Window, div, prelude::*, px};
use photo_domain::Flag;

use crate::model::best_frame::non_best_paths;
use crate::state::AppState;
use crate::state::engine_ops::set_flag_for_paths;
use crate::theme::BORDER_WIDTH;

pub fn render_burst_confirm_dialog(
    state: &AppState,
    _window: &mut Window,
    cx: &mut Context<AppState>,
) -> impl IntoElement {
    let mut distinct_groups = std::collections::HashSet::new();
    for entry in state.burst_groups.values() {
        distinct_groups.insert(entry.group_id.as_str());
    }
    let burst_group_count = distinct_groups.len();
    let burst_frame_count = state.burst_groups.len();
    let reject_estimate = burst_frame_count.saturating_sub(burst_group_count);

    let (overlay, popover, sidebar, tab_bar, border, fg, muted, primary, radius, radius_lg) = {
        let t = cx.theme();
        (
            t.overlay,
            t.popover,
            t.sidebar,
            t.tab_bar,
            t.border,
            t.foreground,
            t.muted_foreground,
            t.primary,
            t.radius,
            t.radius_lg,
        )
    };

    div()
        .id("burst-modal-overlay")
        .occlude()
        .absolute()
        .inset_0()
        .bg(overlay)
        .flex()
        .items_center()
        .justify_center()
        .child(
            v_flex()
                .w(px(460.))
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
                        .child(Icon::new(IconName::Layers).size(px(16.)).text_color(primary))
                        .child(
                            div()
                                .font_semibold()
                                .text_size(px(15.))
                                .text_color(fg)
                                .child("连拍选优确认"),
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
                                    "当前范围共 {burst_group_count} 组 {burst_frame_count} 帧连拍，将保留 {burst_group_count} 张最优帧，其余 {reject_estimate} 张标为淘汰（Reject）。"
                                )),
                        )
                        .child(
                            v_flex()
                                .w_full()
                                .px_3()
                                .py_2()
                                .gap_1()
                                .rounded(radius)
                                .bg(tab_bar)
                                .border(BORDER_WIDTH)
                                .border_color(border)
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(fg)
                                        .child("最优帧判定规则"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child("1. 文件体积降序（细节更丰富者优先）"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child("2. 体积相同时按路径字典序确定"),
                                ),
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
                            Button::new("cancel-burst")
                                .ghost()
                                .small()
                                .label("取消")
                                .on_click(cx.listener(|state, _, _, cx| {
                                    state.active_dialog = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("confirm-burst")
                                .small()
                                .danger()
                                .icon(IconName::X)
                                .label("标记淘汰")
                                .on_click(cx.listener(|state, _, _, cx| {
                                    let display_metas: Vec<_> = state
                                        .display_order
                                        .iter()
                                        .filter_map(|&i| state.items.get(i).cloned())
                                        .collect();

                                    let mut group_items: std::collections::HashMap<String, Vec<_>> =
                                        std::collections::HashMap::new();
                                    for (&pos, entry) in &state.burst_groups {
                                        if let Some(meta) = display_metas.get(pos) {
                                            group_items
                                                .entry(entry.group_id.clone())
                                                .or_default()
                                                .push(meta.clone());
                                        }
                                    }

                                    let mut paths_to_reject = Vec::new();
                                    for (_, members) in group_items {
                                        paths_to_reject.extend(non_best_paths(&members));
                                    }

                                    state.active_dialog = None;
                                    if !paths_to_reject.is_empty() {
                                        set_flag_for_paths(
                                            state,
                                            &paths_to_reject,
                                            Some(Flag::Reject),
                                        );
                                    }
                                    cx.notify();
                                })),
                        ),
                ),
        )
}
