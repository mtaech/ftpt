//! 右栏「信息」面板（极简暗房风格，对齐 #4 §4.1、Q3=A 与 Modern Birding 设计系统）。
//!
//! 区块优先级自上而下：
//! 1. 文件概览（文件名 + 格式徽标 + 分辨率/体积 + 0B 警告 + 直方图[仅就绪时展示]）
//! 2. 快速标记（评分 / 旗标分段 / 色标方片合并为一节，1366×768 首屏触达）
//! 3. 物种识别（语义状态芯片 + 物种中文名 + 斜体拉丁学名 + 相似度/间隔 + 失败/候选 + 多主体列表 + 重认/检测框/校核）
//! 4. 关键词（可移除 Chips + 内联回车新增输入 + 一键观鸟快捷标签）
//! 5. 拍摄参数（2×2 曝光四格 + 可折叠扩展 EXIF：相机/镜头/时间/GPS/对焦点）

use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::Input;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    rating::Rating as ComponentRating,
    v_flex,
};
use gpui_kit::{
    Context, Hsla, IntoElement, KeyDownEvent, SharedString, TestSupportExt as _, div, prelude::*,
    px,
};
use photo_domain::{
    CaptureMeta, ColorLabel, Flag, FocusPoint, FocusShape, Rating, RecognitionFailureStage,
    RecognitionStatus,
};

use crate::actions::{OpenSubjectReview, RecognizeSelected, ToggleBbox};
use crate::state::AppState;
use crate::state::engine_ops::{set_color_label, set_flag, set_rating};
use crate::theme::{
    BORDER_WIDTH, COLOR_LABEL_BLUE, COLOR_LABEL_GREEN, COLOR_LABEL_PURPLE, COLOR_LABEL_RED,
    COLOR_LABEL_YELLOW, is_dark, semantic_colors,
};
use crate::views::histogram::render_histogram_card;
use crate::views::right_panel::components::{
    SegmentedItem, rp_body, rp_empty_state, rp_inset_box, rp_kv_row, rp_kv_row_with_tooltip,
    rp_list_row, rp_mono_badge, rp_multi_select_banner, rp_section, rp_section_first,
    rp_section_header, rp_segmented, rp_shell,
};

/// 观鸟高频一键快捷关键词。
const BIRDING_QUICK_KEYWORDS: &[&str] = &["飞版", "呆版", "觅食", "水倒影"];

/// 渲染右栏「信息」Tab。
pub fn render_info_tab(
    state: &AppState,
    meta: Option<&CaptureMeta>,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let Some(meta) = meta else {
        return rp_empty_state("info-empty", "未选择图片", None, cx).into_any_element();
    };

    let sticky_top = (state.selected_indices.len() > 1)
        .then(|| rp_multi_select_banner(state, cx));

    let body = rp_body()
        .child(render_file_overview(state, meta, cx))
        .child(render_quick_marks(meta, cx))
        .child(render_recognition_section(state, meta, cx))
        .child(render_keywords_section(state, meta, cx))
        .child(render_shooting_section(state, meta, cx));

    rp_shell(
        "info-panel",
        "info-scroll",
        &state.info_scroll,
        sticky_top,
        body,
        None,
        cx,
    )
    .into_any_element()
}

