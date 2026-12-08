//! 右栏「调整」面板（极简暗房风格，对齐 #4 §4.2）。
//!
//! 区块自上而下：
//! 1. 头部与直方图（仅非中性时显现「已调整」Tag 与「全部重置」；直方图严格按当前照片归属展示）
//! 2. 滑杆三组（按 `AdjustGroup::ALL` 分段：基础 / 光影 / 色彩；单项重置仅非中性时显现）
//! 3. 复用与批量（复制 / 粘贴 / 沿用前张；多选时下接「套用到选中 N 张」）
//! 4. 预设（头部「保存」与命中时「删除」；chip 用短名防 240px 截断，完整参数放 tooltip）

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    slider::{Slider, SliderState},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::{
    Context, Entity, IntoElement, MouseButton, MouseDownEvent, SharedString, TestSupportExt as _,
    Window, div, prelude::*, px,
};
use photo_domain::{AdjustParams, CaptureMeta};

use crate::model::adjust::{
    AdjustField, AdjustGroup, adjust_targets, preset_chip_label, preset_short_label,
    previous_in_order,
};
use crate::state::AppState;
use crate::theme::{BORDER_WIDTH, is_dark};
use crate::views::histogram::render_histogram_card;
use crate::views::right_panel::components::{
    rp_body, rp_empty_state, rp_mono_badge, rp_multi_select_banner, rp_section, rp_section_first,
    rp_section_header, rp_shell,
};

