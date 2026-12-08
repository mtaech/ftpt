//! 批量重命名弹窗（§9.10 + `DESIGN_SYSTEM.md` §7.4B）：命名模板 + 可点令牌芯片 + 实时对照预览。
//!
//! 作用域 = 当前可见顺序（display_order，与导出/批量操作同一口径）；执行后
//! 逐文件撤销记录进 op_journal，Ctrl+Z 可改回原名。

use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    v_flex,
};
use gpui_kit::{Context, IntoElement, SharedString, Window, div, prelude::*, px};
use photo_engine::template::{NameTemplateContext, render_name_template};

use crate::state::AppState;
use crate::state::engine_ops::{defer_entity_action, start_batch_rename};
use crate::theme::BORDER_WIDTH;

const RENAME_TOKENS: &[(&str, &str)] = &[
    ("{name}", "原名"),
    ("{species}", "物种"),
    ("{date}", "日期"),
    ("{seq}", "序号"),
    ("{camera}", "机身"),
];

pub fn render_rename_dialog(
    state: &AppState,
    _window: &mut Window,
    cx: &mut Context<AppState>,
) -> impl IntoElement {
    let count = state.display_order.len();
    let template = state
        .rename_template_input
        .as_ref()
        .map(|input| input.read(cx).value().to_string())
        .unwrap_or_default();

    // 实时预览前 3 张对照（与引擎 `photo_engine::template` 同源）
    let previews: Vec<(String, String)> = state
        .display_order
        .iter()
        .take(3)
        .enumerate()
        .filter_map(|(seq_idx, &i)| {
            let meta = state.items.get(i)?;
            let orig = Path::new(&meta.primary_path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| meta.base_name.clone());
            let ctx = NameTemplateContext {
                name: meta.base_name.clone(),
                species: meta.taxon_name.clone(),
                date: meta.date_taken.clone(),
                camera: meta.camera_model.clone(),
                seq: (seq_idx + 1) as u32,
            };
            let base = render_name_template(&template, &ctx);
            let ext = Path::new(&meta.primary_path)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            let next = if ext.is_empty() {
                base
            } else {
                format!("{base}.{ext}")
            };
            Some((orig, next))
        })
        .collect();

    let (overlay, popover, sidebar, tab_bar, border, fg, muted, primary, accent, radius, radius_lg, mono) = {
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
            t.accent,
            t.radius,
            t.radius_lg,
            t.mono_font_family.clone(),
        )
    };

    div()
        .id("rename-modal-overlay")
        .occlude()
        .absolute()
        .inset_0()
        .bg(overlay)
        .flex()
        .items_center()
        .justify_center()
        .child(
            v_flex()
                .w(px(560.))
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
                        .justify_between()
                        .bg(sidebar)
                        .border_b(BORDER_WIDTH)
                        .border_color(border)
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(IconName::FileText)
                                        .size(px(16.))
                                        .text_color(primary),
                                )
                                .child(
                                    div()
                                        .font_semibold()
                                        .text_size(px(15.))
                                        .text_color(fg)
                                        .child("批量重命名"),
                                ),
                        )
                        .child(
                            div()
                                .font_family(mono.clone())
                                .text_xs()
                                .text_color(muted)
                                .child(format!("共 {count} 张")),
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
                                .text_xs()
                                .text_color(muted)
                                .child("对当前可见照片同步改名（含同名 RAW 与 XMP 附属文件），结果与原名相同则自动跳过。"),
                        )
                        .when_some(state.rename_template_input.clone(), |this, input| {
                            this.child(Input::new(&input).small().w_full())
                        })
                        // 可点击令牌芯片行
                        .child(
                            h_flex()
                                .w_full()
                                .flex_wrap()
                                .items_center()
                                .gap_1p5()
                                .children(RENAME_TOKENS.iter().enumerate().map(|(ix, (tok, desc))| {
                                    let tok_str = (*tok).to_string();
                                    h_flex()
                                        .id(SharedString::from(format!("rename-token-{ix}")))
                                        .px_2()
                                        .py_0p5()
                                        .gap_1()
                                        .rounded(radius)
                                        .bg(tab_bar)
                                        .border(BORDER_WIDTH)
                                        .border_color(border)
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(accent))
                                        .on_click(cx.listener(move |state, _, window, cx| {
                                            if let Some(input) = state.rename_template_input.clone() {
                                                let cur = input.read(cx).value().to_string();
                                                let next = if cur.is_empty()
                                                    || cur.ends_with('_')
                                                    || cur.ends_with('-')
                                                {
                                                    format!("{cur}{tok_str}")
                                                } else {
                                                    format!("{cur}_{tok_str}")
                                                };
                                                input.update(cx, |s, cx| {
                                                    s.set_value(next, window, cx);
                                                });
                                                cx.notify();
                                            }
                                        }))
                                        .child(
                                            div()
                                                .font_family(mono.clone())
                                                .text_xs()
                                                .text_color(fg)
                                                .child(*tok),
                                        )
                                        .child(div().text_xs().text_color(muted).child(*desc))
                                })),
                        )
                        // 实时对照预览盒
                        .child(
                            v_flex()
                                .w_full()
                                .px_3()
                                .py_2()
                                .gap_1p5()
                                .rounded(radius)
                                .bg(tab_bar)
                                .border(BORDER_WIDTH)
                                .border_color(border)
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(muted)
                                        .child("实时重命名预览"),
                                )
                                .children(previews.into_iter().map(|(orig, next)| {
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .gap_2()
                                        .font_family(mono.clone())
                                        .text_xs()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_color(muted)
                                                .child(orig),
                                        )
                                        .child(div().text_color(muted).child("→"))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_color(fg)
                                                .child(next),
                                        )
                                })),
                        ),
                )
                // ── 底栏（48px） ──
                .child(
                    h_flex()
                        .w_full()
                        .h(px(48.))
                        .px_4()
                        .items_center()
                        .justify_between()
                        .bg(sidebar)
                        .border_t(BORDER_WIDTH)
                        .border_color(border)
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child("支持执行后 Ctrl+Z 撤销"),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("cancel-rename")
                                        .ghost()
                                        .small()
                                        .label("取消")
                                        .on_click(cx.listener(|state, _, _, cx| {
                                            state.active_dialog = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("confirm-rename")
                                        .primary()
                                        .small()
                                        .disabled(template.trim().is_empty() || count == 0)
                                        .label("开始重命名")
                                        .on_click(cx.listener(|state, _, _, cx| {
                                            let template = state
                                                .rename_template_input
                                                .as_ref()
                                                .map(|input| input.read(cx).value().to_string())
                                                .unwrap_or_default();
                                            state.active_dialog = None;
                                            cx.notify();
                                            let entity = cx.entity().clone();
                                            defer_entity_action(cx, entity, move |entity, cx| {
                                                start_batch_rename(entity, template, cx);
                                            });
                                        })),
                                ),
                        ),
                ),
        )
}