/// ① 文件概览：文件名 + 格式徽标 + 分辨率/体积 + 0B 警告 + 直方图（仅数据就绪时展示）。
fn render_file_overview(
    state: &AppState,
    meta: &CaptureMeta,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let sem = semantic_colors(cx);
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let danger = sem.reject;
    let mono = theme.mono_font_family.clone();

    let display_name = meta.display_name();
    let full_name_tip = display_name.clone();
    let format_badge = format_badge_label(meta);
    let resolution_text = match (meta.image_width, meta.image_height) {
        (Some(w), Some(h)) => format!("{w} × {h}"),
        _ => "未知分辨率".to_string(),
    };
    let size_text = meta
        .file_size
        .map(format_file_size)
        .unwrap_or_else(|| "-".to_string());

    let (histogram, base_histogram) = state.histogram_for(&meta.primary_path);
    let histogram_el = histogram.is_some().then(|| {
        div()
            .w_full()
            .pt_1()
            .child(render_histogram_card(histogram, base_histogram, cx))
    });

    rp_section_first()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_1p5()
                .child(
                    div()
                        .id("info-file-name")
                        .flex_1()
                        .min_w(px(0.))
                        .font_semibold()
                        .text_xs()
                        .text_color(fg)
                        .truncate()
                        .tooltip(move |window, cx| {
                            Tooltip::new(full_name_tip.clone()).build(window, cx)
                        })
                        .child(display_name),
                )
                .when_some(format_badge, |row, fmt| {
                    row.child(rp_mono_badge(fmt, None, cx))
                }),
        )
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .font_family(mono)
                .text_xs()
                .text_color(muted)
                .child(div().min_w(px(0.)).truncate().child(resolution_text))
                .child(div().flex_shrink_0().child(size_text)),
        )
        .when(meta.is_empty_source(), |sec| {
            sec.child(
                div()
                    .id("info-empty-source")
                    .text_xs()
                    .text_color(danger)
                    .tooltip(|window, cx| {
                        Tooltip::new(
                            "源文件为 0 字节，可能因传输中断损坏，请重新拷贝或通过筛选定位处理",
                        )
                        .build(window, cx)
                    })
                    .child("空文件 (0 B)"),
            )
        })
        .when_some(histogram_el, |sec, hist| sec.child(hist))
}

/// ② 快速标记：评分 / 旗标 / 色标合并为一节紧凑区域，1366×768 首屏触达。
fn render_quick_marks(
    meta: &CaptureMeta,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let muted = cx.theme().muted_foreground;
    let cur_val = match meta.rating {
        Rating::None => 0,
        Rating::One => 1,
        Rating::Two => 2,
        Rating::Three => 3,
        Rating::Four => 4,
        Rating::Five => 5,
    };

    let clear_rating_btn = (meta.rating != Rating::None).then(|| {
        Button::new("clear-rating")
            .ghost()
            .xsmall()
            .label("清除评分")
            .on_click(cx.listener(|state, _, _, cx| {
                set_rating(state, Rating::None);
                cx.notify();
            }))
            .into_any_element()
    });

    let flag_items = vec![
        SegmentedItem::new("flag-pick", "入选", meta.flag == Some(Flag::Pick))
            .tooltip("标记为入选 (P)")
            .on_click(cx.listener(|state, _, _, cx| {
                set_flag(state, Some(Flag::Pick));
                cx.notify();
            })),
        SegmentedItem::new("flag-reject", "淘汰", meta.flag == Some(Flag::Reject))
            .tooltip("标记为淘汰 (X)")
            .on_click(cx.listener(|state, _, _, cx| {
                set_flag(state, Some(Flag::Reject));
                cx.notify();
            })),
        SegmentedItem::new("flag-clear", "无", meta.flag.is_none())
            .tooltip("清除旗标 (U)")
            .on_click(cx.listener(|state, _, _, cx| {
                set_flag(state, None);
                cx.notify();
            })),
    ];

    rp_section(cx)
        .gap_2()
        .child(rp_section_header("标记", clear_rating_btn, cx))
        // 评分行
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(div().flex_shrink_0().text_xs().text_color(muted).child("评分"))
                .child(
                    ComponentRating::new("info-panel-rating")
                        .small()
                        .value(cur_val)
                        .max(5)
                        .on_click(cx.listener(|state, &new_val, _window, cx| {
                            let target = match new_val {
                                1 => Rating::One,
                                2 => Rating::Two,
                                3 => Rating::Three,
                                4 => Rating::Four,
                                5 => Rating::Five,
                                _ => Rating::None,
                            };
                            set_rating(state, target);
                            cx.notify();
                        })),
                ),
        )
        // 旗标分段
        .child(rp_segmented(flag_items, cx))
        // 色标行
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_1p5()
                .child(div().flex_shrink_0().text_xs().text_color(muted).child("色标"))
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(render_color_dot(
                            ColorLabel::Red,
                            Some(COLOR_LABEL_RED.into()),
                            "红色标签 (6)",
                            meta.color_label,
                            cx,
                        ))
                        .child(render_color_dot(
                            ColorLabel::Yellow,
                            Some(COLOR_LABEL_YELLOW.into()),
                            "黄色标签 (7)",
                            meta.color_label,
                            cx,
                        ))
                        .child(render_color_dot(
                            ColorLabel::Green,
                            Some(COLOR_LABEL_GREEN.into()),
                            "绿色标签 (8)",
                            meta.color_label,
                            cx,
                        ))
                        .child(render_color_dot(
                            ColorLabel::Blue,
                            Some(COLOR_LABEL_BLUE.into()),
                            "蓝色标签 (9)",
                            meta.color_label,
                            cx,
                        ))
                        .child(render_color_dot(
                            ColorLabel::Purple,
                            Some(COLOR_LABEL_PURPLE.into()),
                            "紫色标签 (Ctrl+6)",
                            meta.color_label,
                            cx,
                        ))
                        .child(render_color_dot(
                            ColorLabel::None,
                            None,
                            "清除颜色标签",
                            meta.color_label,
                            cx,
                        )),
                ),
        )
}