/// 渲染右栏「调整」Tab。
///
/// 拖动滑杆仅改内存参数——350ms 去抖落盘与预览重算由 `AppState` 后台驱动，主线程零像素阻塞。
pub fn render_adjustments_tab(
    state: &mut AppState,
    meta: Option<&CaptureMeta>,
    window: &mut Window,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let Some(meta) = meta else {
        return rp_empty_state("adjust-empty", "未选择图片", None, cx).into_any_element();
    };

    // 面板可见即可靠地装载（与预览渲染共用同一入口，切图不会漏 flush/load）
    state.ensure_adjustments_loaded(&meta.primary_path, window, cx);
    state.ensure_adjust_sliders(window, cx);

    let params = state.adjust;
    // 滑杆实体数组下标严格对齐 AdjustField::ALL，按分组展示时仍通过 field.index() 定位
    let slider_entities = state
        .adjust_sliders
        .as_ref()
        .expect("ensure_adjust_sliders 刚执行过")
        .all_entities();
    let is_adjusted = !params.is_neutral();
    let selected_count = state.selected_indices.len();
    let batch_count = adjust_targets(&state.selected_indices, &state.display_order).len();
    let has_previous =
        previous_in_order(state.primary_selected_index(), &state.display_order).is_some();
    let clipboard_ready = state.adjust_clipboard.is_some();
    let presets = state.app_config.adjust_presets.clone();
    let current_preset_ix = state.current_adjust_preset();

    let sticky_top = (selected_count > 1).then(|| rp_multi_select_banner(state, cx));

    // 直方图严格校验归属（修复网格切图后显示上一张预览直方图的串图 Bug），无数据时不画空白灰框
    let histogram_card = {
        let (hist_data, hist_base) = state.histogram_for(&meta.primary_path);
        hist_data
            .is_some()
            .then(|| render_histogram_card(hist_data, hist_base, cx).into_any_element())
    };

    // ── ① 头部与直方图 ──
    let dark = is_dark(cx);
    let header_trailing = is_adjusted.then(|| {
        let theme = cx.theme();
        let primary = theme.primary;
        let radius = theme.radius;
        let reset_all_btn = Button::new("adjust-reset-all")
            .ghost()
            .xsmall()
            .label("全部重置")
            .on_click(cx.listener(|state, _, window, cx| {
                state.reset_all_adjustments(window, cx);
                cx.notify();
            }));
        let adjusted_chip = div()
            .flex_shrink_0()
            .px_1p5()
            .py(px(1.))
            .rounded(radius)
            .bg(primary.opacity(if dark { 0.18 } else { 0.12 }))
            .border(BORDER_WIDTH)
            .border_color(primary.opacity(0.45))
            .text_xs()
            .font_medium()
            .text_color(primary)
            .child("已调整");
        h_flex()
            .items_center()
            .gap_1()
            .child(adjusted_chip)
            .child(reset_all_btn)
            .into_any_element()
    });
    let header_section = rp_section_first()
        .child(rp_section_header("调整", header_trailing, cx))
        .when_some(histogram_card, |sec, card| sec.child(card));

    // ── ② 滑杆三组（基础 / 光影 / 色彩） ──
    let mut group_sections = Vec::with_capacity(AdjustGroup::ALL.len());
    for group in AdjustGroup::ALL {
        let mut rows = Vec::with_capacity(group.fields().len());
        for &field in group.fields() {
            if let Some(slider) = slider_entities.get(field.index()).cloned() {
                rows.push(render_adjust_row(field, &params, slider, cx));
            }
        }
        let section = rp_section(cx)
            .child(rp_section_header(group.title(), None, cx))
            .child(v_flex().w_full().gap_2().children(rows));
        group_sections.push(section);
    }

    // ── ③ 复用与批量 ──
    let copy_btn = Button::new("adjust-copy")
        .secondary()
        .xsmall()
        .flex_1()
        .min_w(px(0.))
        .justify_center()
        .label("复制")
        .tooltip("复制当前调整参数（Ctrl+Shift+C）")
        .on_click(cx.listener(|state, _, _, cx| {
            state.copy_adjustments();
            cx.notify();
        }));
    let paste_btn = Button::new("adjust-paste")
        .secondary()
        .xsmall()
        .flex_1()
        .min_w(px(0.))
        .justify_center()
        .label("粘贴")
        .tooltip("粘贴到选中集（无选中 = 当前这张）（Ctrl+Shift+V）")
        .disabled(!clipboard_ready)
        .on_click(cx.listener(|state, _, window, cx| {
            state.paste_adjustments(window, cx);
        }));
    let reuse_prev_btn = Button::new("adjust-reuse-prev")
        .secondary()
        .xsmall()
        .flex_1()
        .min_w(px(0.))
        .justify_center()
        .label("沿用前张")
        .tooltip("把可见顺序里前一张的调整参数套到这组照片上")
        .disabled(!has_previous)
        .on_click(cx.listener(|state, _, window, cx| {
            state.reuse_previous_adjustments(window, cx);
        }));
    let batch_btn = (batch_count > 1).then(|| {
        Button::new("adjust-apply-selection")
            .secondary()
            .xsmall()
            .w_full()
            .justify_center()
            .label(format!("套用到选中 {batch_count} 张"))
            .tooltip("把当前参数写进选中集（Ctrl+Z 可撤销）")
            .on_click(cx.listener(|state, _, window, cx| {
                state.apply_adjustments_to_selection(window, cx);
            }))
    });
    let reuse_section = rp_section(cx)
        .child(rp_section_header("复用与批量", None, cx))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_1()
                .child(copy_btn)
                .child(paste_btn)
                .child(reuse_prev_btn),
        )
        .when_some(batch_btn, |sec, btn| sec.child(btn));

    // ── ④ 预设 ──
    let save_preset_btn = Button::new("adjust-preset-save")
        .ghost()
        .xsmall()
        .label("保存")
        .tooltip("把当前调整参数存成预设（配置文件，重启后仍在）")
        .on_click(cx.listener(|state, _, _, cx| {
            state.save_adjust_preset(cx);
        }));
    let delete_preset_btn = current_preset_ix.is_some().then(|| {
        Button::new("adjust-preset-delete")
            .ghost()
            .xsmall()
            .label("删除")
            .tooltip("删除与当前参数匹配的预设")
            .on_click(cx.listener(|state, _, _, cx| {
                if let Some(ix) = state.current_adjust_preset() {
                    state.delete_adjust_preset(ix, cx);
                }
            }))
    });
    let preset_trailing = h_flex()
        .items_center()
        .gap_1()
        .child(save_preset_btn)
        .when_some(delete_preset_btn, |row, btn| row.child(btn))
        .into_any_element();

    let theme = cx.theme();
    let radius = theme.radius;
    let primary = theme.primary;
    let fg = theme.foreground;
    let border = theme.border;
    let secondary_bg = theme.secondary;
    let secondary_hover = theme.secondary_hover;
    let mut preset_chips = Vec::with_capacity(presets.len());
    for (i, preset) in presets.iter().enumerate() {
        let short = preset_short_label(preset);
        let full_tip: SharedString = preset_chip_label(preset).into();
        let active = current_preset_ix == Some(i);
        let chip_bg = if active {
            primary.opacity(if dark { 0.22 } else { 0.14 })
        } else {
            secondary_bg
        };
        let chip_hover = if active {
            primary.opacity(if dark { 0.30 } else { 0.22 })
        } else {
            secondary_hover
        };
        let chip_border = if active { primary } else { border };
        let chip_fg = if active { primary } else { fg };
        preset_chips.push(
            div()
                .id(SharedString::from(format!("adjust-preset-{i}")))
                .test_support()
                .px_2()
                .py(px(2.))
                .rounded(radius)
                .bg(chip_bg)
                .border(BORDER_WIDTH)
                .border_color(chip_border)
                .cursor_pointer()
                .hover(move |s| s.bg(chip_hover))
                .text_xs()
                .when(active, |el| el.font_medium())
                .text_color(chip_fg)
                .tooltip(move |window, cx| Tooltip::new(full_tip.clone()).build(window, cx))
                .on_click(cx.listener(move |state, _, window, cx| {
                    state.apply_adjust_preset(i, window, cx);
                }))
                .child(short),
        );
    }
    let preset_section = rp_section(cx)
        .child(rp_section_header("预设", Some(preset_trailing), cx))
        .when(!preset_chips.is_empty(), |sec| {
            sec.child(h_flex().w_full().flex_wrap().gap_1().children(preset_chips))
        });

    let body = rp_body()
        .child(header_section)
        .children(group_sections)
        .child(reuse_section)
        .child(preset_section);

    rp_shell(
        "adjust-panel",
        "adjust-scroll",
        &state.adjust_scroll,
        sticky_top,
        body,
        None,
        cx,
    )
    .into_any_element()
}

