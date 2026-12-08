//! 状态栏组件（24px 高，0.5px 顶部发丝线，三段式，零中点 `·`，最低 12px 字号）。
//!
//! - 左：当前目录绝对路径（等宽截断，悬停看全路径）
//! - 中：总数 / 筛选数 | 已选数 | 条件堆叠/SD 提示 | 可点击「待复核」直达芯片
//! - 右：任务进度（扫描 > 识别 > 导出 > 近重复 > 缩略图 > 4s 瞬态提示 > 地区 + 就绪）

use std::sync::atomic::Ordering;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    tooltip::Tooltip,
};
use gpui_kit::{Context, IntoElement, SharedString, Window, div, prelude::*, px};
use photo_config::StackMode;
use photo_domain::{RecognitionFilter, SortBy, SortDirection};

use crate::model::filter::review_queue_summary;
use crate::state::AppState;
use crate::theme::{BORDER_WIDTH, semantic_colors};

pub fn render_status_bar(
    state: &AppState,
    _window: &mut Window,
    cx: &mut Context<AppState>,
) -> impl IntoElement {
    let dir_path = state
        .current_dir
        .as_ref()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| "未打开目录".to_string());
    let dir_tip: SharedString = dir_path.clone().into();

    let total_count = state.items.len();
    let filtered_count = state.display_order.len();
    let selected_count = state.selected_indices.len();
    let count_label = if filtered_count < total_count {
        format!("显示 {filtered_count} / {total_count} 项")
    } else {
        format!("共 {total_count} 项")
    };

    let (review_photos, review_subjects) = review_queue_summary(
        &state.items,
        state.app_config.recognition_review_threshold,
        state.app_config.recognition_review_gap_threshold,
    );
    let review_active = state.criteria.recognition_filter == RecognitionFilter::NeedsReviewSubject;
    let review_label = if review_subjects > 0 {
        format!("待复核 {review_photos}张 {review_subjects}只")
    } else {
        format!("待复核 {review_photos}张")
    };

    let stack_badge: Option<&'static str> = match state.app_config.stack_mode {
        StackMode::None => None,
        StackMode::ByFileName => Some("同名合并"),
        StackMode::ByTime => Some("连拍堆叠"),
    };
    let sd_skip_raw = state.scan_skip_raw;

    let theme = cx.theme();
    let sem = semantic_colors(cx);
    let border = theme.border;
    let muted_fg = theme.muted_foreground;
    let muted_bg = theme.muted;
    let radius = theme.radius;
    let mono_font = theme.mono_font_family.clone();

    h_flex()
        .w_full()
        .h(px(24.))
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .gap_3()
        .px_3()
        .bg(theme.status_bar)
        .border_t(BORDER_WIDTH)
        .border_color(border)
        .text_xs()
        .text_color(muted_fg)
        // ── 左段：当前目录路径（弹性截断，悬停显示完整路径） ──
        .child(
            h_flex()
                .flex_1()
                .min_w(px(0.))
                .items_center()
                .gap_1p5()
                .overflow_hidden()
                .child(
                    Icon::new(IconName::Folder)
                        .size(px(12.))
                        .text_color(muted_fg),
                )
                .child(
                    div()
                        .id("status-current-path")
                        .min_w(px(0.))
                        .truncate()
                        .font_family(mono_font.clone())
                        .text_xs()
                        .text_color(muted_fg)
                        .tooltip(move |window, cx| Tooltip::new(dir_tip.clone()).build(window, cx))
                        .child(dir_path),
                ),
        )
        // ── 中段：总数 / 已选 / 堆叠或 SD 态 / 待复核直达芯片（发丝竖线分隔，零中点 `·`） ──
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .text_xs()
                .child(
                    div()
                        .font_family(mono_font.clone())
                        .text_color(muted_fg)
                        .child(count_label),
                )
                .when(selected_count > 0, |this| {
                    this.child(div().w(BORDER_WIDTH).h(px(12.)).bg(border))
                        .child(
                            div()
                                .px_1p5()
                                .rounded(radius)
                                .bg(theme.selection)
                                .font_family(mono_font.clone())
                                .font_medium()
                                .text_color(theme.primary)
                                .child(format!("已选 {selected_count} 项")),
                        )
                })
                .when_some(stack_badge, |this, label| {
                    this.child(div().w(BORDER_WIDTH).h(px(12.)).bg(border))
                        .child(
                            div()
                                .px_1p5()
                                .rounded(radius)
                                .bg(muted_bg.opacity(0.6))
                                .border(BORDER_WIDTH)
                                .border_color(border)
                                .text_xs()
                                .text_color(muted_fg)
                                .child(label),
                        )
                })
                .when(sd_skip_raw, |this| {
                    this.child(div().w(BORDER_WIDTH).h(px(12.)).bg(border))
                        .child(
                            div()
                                .px_1p5()
                                .rounded(radius)
                                .bg(sem.removable_amber.opacity(0.12))
                                .border(BORDER_WIDTH)
                                .border_color(sem.removable_amber.opacity(0.35))
                                .text_xs()
                                .text_color(sem.removable_amber)
                                .child("SD 仅 JPEG"),
                        )
                })
                .when(review_photos > 0, |this| {
                    let review_color = sem.review;
                    this.child(div().w(BORDER_WIDTH).h(px(12.)).bg(border))
                        .child(
                            div()
                                .id("status-review-queue")
                                .cursor_pointer()
                                .px_1p5()
                                .rounded(radius)
                                .border(BORDER_WIDTH)
                                .border_color(if review_active {
                                    review_color.opacity(0.75)
                                } else {
                                    review_color.opacity(0.4)
                                })
                                .bg(if review_active {
                                    review_color.opacity(0.2)
                                } else {
                                    review_color.opacity(0.12)
                                })
                                .hover(move |s| s.bg(review_color.opacity(0.22)))
                                .text_xs()
                                .font_medium()
                                .text_color(review_color)
                                .child(review_label)
                                .on_click(cx.listener(|state, _, window, cx| {
                                    if state.criteria.recognition_filter
                                        == RecognitionFilter::NeedsReviewSubject
                                    {
                                        state.criteria.recognition_filter = RecognitionFilter::All;
                                        if state.sort_by == SortBy::LowestConfidence {
                                            state.sort_by = SortBy::FileName;
                                            state.sync_sort_select(window, cx);
                                        }
                                    } else {
                                        state.criteria.review_threshold =
                                            state.app_config.recognition_review_threshold;
                                        state.criteria.review_gap_threshold =
                                            state.app_config.recognition_review_gap_threshold;
                                        state.criteria.recognition_filter =
                                            RecognitionFilter::NeedsReviewSubject;
                                        state.sort_by = SortBy::LowestConfidence;
                                        state.sort_direction = SortDirection::Ascending;
                                        state.sync_sort_select(window, cx);
                                    }
                                    state.recompute_pipeline();
                                    cx.notify();
                                })),
                        )
                }),
        )
        // ── 右段：任务进度 / 瞬态提示 / 识别地区与就绪 ──
        .child(
            h_flex()
                .flex_1()
                .min_w(px(0.))
                .items_center()
                .justify_end()
                .overflow_hidden()
                .child(render_status_right(state, cx)),
        )
}