/// 单个色标块：全 `0.5px` 边框；选中态外框用 `primary` 描边高亮；「无」采用透明底 + 清除图标。
fn render_color_dot(
    label: ColorLabel,
    swatch_color: Option<Hsla>,
    tip: &'static str,
    current: ColorLabel,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let is_selected = label == current;
    let theme = cx.theme();
    let border = theme.border;
    let primary = theme.primary;
    let muted = theme.muted_foreground;
    let radius = theme.radius;
    let transparent_border = border.opacity(0.0);

    div()
        .id(SharedString::from(format!("color-dot-{label:?}")))
        .test_support()
        .w(px(22.))
        .h(px(22.))
        .p(px(2.))
        .rounded(radius)
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .border(BORDER_WIDTH)
        .border_color(if is_selected {
            primary
        } else {
            transparent_border
        })
        .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
        .on_click(cx.listener(move |state, _, _, cx| {
            let target = if is_selected { ColorLabel::None } else { label };
            set_color_label(state, target);
            cx.notify();
        }))
        .child(match swatch_color {
            Some(color) => div()
                .w(px(16.))
                .h(px(16.))
                .rounded(radius)
                .bg(color)
                .border(BORDER_WIDTH)
                .border_color(border.opacity(0.6))
                .into_any_element(),
            None => div()
                .w(px(16.))
                .h(px(16.))
                .rounded(radius)
                .border(BORDER_WIDTH)
                .border_color(border)
                .flex()
                .items_center()
                .justify_center()
                .child(Icon::new(IconName::X).size(px(12.)).text_color(muted))
                .into_any_element(),
        })
}

/// 抽取主物种拉丁学名（优先当前选中主体，其次主主体；与展示名重复时省略）。
fn primary_latin_name(meta: &CaptureMeta, selected_idx: Option<u32>, species_name: &str) -> Option<String> {
    let subj = selected_idx
        .and_then(|idx| meta.subjects.iter().find(|s| s.index == idx))
        .or_else(|| meta.subjects.first())?;
    let latin = subj.latin_name.trim();
    if latin.is_empty() || latin == species_name.trim() {
        None
    } else {
        Some(latin.to_string())
    }
}

