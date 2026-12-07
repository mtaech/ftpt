//! 状态栏组件（对应 §9.8）。
//!
//! 24px 高，三段式：
//! - 左：目录全路径（截断，tooltip）
//! - 中：N 项 · M 已选（已选 > 0 用 pick 绿）
//! - 右：状态区（扫描中 > 识别中 > 导出中 > 重复检测中 > 缩略图生成中 > 瞬态提示 > 就绪）

use std::sync::atomic::Ordering;
use std::time::Duration;

use gpui_kit::component::status_bar::StatusBar;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
};
use gpui_kit::{Context, IntoElement, Window, div, prelude::*, px};
use photo_domain::{RecognitionFilter, SortBy, SortDirection};

use crate::model::filter::review_queue_summary;
use crate::state::AppState;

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

    let total_count = state.items.len();
    let selected_count = state.selected_indices.len();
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
    let warning_color = cx.theme().warning;
    let border_color = cx.theme().border;
    let muted_color = cx.theme().muted;
    let radius = cx.theme().radius;

    StatusBar::new()
        .left(
            h_flex()
                .items_center()
                .gap_1p5()
                .child(
                    Icon::new(IconName::Folder)
                        .size(px(12.))
                        .text_color(cx.theme().muted_foreground),
                )
                .child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(dir_path),
                ),
        )
        .right(render_status_right(state, cx))
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .text_xs()
                .child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("{total_count} 项")),
                )
                .when(selected_count > 0, |this| {
                    this.child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded(radius)
                            .bg(cx.theme().selection)
                            .font_medium()
                            .text_color(cx.theme().primary)
                            .child(format!("{selected_count} 已选")),
                    )
                })
                .when(review_photos > 0, |this| {
                    this.child(
                        div()
                            .id("status-review-queue")
                            .cursor_pointer()
                            .px_1p5()
                            .rounded(radius)
                            .border(px(0.5))
                            .border_color(if review_active {
                                warning_color.opacity(0.75)
                            } else {
                                border_color.opacity(0.6)
                            })
                            .bg(if review_active {
                                warning_color.opacity(0.18)
                            } else {
                                muted_color.opacity(0.45)
                            })
                            .hover(move |s| s.bg(warning_color.opacity(0.14)))
                            .text_xs()
                            .font_medium()
                            .text_color(warning_color)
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
}

fn render_status_right(state: &AppState, cx: &mut Context<AppState>) -> impl IntoElement {
    // 优先级 1: 扫描中
    if state.is_scanning {
        let stage = state.scan_stage.as_deref().unwrap_or("扫描中");
        return h_flex()
            .items_center()
            .gap_1()
            .text_color(cx.theme().primary)
            .child(Icon::new(IconName::RotateCw).size(px(12.)))
            .child(if state.scan_total > 0 {
                format!("{stage}: {}/{}", state.scan_done, state.scan_total)
            } else {
                stage.to_string()
            })
            .into_any_element();
    }

    // 优先级 2: 识别中（进度条 + n/m + 当前文件名 + 取消）
    if state.is_recognizing {
        /// 细进度条宽度（状态栏只有 24px 高，用 4px 高的小条）
        const BAR_W: f32 = 72.0;
        let cancel = state.recognize_cancel.clone();
        let total = state.recognize_total.max(1);
        let done = state.recognize_done.min(total);
        let ratio = done as f32 / total as f32;
        return h_flex()
            .items_center()
            .gap_2()
            .text_color(cx.theme().warning)
            .child(Icon::new(IconName::Asterisk).size(px(12.)))
            .child(format!("识别中 {done}/{total}"))
            .child(
                div()
                    .w(px(BAR_W))
                    .h(px(3.))
                    .rounded(px(2.))
                    .bg(cx.theme().muted)
                    .overflow_hidden()
                    .child(div().h_full().rounded(px(2.)).bg(cx.theme().warning).w(px(BAR_W * ratio))),
            )
            .child(
                div()
                    .max_w(px(180.))
                    .truncate()
                    .text_color(cx.theme().muted_foreground)
                    .child(state.recognize_current.clone()),
            )
            .child(
                Button::new("cancel-recognize")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip("取消识别")
                    .on_click(move |_, _window, _cx| {
                        cancel.store(true, Ordering::Relaxed);
                    }),
            )
            .into_any_element();
    }

    // 优先级 3: 导出中（进度条 + n/m + 当前文件名 + 取消）
    if state.is_exporting {
        /// 细进度条宽度（与识别分支同规格）
        const BAR_W: f32 = 72.0;
        let cancel = state.export_cancel.clone();
        let total = state.export_total.max(1);
        let done = state.export_done.min(total);
        let ratio = done as f32 / total as f32;
        return h_flex()
            .items_center()
            .gap_2()
            .text_color(cx.theme().primary)
            .child(Icon::new(IconName::ExternalLink).size(px(12.)))
            .child(format!("导出中 {done}/{total}"))
            .child(
                div()
                    .w(px(BAR_W))
                    .h(px(3.))
                    .rounded(px(2.))
                    .bg(cx.theme().muted)
                    .overflow_hidden()
                    .child(div().h_full().rounded(px(2.)).bg(cx.theme().primary).w(px(BAR_W * ratio))),
            )
            .child(
                div()
                    .max_w(px(180.))
                    .truncate()
                    .text_color(cx.theme().muted_foreground)
                    .child(state.export_current.clone()),
            )
            .child(
                Button::new("cancel-export")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip("取消导出")
                    .on_click(move |_, _window, _cx| {
                        cancel.store(true, Ordering::Relaxed);
                    }),
            )
            .into_any_element();
    }

    // 优先级 4: 重复检测中（进度条 + n/m + 取消；与识别/导出同规格）
    if state.is_detecting_duplicates {
        const BAR_W: f32 = 72.0;
        let cancel = state.dup_cancel.clone();
        let total = state.dup_total.max(1);
        let done = state.dup_done.min(total);
        let ratio = done as f32 / total as f32;
        return h_flex()
            .items_center()
            .gap_2()
            .text_color(cx.theme().primary)
            .child(Icon::new(IconName::Copy).size(px(12.)))
            .child(format!("重复检测中 {done}/{total}"))
            .child(
                div()
                    .w(px(BAR_W))
                    .h(px(3.))
                    .rounded(px(2.))
                    .bg(cx.theme().muted)
                    .overflow_hidden()
                    .child(div().h_full().rounded(px(2.)).bg(cx.theme().primary).w(px(BAR_W * ratio))),
            )
            .child(
                Button::new("cancel-duplicates")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip("取消重复检测")
                    .on_click(move |_, _window, _cx| {
                        cancel.store(true, Ordering::Relaxed);
                    }),
            )
            .into_any_element();
    }

    // 优先级 5: 缩略图后台生成中（不阻塞交互，只提示进度）
    if state.thumb_total > 0 {
        return h_flex()
            .items_center()
            .gap_1()
            .text_color(cx.theme().muted_foreground)
            .child(Icon::new(IconName::Frame).size(px(12.)))
            .child(format!("缩略图 {}/{}", state.thumb_done, state.thumb_total))
            .into_any_element();
    }

    // 优先级 6: 瞬态提示（4s 自动消失）
    if let Some((msg, created_at)) = &state.status_message {
        if created_at.elapsed() < Duration::from_secs(4) {
            return h_flex()
                .items_center()
                .gap_1()
                .text_color(cx.theme().foreground)
                .child(
                    Icon::new(IconName::Info)
                        .size(px(12.))
                        .text_color(cx.theme().primary),
                )
                .child(msg.clone())
                .into_any_element();
        }
    }

    // 默认: 就绪（识别地区过滤开启时带上地区标记——提醒拍摄地变化时切回全国）
    h_flex()
        .items_center()
        .gap_1p5()
        .text_color(cx.theme().muted_foreground)
        .when(!state.app_config.recognition_region.is_empty(), |this| {
            this.child(
                div()
                    .px_1p5()
                    .py_0p5()
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().muted.opacity(0.4))
                    .text_xs()
                    .text_color(cx.theme().warning)
                    .child(format!("地区: {}", state.app_config.recognition_region)),
            )
        })
        .child("就绪")
        .into_any_element()
}
