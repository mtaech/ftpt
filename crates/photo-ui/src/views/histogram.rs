//! 直方图与剪切统计的渲染（§7.4）：调整 tab 与信息 tab Hero 共用同一块卡片。
//!
//! 统计在 photo_engine::histogram，显示口径的纯换算在 model::histogram，
//! 这里只负责把两组柱高画出来：当前图（实柱）叠在原图基线（幽灵柱）上，
//! 并在暗部/高光溢出角标后垫半透明表面胶囊，保证亮部峰值触顶时文字仍清晰可读。

use gpui_kit::component::{ActiveTheme as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::{Context, IntoElement, div, prelude::*, px};
use photo_engine::histogram::HistogramData;

use crate::model::histogram::{bin_heights, clip_percent, luma_bins};
use crate::state::AppState;
use crate::theme::{BORDER_WIDTH, semantic_colors};

/// 图表高度（px）：与右栏两张卡片的行高相称，也不至于把滑杆挤出视野。
const CHART_H: f32 = 64.0;

/// 触发暗部/高光溢出警示着色的最小百分比阈值。
const CLIP_WARN_PCT: f32 = 0.1;

/// 直方图卡片：当前图（实柱）叠在原图基线（幽灵柱）上，角标给暗部/亮部溢出百分比。
///
/// data / baseline 为 None 时只画空底板——直方图是辅助信息，加载中保持安静，
/// 不弹「加载中」文案（与缩略图占位同一态度）。
pub fn render_histogram_card(
    data: Option<&HistogramData>,
    baseline: Option<&HistogramData>,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let bins = data.map(luma_bins);
    let base_bins = baseline.map(luma_bins);
    // 两组柱高共用同一个峰值（当前 + 基线的最大桶），否则两张图不可比
    let heights = bins
        .as_ref()
        .map(|cur| bin_heights(cur, base_bins.as_deref(), CHART_H));
    let base_heights = base_bins
        .as_ref()
        .map(|base| bin_heights(base, bins.as_deref(), CHART_H));
    let (high_pct, low_pct) = data.map(clip_percent).unwrap_or((0.0, 0.0));

    let theme = cx.theme();
    let sem = semantic_colors(cx);
    let ghost_color = theme.muted_foreground;
    let solid_color = theme.primary;
    let border_subtle = theme.border.opacity(0.65);
    let grid_line_color = theme.border.opacity(0.32);
    let inset_bg = theme.tab_bar;
    let pill_bg = inset_bg.opacity(0.86);
    let pill_border = theme.border.opacity(0.6);
    let radius = theme.radius;
    let mono = theme.mono_font_family.clone();
    let fg = theme.foreground;

    let shadow_color = if low_pct >= CLIP_WARN_PCT {
        theme.info
    } else {
        ghost_color
    };
    let highlight_color = if high_pct >= CLIP_WARN_PCT {
        sem.reject
    } else {
        ghost_color
    };

    // 四等分暗房微网格线（25% / 50% / 75% 曝光分界）
    let grid_layer = h_flex()
        .absolute()
        .top(px(0.))
        .left(px(0.))
        .w_full()
        .h_full()
        .child(div().flex_1().h_full().border_r(BORDER_WIDTH).border_color(grid_line_color))
        .child(div().flex_1().h_full().border_r(BORDER_WIDTH).border_color(grid_line_color))
        .child(div().flex_1().h_full().border_r(BORDER_WIDTH).border_color(grid_line_color))
        .child(div().flex_1().h_full());

    // 先基线（幽灵柱）、后当前图（实柱）：同尺寸叠放，后者画在上面
    let baseline_layer = match base_heights {
        Some(hs) => h_flex()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .w_full()
            .h_full()
            .items_end()
            .gap(px(1.))
            .children(hs.into_iter().map(move |h| {
                div()
                    .flex_1()
                    .h(px(bar_height(h)))
                    .bg(ghost_color.opacity(0.24))
            }))
            .into_any_element(),
        None => div().into_any_element(),
    };
    let current_layer = match heights {
        Some(hs) => h_flex()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .w_full()
            .h_full()
            .items_end()
            .gap(px(1.))
            .children(hs.into_iter().map(move |h| {
                div()
                    .flex_1()
                    .h(px(bar_height(h)))
                    .bg(solid_color.opacity(0.78))
            }))
            .into_any_element(),
        None => div().into_any_element(),
    };

    // 角标半透明背板胶囊：亮部/暗部柱峰值直抵顶角时文字依然保持高对比度
    let shadow_pill = div()
        .px_1()
        .py(px(1.))
        .rounded(px(3.))
        .bg(pill_bg)
        .border(BORDER_WIDTH)
        .border_color(pill_border)
        .font_family(mono.clone())
        .text_xs()
        .text_color(shadow_color)
        .child(format!("暗 {low_pct:.1}%"));

    let highlight_pill = div()
        .px_1()
        .py(px(1.))
        .rounded(px(3.))
        .bg(pill_bg)
        .border(BORDER_WIDTH)
        .border_color(pill_border)
        .font_family(mono)
        .text_xs()
        .text_color(highlight_color)
        .child(format!("亮 {high_pct:.1}%"));

    v_flex()
        .w_full()
        .gap_1()
        .child(
            div()
                .text_xs()
                .font_semibold()
                .text_color(fg)
                .child("直方图"),
        )
        .child(
            div()
                .relative()
                .w_full()
                .h(px(CHART_H))
                .rounded(radius)
                .bg(inset_bg)
                .border(BORDER_WIDTH)
                .border_color(border_subtle)
                .overflow_hidden()
                .child(grid_layer)
                .child(baseline_layer)
                .child(current_layer)
                .when(data.is_some(), |chart| {
                    chart.child(
                        h_flex()
                            .absolute()
                            .top(px(3.))
                            .left(px(4.))
                            .right(px(4.))
                            .items_center()
                            .justify_between()
                            .child(shadow_pill)
                            .child(highlight_pill),
                    )
                }),
        )
}

/// 单根柱子的高度：空桶给 0（画 1px 会连成一条假的地平线），非空桶至少 1px 以保证可见。
fn bar_height(h: f32) -> f32 {
    if h <= 0.0 { 0.0 } else { h.max(1.0) }
}