/// ③ 物种识别：语义状态芯片 + 主物种 + 斜体拉丁学名 + 相似度/间隔 + 失败/候选 + 多主体列表 + 操作行。
fn render_recognition_section(
    state: &AppState,
    meta: &CaptureMeta,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let dark = is_dark(cx);
    let theme = cx.theme();
    let sem = semantic_colors(cx);
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let danger = sem.reject;
    let success = sem.verified;
    let warning = sem.review;
    let primary = theme.primary;
    let secondary_bg = theme.secondary;
    let secondary_hover = theme.secondary_hover;
    let border = theme.border;
    let radius = theme.radius;
    let mono = theme.mono_font_family.clone();

    let (status_label, status_fg, status_bg, status_border) = match meta.recognition_status {
        Some(RecognitionStatus::Confirmed) => (
            "已识别",
            success,
            success.opacity(0.14),
            success.opacity(0.38),
        ),
        Some(RecognitionStatus::NeedsReview) => (
            "待复核",
            warning,
            warning.opacity(0.14),
            warning.opacity(0.40),
        ),
        Some(RecognitionStatus::Unrecognized) => {
            ("未识别", muted, theme.muted.opacity(0.55), border.opacity(0.7))
        }
        None => ("未检测", muted, theme.muted.opacity(0.55), border.opacity(0.7)),
    };
    let status_chip = div()
        .flex_shrink_0()
        .px_1p5()
        .py(px(1.))
        .rounded(radius)
        .bg(status_bg)
        .border(BORDER_WIDTH)
        .border_color(status_border)
        .text_xs()
        .font_medium()
        .text_color(status_fg)
        .child(status_label);

    let species_name = meta
        .taxon_name
        .clone()
        .unwrap_or_else(|| "无记录".to_string());
    let latin_name = primary_latin_name(meta, state.selected_subject_index, &species_name);
    let metric_text = meta.taxon_confidence.map(|conf| match meta.taxon_gap {
        Some(gap) => format!("相似度 {conf:.1}% / 间隔 {gap:.1}"),
        None => format!("相似度 {conf:.1}%"),
    });
    let failure_text = meta
        .failure_stage
        .filter(|&s| s != RecognitionFailureStage::None)
        .map(|s| format!("失败：{}", s.user_message()));
    let candidates_text = (!meta.candidates.is_empty()).then(|| {
        format!(
            "最接近：{}",
            meta.candidates
                .iter()
                .map(|c| match c.confidence {
                    Some(conf) => format!("{} {conf:.1}%", c.display_name),
                    None => c.display_name.clone(),
                })
                .collect::<Vec<_>>()
                .join(" / ")
        )
    });

    let threshold = state.app_config.recognition_review_threshold;
    let gap_threshold = state.app_config.recognition_review_gap_threshold;
    let selected_idx = state.selected_subject_index;

    let mut sec = rp_section(cx)
        .gap_2()
        .child(rp_section_header(
            "物种识别",
            Some(status_chip.into_any_element()),
            cx,
        ))
        .child(
            v_flex()
                .w_full()
                .gap_0p5()
                .child(
                    div()
                        .font_semibold()
                        .text_sm()
                        .text_color(fg)
                        .truncate()
                        .child(species_name),
                )
                .when_some(latin_name, |col, latin| {
                    let tip = latin.clone();
                    col.child(
                        div()
                            .id("info-species-latin")
                            .italic()
                            .text_xs()
                            .text_color(muted)
                            .truncate()
                            .tooltip(move |window, cx| {
                                Tooltip::new(tip.clone()).build(window, cx)
                            })
                            .child(latin),
                    )
                })
                .when_some(metric_text, |col, txt| {
                    col.child(
                        div()
                            .font_family(mono.clone())
                            .text_xs()
                            .text_color(muted)
                            .child(txt),
                    )
                }),
        )
        .when_some(failure_text, |this, txt| {
            this.child(div().text_xs().text_color(danger).child(txt))
        })
        .when_some(candidates_text, |this, txt| {
            this.child(div().text_xs().text_color(muted).child(txt))
        });

    if !meta.subjects.is_empty() {
        let subject_rows: Vec<_> = meta
            .subjects
            .iter()
            .map(|s| {
                let subj_idx = s.index;
                let is_selected = selected_idx == Some(subj_idx);
                let needs_review = s.needs_review(threshold, gap_threshold);
                let status_badge = if s.verified {
                    Some(("已确认", success))
                } else if needs_review {
                    Some(("待复核", warning))
                } else {
                    None
                };
                let conf_text = s.confidence.map(|c| format!("{c:.0}%"));
                let mono_row = mono.clone();

                rp_list_row(
                    SharedString::from(format!("info-subject-row-{subj_idx}")),
                    is_selected,
                    cx,
                )
                .on_click(cx.listener(move |state, _, window, cx| {
                    state.select_subject(subj_idx, cx);
                    state.open_subject_review_in_window(window, cx);
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .text_xs()
                        .text_color(fg)
                        .child(format!("{}. {}", subj_idx + 1, s.display_name)),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1p5()
                        .text_xs()
                        .when_some(conf_text, |row, txt| {
                            row.child(div().font_family(mono_row).text_color(muted).child(txt))
                        })
                        .when_some(status_badge, |row, (label, color)| {
                            row.child(div().text_color(color).child(label))
                        }),
                )
                .into_any_element()
            })
            .collect();

        sec = sec.child(
            v_flex()
                .w_full()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_medium()
                        .text_color(muted)
                        .child(format!("主体 ({})", meta.subjects.len())),
                )
                .children(subject_rows),
        );
    }

    // 检测框开关：浅色宣纸与深岩暗房下均给明确强调底 + 0.5px 强调边框 + 强调字色，消除 ON/OFF 不可辨问题
    let bbox_on = state.show_bbox;
    let bbox_bg = if bbox_on {
        primary.opacity(if dark { 0.22 } else { 0.14 })
    } else {
        secondary_bg
    };
    let bbox_hover_bg = if bbox_on {
        primary.opacity(if dark { 0.30 } else { 0.22 })
    } else {
        secondary_hover
    };
    let bbox_border = if bbox_on { primary } else { border };
    let bbox_fg = if bbox_on { primary } else { fg };

    let toggle_bbox_btn = h_flex()
        .id("btn-toggle-bbox")
        .test_support()
        .flex_1()
        .min_w(px(0.))
        .h(px(24.))
        .px_1p5()
        .rounded(radius)
        .bg(bbox_bg)
        .border(BORDER_WIDTH)
        .border_color(bbox_border)
        .items_center()
        .justify_center()
        .gap_1()
        .cursor_pointer()
        .hover(move |s| s.bg(bbox_hover_bg))
        .tooltip(|window, cx| Tooltip::new("切换检测框显示 (V)").build(window, cx))
        .on_click(|_, window, cx| {
            window.dispatch_action(Box::new(ToggleBbox), cx);
        })
        .child(
            Icon::new(IconName::Scan)
                .size(px(12.))
                .flex_shrink_0()
                .text_color(bbox_fg),
        )
        .child(
            div()
                .min_w(px(0.))
                .truncate()
                .text_xs()
                .when(bbox_on, |el| el.font_semibold())
                .text_color(bbox_fg)
                .child("检测框"),
        );

    sec.child(
        h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap_1()
            .pt_0p5()
            .child(
                Button::new("btn-recognize")
                    .secondary()
                    .xsmall()
                    .flex_1()
                    .justify_center()
                    .icon(IconName::Sparkles)
                    .label("重认")
                    .tooltip("重新识别选中照片 (B)")
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(RecognizeSelected), cx);
                    }),
            )
            .child(toggle_bbox_btn)
            .child(
                Button::new("btn-open-review")
                    .secondary()
                    .xsmall()
                    .flex_1()
                    .justify_center()
                    .icon(IconName::Check)
                    .label("校核")
                    .tooltip("打开主体校核面板 (Shift+R)")
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(OpenSubjectReview), cx);
                    }),
            ),
    )
}