/// 单条调整滑杆行：上行标签（双击归零）+ 等宽数值徽标 + 按需「重置」；下行全宽滑杆。
fn render_adjust_row(
    field: AdjustField,
    params: &AdjustParams,
    slider: Entity<SliderState>,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let label = field.label();
    let neutral = field.is_neutral(params);
    let value = field.format_value(params);
    let theme = cx.theme();
    let fg = theme.foreground;
    let val_color = if neutral {
        theme.muted_foreground
    } else {
        theme.primary
    };
    let value_badge = rp_mono_badge(value, Some(val_color), cx);
    let reset_btn = (!neutral).then(|| {
        Button::new(format!("adjust-reset-{label}"))
            .ghost()
            .xsmall()
            .label("重置")
            .on_click(cx.listener(move |state, _, window, cx| {
                state.reset_adjust_field(field, window, cx);
                cx.notify();
            }))
    });

    v_flex()
        .w_full()
        .gap_1()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .id(label)
                        .min_w(px(0.))
                        .truncate()
                        .cursor_pointer()
                        .text_xs()
                        .text_color(fg)
                        .tooltip(|window, cx| {
                            Tooltip::new("双击归零；[ / ] 微调曝光（Shift 加速）")
                                .build(window, cx)
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |state, event: &MouseDownEvent, window, cx| {
                                // 双击标签归零：与单项重置按钮走同一路径
                                if event.click_count == 2 {
                                    state.reset_adjust_field(field, window, cx);
                                    cx.notify();
                                }
                            }),
                        )
                        .child(label),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .child(value_badge)
                        .when_some(reset_btn, |row, btn| row.child(btn)),
                ),
        )
        .child(div().w_full().child(Slider::new(&slider).horizontal()))
}