fn render_status_right(state: &AppState, cx: &mut Context<AppState>) -> impl IntoElement {
    let theme = cx.theme();
    let sem = semantic_colors(cx);
    let mono_font = theme.mono_font_family.clone();

    // 优先级 1: 扫描中
    if state.is_scanning {
        let stage = state.scan_stage.as_deref().unwrap_or("扫描中");
        return h_flex()
            .items_center()
            .gap_1p5()
            .text_color(theme.primary)
            .child(Icon::new(IconName::RotateCw).size(px(12.)))
            .child(
                div()
                    .font_family(mono_font)
                    .child(if state.scan_total > 0 {
                        format!("{stage} {}/{}", state.scan_done, state.scan_total)
                    } else {
                        stage.to_string()
                    }),
            )
            .into_any_element();
    }

    // 优先级 2: 识别中（进度条 + n/m + 当前文件名 + 取消）
    if state.is_recognizing {
        const BAR_W: f32 = 64.0;
        let cancel = state.recognize_cancel.clone();
        let total = state.recognize_total.max(1);
        let done = state.recognize_done.min(total);
        let ratio = done as f32 / total as f32;
        return h_flex()
            .items_center()
            .gap_2()
            .text_color(sem.review)
            .child(Icon::new(IconName::Sparkles).size(px(12.)))
            .child(
                div()
                    .font_family(mono_font)
                    .child(format!("识别 {done}/{total}")),
            )
            .child(
                div()
                    .w(px(BAR_W))
                    .h(px(3.))
                    .rounded(px(2.))
                    .bg(theme.muted)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .rounded(px(2.))
                            .bg(theme.primary)
                            .w(px(BAR_W * ratio)),
                    ),
            )
            .child(
                div()
                    .max_w(px(160.))
                    .truncate()
                    .text_color(theme.muted_foreground)
                    .child(state.recognize_current.clone()),
            )
            .child(
                Button::new("cancel-recognize")
                    .ghost()
                    .xsmall()
                    .icon(IconName::X)
                    .tooltip("取消识别")
                    .on_click(move |_, _window, _cx| {
                        cancel.store(true, Ordering::Relaxed);
                    }),
            )
            .into_any_element();
    }

    // 优先级 3: 导出中（进度条 + n/m + 当前文件名 + 取消）
    if state.is_exporting {
        const BAR_W: f32 = 64.0;
        let cancel = state.export_cancel.clone();
        let total = state.export_total.max(1);
        let done = state.export_done.min(total);
        let ratio = done as f32 / total as f32;
        return h_flex()
            .items_center()
            .gap_2()
            .text_color(theme.primary)
            .child(Icon::new(IconName::ExternalLink).size(px(12.)))
            .child(
                div()
                    .font_family(mono_font)
                    .child(format!("导出 {done}/{total}")),
            )
            .child(
                div()
                    .w(px(BAR_W))
                    .h(px(3.))
                    .rounded(px(2.))
                    .bg(theme.muted)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .rounded(px(2.))
                            .bg(theme.primary)
                            .w(px(BAR_W * ratio)),
                    ),
            )
            .child(
                div()
                    .max_w(px(160.))
                    .truncate()
                    .text_color(theme.muted_foreground)
                    .child(state.export_current.clone()),
            )
            .child(
                Button::new("cancel-export")
                    .ghost()
                    .xsmall()
                    .icon(IconName::X)
                    .tooltip("取消导出")
                    .on_click(move |_, _window, _cx| {
                        cancel.store(true, Ordering::Relaxed);
                    }),
            )
            .into_any_element();
    }

    // 优先级 4: 重复检测中
    if state.is_detecting_duplicates {
        const BAR_W: f32 = 64.0;
        let cancel = state.dup_cancel.clone();
        let total = state.dup_total.max(1);
        let done = state.dup_done.min(total);
        let ratio = done as f32 / total as f32;
        return h_flex()
            .items_center()
            .gap_2()
            .text_color(theme.primary)
            .child(Icon::new(IconName::Copy).size(px(12.)))
            .child(
                div()
                    .font_family(mono_font)
                    .child(format!("近重复 {done}/{total}")),
            )
            .child(
                div()
                    .w(px(BAR_W))
                    .h(px(3.))
                    .rounded(px(2.))
                    .bg(theme.muted)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .rounded(px(2.))
                            .bg(theme.primary)
                            .w(px(BAR_W * ratio)),
                    ),
            )
            .child(
                Button::new("cancel-duplicates")
                    .ghost()
                    .xsmall()
                    .icon(IconName::X)
                    .tooltip("取消重复检测")
                    .on_click(move |_, _window, _cx| {
                        cancel.store(true, Ordering::Relaxed);
                    }),
            )
            .into_any_element();
    }

    // 优先级 5: 缩略图后台生成中
    if state.thumb_total > 0 {
        return h_flex()
            .items_center()
            .gap_1p5()
            .text_color(theme.muted_foreground)
            .child(Icon::new(IconName::Image).size(px(12.)))
            .child(
                div()
                    .font_family(mono_font)
                    .child(format!("缩略图 {}/{}", state.thumb_done, state.thumb_total)),
            )
            .into_any_element();
    }

    // 优先级 6: 瞬态提示（4s 自动消失）
    if let Some((msg, created_at)) = &state.status_message {
        if created_at.elapsed() < Duration::from_secs(4) {
            return h_flex()
                .min_w(px(0.))
                .items_center()
                .gap_1()
                .text_color(theme.foreground)
                .child(
                    Icon::new(IconName::Info)
                        .size(px(12.))
                        .text_color(theme.primary),
                )
                .child(div().min_w(px(0.)).truncate().child(msg.clone()))
                .into_any_element();
        }
    }

    // 默认: 识别地区芯片（中性表面）+ 就绪
    h_flex()
        .items_center()
        .gap_2()
        .text_color(theme.muted_foreground)
        .when(!state.app_config.recognition_region.is_empty(), |this| {
            this.child(
                div()
                    .px_1p5()
                    .rounded(theme.radius)
                    .bg(theme.muted.opacity(0.6))
                    .border(BORDER_WIDTH)
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.foreground)
                    .child(state.app_config.recognition_region.clone()),
            )
        })
        .child("就绪")
        .into_any_element()
}