/// ④ 关键词编辑节：已有标签可点 `×` 移除、内联输入框回车/点 `+` 新增、一键观鸟快捷标签。
fn render_keywords_section(
    state: &AppState,
    meta: &CaptureMeta,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let dark = is_dark(cx);
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let primary = theme.primary;
    let chip_bg = theme.muted.opacity(0.45);
    let hover_bg = theme.list_hover;
    let border = theme.border.opacity(0.65);
    let radius = theme.radius;
    let keyword_input = state.keyword_input.clone();

    let count_badge = (!meta.keywords.is_empty())
        .then(|| rp_mono_badge(format!("{}", meta.keywords.len()), None, cx).into_any_element());

    let mut sec = rp_section(cx)
        .gap_1p5()
        .child(rp_section_header("关键词", count_badge, cx));

    if !meta.keywords.is_empty() {
        let chips: Vec<_> = meta
            .keywords
            .iter()
            .enumerate()
            .map(|(i, kw)| {
                let kw_remove = kw.clone();
                let kw_label = kw.clone();
                h_flex()
                    .id(SharedString::from(format!("info-keyword-chip-{i}")))
                    .max_w_full()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py(px(1.))
                    .rounded(radius)
                    .bg(chip_bg)
                    .border(BORDER_WIDTH)
                    .border_color(border)
                    .text_xs()
                    .text_color(fg)
                    .child(div().min_w(px(0.)).truncate().child(kw_label))
                    .child(
                        div()
                            .id(SharedString::from(format!("info-keyword-remove-{i}")))
                            .flex_shrink_0()
                            .cursor_pointer()
                            .rounded(px(2.))
                            .hover(move |s| s.bg(hover_bg))
                            .tooltip(|window, cx| Tooltip::new("移除关键词").build(window, cx))
                            .on_click(cx.listener(move |state, _, _, cx| {
                                state.remove_keyword(&kw_remove);
                                cx.notify();
                            }))
                            .child(Icon::new(IconName::X).size(px(12.)).text_color(muted)),
                    )
            })
            .collect();
        sec = sec.child(h_flex().w_full().flex_wrap().gap_1().children(chips));
    }

    if let Some(input) = keyword_input {
        let input_for_enter = input.clone();
        let input_for_btn = input.clone();
        sec = sec.child(
            h_flex()
                .w_full()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .capture_key_down(cx.listener(
                            move |state, event: &KeyDownEvent, window, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "return")
                                    && !event.is_held
                                {
                                    let val = input_for_enter.read(cx).value().to_string();
                                    if state.add_keyword(&val) {
                                        input_for_enter.update(cx, |s, cx| {
                                            s.set_value("", window, cx);
                                        });
                                        cx.notify();
                                    }
                                    cx.stop_propagation();
                                }
                            },
                        ))
                        .child(Input::new(&input).small().w_full()),
                )
                .child(
                    Button::new("info-keyword-add")
                        .secondary()
                        .xsmall()
                        .flex_shrink_0()
                        .icon(IconName::Plus)
                        .tooltip("添加关键词 (Enter)")
                        .on_click(cx.listener(move |state, _, window, cx| {
                            let val = input_for_btn.read(cx).value().to_string();
                            if state.add_keyword(&val) {
                                input_for_btn.update(cx, |s, cx| {
                                    s.set_value("", window, cx);
                                });
                                cx.notify();
                            }
                        })),
                ),
        );
    }

    // 一键观鸟快捷标签（点击即切换增删，当前已拥有时用强调微底标示）
    let quick_chips: Vec<_> = BIRDING_QUICK_KEYWORDS
        .iter()
        .enumerate()
        .map(|(i, &tag)| {
            let active = meta.keywords.iter().any(|k| k == tag);
            let bg = if active {
                primary.opacity(if dark { 0.20 } else { 0.12 })
            } else {
                chip_bg
            };
            let bd = if active { primary.opacity(0.65) } else { border };
            let txt_color = if active { primary } else { muted };
            div()
                .id(SharedString::from(format!("info-quick-kw-{i}")))
                .px_1p5()
                .py(px(1.))
                .rounded(radius)
                .bg(bg)
                .border(BORDER_WIDTH)
                .border_color(bd)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .text_xs()
                .text_color(txt_color)
                .on_click(cx.listener(move |state, _, _, cx| {
                    if active {
                        state.remove_keyword(tag);
                    } else {
                        state.add_keyword(tag);
                    }
                    cx.notify();
                }))
                .child(if active {
                    format!("✓ {tag}")
                } else {
                    format!("+ {tag}")
                })
        })
        .collect();

    sec.child(h_flex().w_full().flex_wrap().gap_1().children(quick_chips))
}

/// ⑤ 拍摄参数：2×2 曝光四格（0.5px 发丝边框）+ 可折叠扩展 EXIF（相机/镜头/时间/GPS/对焦点）。
fn render_shooting_section(
    state: &AppState,
    meta: &CaptureMeta,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let focal = meta.focal_length.clone().unwrap_or_else(|| "-".to_string());
    let aperture = match &meta.f_number {
        Some(f) if f.starts_with('f') || f.starts_with('F') => f.clone(),
        Some(f) => format!("f/{f}"),
        None => "-".to_string(),
    };
    let shutter = meta
        .exposure_time
        .clone()
        .unwrap_or_else(|| "-".to_string());
    let iso = meta
        .iso
        .map(|v| v.to_string())
        .unwrap_or_else(|| "-".to_string());

    let camera = format_camera_label(meta.camera_make.as_deref(), meta.camera_model.as_deref());
    let lens = meta
        .lens
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let date_taken = meta
        .date_taken
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let gps = match (meta.gps_lat, meta.gps_lon) {
        (Some(lat), Some(lon)) => Some(format!("{lat:.6}, {lon:.6}")),
        _ => None,
    };
    let focus = meta.focus_point.as_ref().map(format_focus_point);

    let has_details = camera.is_some()
        || lens.is_some()
        || date_taken.is_some()
        || gps.is_some()
        || focus.is_some();

    let toggle_btn = has_details.then(|| {
        Button::new("info-exif-toggle")
            .ghost()
            .xsmall()
            .label(if state.info_exif_expanded {
                "收起"
            } else {
                "详情"
            })
            .on_click(cx.listener(|state, _, _, cx| {
                state.info_exif_expanded = !state.info_exif_expanded;
                cx.notify();
            }))
            .into_any_element()
    });

    let mut sec = rp_section(cx)
        .gap_2()
        .child(rp_section_header("拍摄参数", toggle_btn, cx))
        .child(
            v_flex()
                .w_full()
                .gap_1p5()
                .child(
                    h_flex()
                        .w_full()
                        .gap_1p5()
                        .child(exposure_cell("焦距", focal, cx))
                        .child(exposure_cell("光圈", aperture, cx)),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap_1p5()
                        .child(exposure_cell("快门", shutter, cx))
                        .child(exposure_cell("ISO", iso, cx)),
                ),
        );

    if state.info_exif_expanded && has_details {
        let mut details = v_flex().w_full().pt_1().gap_1();
        if let Some(cam) = camera {
            details = details.child(rp_kv_row_with_tooltip(
                "info-exif-camera",
                "相机",
                cam,
                None,
                false,
                cx,
            ));
        }
        if let Some(l) = lens {
            details = details.child(rp_kv_row_with_tooltip(
                "info-exif-lens",
                "镜头",
                l,
                None,
                false,
                cx,
            ));
        }
        if let Some(dt) = date_taken {
            details = details.child(rp_kv_row("时间", dt, None, true, cx));
        }
        if let Some(coords) = gps {
            details = details.child(rp_kv_row_with_tooltip(
                "info-exif-gps",
                "位置",
                coords,
                None,
                true,
                cx,
            ));
        }
        if let Some(fp) = focus {
            details = details.child(rp_kv_row("对焦", fp, None, true, cx));
        }
        sec = sec.child(details);
    }

    sec
}

/// 曝光参数单格：基于 `rp_inset_box`（0.5px 边框 + 等宽加粗数值）。
fn exposure_cell(
    label: &'static str,
    value: String,
    cx: &gpui_kit::App,
) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let mono = theme.mono_font_family.clone();

    rp_inset_box(cx)
        .flex_1()
        .min_w(px(0.))
        .px_2()
        .py_1p5()
        .gap_0p5()
        .child(div().text_xs().text_color(muted).child(label))
        .child(
            div()
                .font_family(mono)
                .font_semibold()
                .text_xs()
                .text_color(fg)
                .truncate()
                .child(value),
        )
}

/// 派生紧凑格式徽标文本（优先取真实扩展名大写如 `JPG`/`CR3`/`NEF`，回退 `primary_format`）。
fn format_badge_label(meta: &CaptureMeta) -> Option<String> {
    if let Some(ext) = Path::new(&meta.primary_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        return Some(ext.to_uppercase());
    }
    let fmt = meta.primary_format.trim();
    if !fmt.is_empty() && !fmt.eq_ignore_ascii_case("OTHER") {
        Some(fmt.to_uppercase())
    } else {
        None
    }
}

/// 文件体积格式化（0 B / KB / MB / GB）。
fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b >= KB * KB * KB {
        format!("{:.2} GB", b / (KB * KB * KB))
    } else if b >= KB * KB {
        format!("{:.1} MB", b / (KB * KB))
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// 合并相机品牌与型号，避免 `"NIKON CORPORATION NIKON Z 8"` 类重复前缀。
fn format_camera_label(make: Option<&str>, model: Option<&str>) -> Option<String> {
    let make = make.map(str::trim).filter(|s| !s.is_empty());
    let model = model.map(str::trim).filter(|s| !s.is_empty());
    match (make, model) {
        (Some(mk), Some(md)) => {
            let mk_first = mk.split_whitespace().next().unwrap_or(mk);
            if md.to_lowercase().starts_with(&mk_first.to_lowercase()) {
                Some(md.to_string())
            } else {
                Some(format!("{mk} {md}"))
            }
        }
        (None, Some(md)) => Some(md.to_string()),
        (Some(mk), None) => Some(mk.to_string()),
        (None, None) => None,
    }
}

/// 对焦点摘要文案（形态 + 百分比坐标）。
fn format_focus_point(fp: &FocusPoint) -> String {
    let shape = match fp.shape {
        FocusShape::Point => "点",
        FocusShape::Circle => "圆",
        FocusShape::Rectangle => "框",
    };
    let x_pct = (fp.x * 100.0).round() as i32;
    let y_pct = (fp.y * 100.0).round() as i32;
    format!("{shape} ({x_pct}%, {y_pct}%)")
}

#[cfg(test)]
mod tests {
    use super::{format_badge_label, format_camera_label, format_file_size, format_focus_point};
    use photo_domain::{CaptureMeta, ColorLabel, FocusPoint, FocusShape, Rating};

    fn dummy_meta(path: &str, fmt: &str) -> CaptureMeta {
        CaptureMeta {
            index: 0,
            base_name: "DSC_0001".to_string(),
            primary_path: path.to_string(),
            primary_format: fmt.to_string(),
            file_size: Some(2_097_152),
            date_taken: None,
            extensions: vec![],
            camera_make: None,
            camera_model: None,
            lens: None,
            exposure_time: None,
            f_number: None,
            iso: None,
            focal_length: None,
            image_width: Some(6000),
            image_height: Some(4000),
            gps_lat: None,
            gps_lon: None,
            focus_point: None,
            rating: Rating::None,
            color_label: ColorLabel::None,
            flag: None,
            keywords: vec![],
            taxon_name: None,
            taxon_confidence: None,
            taxon_gap: None,
            recognition_status: None,
            taxon_bbox: None,
            subjects: vec![],
            failure_stage: None,
            candidates: vec![],
            has_adjustments: false,
            has_crop: false,
            crop_hash: 0,
        }
    }

    #[test]
    fn test_format_badge_label_prefers_real_extension() {
        assert_eq!(
            format_badge_label(&dummy_meta("/p/DSC_1.cr3", "CR3")).as_deref(),
            Some("CR3")
        );
        assert_eq!(
            format_badge_label(&dummy_meta("/p/DSC_1.jpg", "JPEG")).as_deref(),
            Some("JPG")
        );
        assert_eq!(
            format_badge_label(&dummy_meta("/p/noext", "JPEG")).as_deref(),
            Some("JPEG")
        );
        assert_eq!(format_badge_label(&dummy_meta("/p/noext", "OTHER")), None);
    }

    #[test]
    fn test_format_file_size_units() {
        assert_eq!(format_file_size(0), "0 B");
        assert_eq!(format_file_size(512), "512 B");
        assert_eq!(format_file_size(2048), "2 KB");
        assert_eq!(format_file_size(12 * 1024 * 1024), "12.0 MB");
    }

    #[test]
    fn test_format_camera_label_deduplicates_brand_prefix() {
        assert_eq!(
            format_camera_label(Some("NIKON CORPORATION"), Some("NIKON Z 8")).as_deref(),
            Some("NIKON Z 8")
        );
        assert_eq!(
            format_camera_label(Some("Sony"), Some("ILCE-1")).as_deref(),
            Some("Sony ILCE-1")
        );
        assert_eq!(format_camera_label(None, Some("EOS R5")).as_deref(), Some("EOS R5"));
        assert_eq!(format_camera_label(Some("  "), None), None);
    }

    #[test]
    fn test_format_focus_point_all_shapes() {
        let pt = FocusPoint::point(0.5, 0.42);
        assert_eq!(format_focus_point(&pt), "点 (50%, 42%)");
        let cir = FocusPoint {
            x: 0.25,
            y: 0.75,
            width: 0.1,
            height: 0.1,
            shape: FocusShape::Circle,
        };
        assert_eq!(format_focus_point(&cir), "圆 (25%, 75%)");
        let rect = FocusPoint {
            x: 0.1,
            y: 0.2,
            width: 0.3,
            height: 0.3,
            shape: FocusShape::Rectangle,
        };
        assert_eq!(format_focus_point(&rect), "框 (10%, 20%)");
    }
}
