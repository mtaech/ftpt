//! 右栏「校核」面板（极简暗房风格，对齐 #4 §4.3：单只校核态 + 同种聚合裁片墙 + 独立键位上下文）。
//!
//! 视觉与交互约定：
//! - 统一走 `rp_shell`（固定 `sticky_top` + 贴右缘滚动区），外层保留 `SubjectReview` / `SubjectReviewSearch` 键位上下文与焦点；
//! - 裁片严格通过 `single_crop_max_box` / `cluster_crop_max_box` + `fit_crop_box` 随 `right_panel_width` 响应式定宽高，避免 GPUI `img()` 撑破；
//! - 全 `0.5px` 边框、全 `cx.theme()` 令牌、最小 `12px` 字号、零中点 `·`、零阴影、零左彩条；
//! - 240–480px 全宽与 1366×768 视口下无溢出、无裁切。

use gpui_kit::assets::IconName;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    v_flex,
};
use gpui_kit::{
    AnyElement, Context, IntoElement, MouseButton, SharedString, TestSupportExt as _, Window, div,
    img, prelude::*, px,
};
use photo_domain::{CaptureMeta, RecognitionFailureStage, SubjectSource, SubjectSummary};

use crate::actions::RecognizeSelected;
use crate::model::subject_review::{
    SpeciesCluster, aggregate_subjects_by_species, cluster_crop_max_box, fit_crop_box,
    next_review_subject, single_crop_max_box,
};
use crate::state::AppState;
use crate::state::review_ops::{
    confirm_subject, delete_subject, pick_subject_candidate, request_cluster_crops,
    request_subject_crop, set_subject_manual_taxon,
};
use crate::theme::{BORDER_WIDTH, semantic_colors, viewing_canvas_style};
use crate::views::right_panel::components::{
    rp_body, rp_empty_state, rp_inset_box, rp_list_row, rp_mono_badge, rp_section,
    rp_section_first, rp_section_header, rp_shell,
};

/// 渲染右栏「校核」面板（支持单只校核态与同种聚合核对态切换）。
pub fn render_subject_review_panel(
    state: &mut AppState,
    window: &mut Window,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    if state.catalog_search_open {
        state.ensure_catalog_search_input(window, cx);
    }

    let key_ctx = if state.catalog_search_open {
        "SubjectReviewSearch"
    } else {
        "SubjectReview"
    };
    let focus_handle = state.subject_review_focus_handle.clone();
    let review_scroll = state.review_scroll.clone();

    let Some(meta) = state.primary_selected_meta().cloned() else {
        return v_flex()
            .id("subject-review-panel")
            .test_support()
            .key_context(key_ctx)
            .when_some(focus_handle, |d, handle| d.track_focus(&handle))
            .size_full()
            .min_h(px(0.))
            .child(rp_empty_state(
                "subject-review-empty",
                "未选择图片",
                None,
                cx,
            ))
            .into_any_element();
    };

    if meta.subjects.is_empty() {
        let is_busy = state.is_recognizing || state.is_scanning;
        let is_empty_file = meta.is_empty_source();
        let recognize_btn = Button::new("review-recognize-btn")
            .xsmall()
            .secondary()
            .icon(IconName::Sparkles)
            .label(if state.is_recognizing {
                "识别中…"
            } else {
                "识别当前图"
            })
            .disabled(is_busy || is_empty_file)
            .tooltip(if is_empty_file {
                "源文件为空（0 字节），无法识别"
            } else if state.is_recognizing {
                "识别进行中"
            } else {
                "识别当前照片 (B)"
            })
            .on_click(|_, window, cx| {
                window.dispatch_action(Box::new(RecognizeSelected), cx);
            })
            .into_any_element();

        let empty_actions = v_flex()
            .items_center()
            .gap_1p5()
            .child(recognize_btn)
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .text_center()
                    .child("或在预览画布按住 Shift 拖拽手动框选"),
            )
            .into_any_element();

        return v_flex()
            .id("subject-review-panel")
            .test_support()
            .key_context(key_ctx)
            .when_some(focus_handle, |d, handle| d.track_focus(&handle))
            .size_full()
            .min_h(px(0.))
            .child(rp_empty_state(
                "subject-review-empty",
                "暂无主体",
                Some(empty_actions),
                cx,
            ))
            .into_any_element();
    }

    // 面板打开但尚未选中有效主体时，自动定位到首个待复核主体（或主主体）并加载裁片
    let active_idx = state
        .selected_subject_index
        .filter(|&idx| meta.subjects.iter().any(|s| s.index == idx))
        .unwrap_or_else(|| {
            let threshold = state.app_config.recognition_review_threshold;
            let gap_threshold = state.app_config.recognition_review_gap_threshold;
            let picked = next_review_subject(&meta.subjects, None, threshold, gap_threshold)
                .unwrap_or(meta.subjects[0].index);
            state.selected_subject_index = Some(picked);
            picked
        });

    if let Some(species) = state.subject_cluster_species.clone() {
        request_cluster_crops(state, &species, cx);
    } else {
        request_subject_crop(state, cx);
    }

    let clusters = aggregate_subjects_by_species(&meta.subjects);
    let (sticky_top, body) = if let Some(species) = state.subject_cluster_species.clone() {
        let cluster = clusters.iter().find(|c| c.display_name == species);
        let count = cluster.map(|c| c.count).unwrap_or(0);
        let top = render_cluster_sticky_top(&species, count, cx);
        let content = render_cluster_wall_body(state, &meta, &species, &clusters, cx);
        (top, content)
    } else {
        let active_pos = meta
            .subjects
            .iter()
            .position(|s| s.index == active_idx)
            .unwrap_or(0);
        let subject = &meta.subjects[active_pos];
        let top = render_single_sticky_top(state, subject, active_pos, meta.subjects.len(), cx);
        let content = render_single_subject_body(state, &meta, subject, &clusters, cx);
        (top, content)
    };

    let on_panel_mouse_down = cx.listener(move |this, _, window, cx| {
        if !this.subject_review_focus {
            this.subject_review_focus = true;
            cx.notify();
        }
        if !this.catalog_search_open
            && let Some(handle) = this.subject_review_focus_handle.clone()
        {
            handle.focus(window, cx);
        }
    });

    rp_shell(
        "subject-review-panel",
        "review-scroll",
        &review_scroll,
        Some(sticky_top),
        body,
        None,
        cx,
    )
    .key_context(key_ctx)
    .when_some(focus_handle, |d, handle| d.track_focus(&handle))
    .on_mouse_down(MouseButton::Left, on_panel_mouse_down)
    .into_any_element()
}

/// 单只校核态固定顶栏：`<` `#N` `pos/total` `>` + 状态 Tag + 键盘激活态 `1-5` 徽标。
fn render_single_sticky_top(
    state: &AppState,
    subject: &SubjectSummary,
    active_pos: usize,
    total_subjects: usize,
    cx: &mut Context<AppState>,
) -> AnyElement {
    let theme = cx.theme();
    let sem = semantic_colors(cx);
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let border = theme.border;
    let radius = theme.radius;
    let mono = theme.mono_font_family.clone();

    let threshold = state.app_config.recognition_review_threshold;
    let gap_threshold = state.app_config.recognition_review_gap_threshold;
    let needs_review = subject.needs_review(threshold, gap_threshold);

    let index_accent = if subject.verified {
        sem.verified
    } else if needs_review {
        sem.review
    } else {
        sem.bbox_selected
    };

    let (status_label, status_fg, status_bg, status_border) =
        if subject.source == SubjectSource::Manual {
            ("人工指定", muted, theme.muted.opacity(0.55), border.opacity(0.7))
        } else if subject.verified {
            (
                "已确认",
                sem.verified,
                sem.verified.opacity(0.14),
                sem.verified.opacity(0.38),
            )
        } else if needs_review {
            (
                "待复核",
                sem.review,
                sem.review.opacity(0.14),
                sem.review.opacity(0.40),
            )
        } else {
            ("自动识别", muted, theme.muted.opacity(0.55), border.opacity(0.7))
        };
    let status_tag = div()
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

    let kbd_badge = state.subject_review_focus.then(|| {
        rp_mono_badge("1-5", None, cx)
            .id("review-kbd-badge")
            .test_support()
            .tooltip(|window, cx| {
                Tooltip::new("校核键盘快捷键已激活：1-5 改判候选，Enter 确认，Esc 退出")
                    .build(window, cx)
            })
    });

    h_flex()
        .w_full()
        .min_w(px(0.))
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_1()
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(2.))
                .child(
                    Button::new("review-prev-subject")
                        .xsmall()
                        .ghost()
                        .label("<")
                        .disabled(total_subjects <= 1)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.step_review_subject(-1, cx);
                        })),
                )
                .child(
                    div()
                        .px_1p5()
                        .py(px(1.))
                        .rounded(radius)
                        .bg(index_accent.opacity(0.16))
                        .border(BORDER_WIDTH)
                        .border_color(index_accent.opacity(0.55))
                        .font_family(mono.clone())
                        .text_xs()
                        .font_semibold()
                        .text_color(fg)
                        .child(format!("#{}", subject.index + 1)),
                )
                .child(
                    div()
                        .px_0p5()
                        .font_family(mono)
                        .text_xs()
                        .text_color(muted)
                        .child(format!("{}/{}", active_pos + 1, total_subjects)),
                )
                .child(
                    Button::new("review-next-subject")
                        .xsmall()
                        .ghost()
                        .label(">")
                        .disabled(total_subjects <= 1)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.step_review_subject(1, cx);
                        })),
                ),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .child(status_tag)
                .when_some(kbd_badge, |row, badge| row.child(badge)),
        )
        .into_any_element()
}

/// 单只校核态滚动主体：裁片框 + 物种主信息 + xsmall 操作行 + 名录搜索 + Top-5 候选 + 本张聚合。
fn render_single_subject_body(
    state: &AppState,
    meta: &CaptureMeta,
    subject: &SubjectSummary,
    clusters: &[SpeciesCluster],
    cx: &mut Context<AppState>,
) -> AnyElement {
    let theme = cx.theme();
    let sem = semantic_colors(cx);
    let canvas = viewing_canvas_style(state.app_config.viewing_background, cx);
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let border_subtle = theme.border.opacity(0.6);
    let surface_muted = theme.muted;
    let surface_popover = theme.popover;
    let list_hover = theme.list_hover;
    let radius = theme.radius;
    let danger_color = sem.reject;
    let mono = theme.mono_font_family.clone();

    let subj_idx = subject.index;
    let delete_pending = state.subject_delete_confirm == Some(subj_idx);

    let crop = state
        .subject_crop_image
        .as_ref()
        .filter(|(p, idx, _)| p == &meta.primary_path && *idx == subj_idx)
        .map(|(_, _, c)| c.clone());
    let (crop_max_w, crop_max_h) = single_crop_max_box(state.right_panel_width);

    let metric_line = if subject.source == SubjectSource::Manual {
        None
    } else if let Some(conf) = subject.confidence {
        Some(match subject.gap_to_runner_up {
            Some(gap) => format!("相似度 {conf:.1}% / 间隔 {gap:.1}"),
            None => format!("相似度 {conf:.1}%"),
        })
    } else {
        None
    };

    let failure_line = (subject.failure != RecognitionFailureStage::None)
        .then(|| subject.failure.user_message().to_string());

    let show_latin = !subject.latin_name.trim().is_empty()
        && subject.latin_name.trim() != subject.display_name.trim();
    let display_name = subject.display_name.clone();
    let species_tip = display_name.clone();
    let latin_name = subject.latin_name.clone();
    let latin_tip = latin_name.clone();

    // ── ① 裁片框（144px 居中 Zone A 零彩度画布盒，响应式适配 240–480px 零裁切） ──
    let crop_box = rp_inset_box(cx)
        .id("review-subject-crop")
        .test_support()
        .h(px(144.))
        .bg(canvas.tile_well)
        .overflow_hidden()
        .items_center()
        .justify_center()
        .child(if let Some(crop) = crop {
            let (fit_w, fit_h) = fit_crop_box(crop_max_w, crop_max_h, crop.width, crop.height);
            img(crop.image)
                .w(px(fit_w))
                .h(px(fit_h))
                .id("review-subject-crop-img")
                .test_support()
                .into_any_element()
        } else {
            div()
                .text_xs()
                .text_color(canvas.ink_muted)
                .child("载入裁片")
                .into_any_element()
        });

    // ── ② 物种主信息（14px 主名 + 斜体学名 + 等宽相似度/间隔 + 失败原因） ──
    let species_info = v_flex()
        .w_full()
        .min_w(px(0.))
        .gap_0p5()
        .child(
            div()
                .id("review-subject-species")
                .test_support()
                .w_full()
                .min_w(px(0.))
                .text_sm()
                .font_semibold()
                .text_color(fg)
                .truncate()
                .tooltip(move |window, cx| Tooltip::new(species_tip.clone()).build(window, cx))
                .child(display_name),
        )
        .when(show_latin, |col| {
            col.child(
                div()
                    .id("review-subject-latin")
                    .w_full()
                    .min_w(px(0.))
                    .italic()
                    .text_xs()
                    .text_color(muted)
                    .truncate()
                    .tooltip(move |window, cx| Tooltip::new(latin_tip.clone()).build(window, cx))
                    .child(latin_name),
            )
        })
        .when_some(metric_line, |col, text| {
            col.child(
                div()
                    .font_family(mono.clone())
                    .text_xs()
                    .text_color(muted)
                    .child(text),
            )
        })
        .when_some(failure_line, |col, text| {
            col.child(div().text_xs().text_color(danger_color).child(text))
        });

    // ── ③ 统一 xsmall 操作行（确认 / 名录搜索 / 删除含原地二次确认） ──
    let confirm_btn = {
        let btn = Button::new("review-confirm-btn")
            .xsmall()
            .label(if subject.verified {
                "已确认"
            } else {
                "确认"
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                confirm_subject(this, subj_idx, cx);
            }));
        if subject.verified {
            btn.secondary()
        } else {
            btn.primary()
        }
    };

    let actions_row = h_flex()
        .w_full()
        .flex_wrap()
        .items_center()
        .gap_1p5()
        .child(confirm_btn)
        .child(
            Button::new("review-catalog-btn")
                .xsmall()
                .secondary()
                .label(if state.catalog_search_open {
                    "收起名录"
                } else {
                    "名录搜索"
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    if this.catalog_search_open {
                        this.close_catalog_search();
                        cx.notify();
                    } else {
                        this.open_catalog_search(Some(window), cx);
                    }
                })),
        )
        .when(!delete_pending, |row| {
            row.child(
                Button::new("review-delete-btn")
                    .xsmall()
                    .ghost()
                    .label("删除")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.subject_delete_confirm = Some(subj_idx);
                        cx.notify();
                    })),
            )
        })
        .when(delete_pending, |row| {
            row.child(
                Button::new("review-delete-confirm-btn")
                    .xsmall()
                    .danger()
                    .label("确认删除")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        delete_subject(this, subj_idx, cx);
                    })),
            )
            .child(
                Button::new("review-delete-cancel-btn")
                    .xsmall()
                    .ghost()
                    .label("取消")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.subject_delete_confirm = None;
                        cx.notify();
                    })),
            )
        });

    let mut root = rp_body().child(
        rp_section_first()
            .gap_2()
            .child(crop_box)
            .child(species_info)
            .child(actions_row),
    );

    // ── ④ 内联名录搜索区（条件段 + 输入框 + rp_list_row 双行结果） ──
    if state.catalog_search_open {
        let mut search_box = rp_section(cx)
            .id("review-catalog-search")
            .test_support()
            .child(rp_section_header("名录指定", None, cx));

        if let Some(input) = state.catalog_search_input.clone() {
            search_box = search_box.child(Input::new(&input).small().w_full());
        }

        if !state.catalog_search_results.is_empty() {
            let hit_rows: Vec<AnyElement> = state
                .catalog_search_results
                .iter()
                .take(15)
                .enumerate()
                .map(|(i, taxon)| {
                    let taxon_clone = taxon.clone();
                    let primary_label = if taxon.cn_name.is_empty() {
                        taxon.latin_name.clone()
                    } else {
                        taxon.cn_name.clone()
                    };
                    let secondary_label = (!taxon.cn_name.is_empty()
                        && !taxon.latin_name.is_empty())
                    .then(|| taxon.latin_name.clone());

                    rp_list_row(
                        SharedString::from(format!("review-catalog-hit-{i}")),
                        false,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        set_subject_manual_taxon(this, subj_idx, taxon_clone.clone(), cx);
                    }))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(0.))
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(fg)
                                    .truncate()
                                    .child(primary_label),
                            )
                            .when_some(secondary_label, |col, latin| {
                                col.child(
                                    div()
                                        .italic()
                                        .text_xs()
                                        .text_color(muted)
                                        .truncate()
                                        .child(latin),
                                )
                            }),
                    )
                    .into_any_element()
                })
                .collect();

            search_box = search_box.child(v_flex().w_full().gap_1().children(hit_rows));
        } else if !state.catalog_search_query.trim().is_empty() {
            search_box = search_box.child(div().text_xs().text_color(muted).child("无匹配物种"));
        }

        root = root.child(search_box);
    }

    // ── ⑤ Top-5 备选候选区（rp_list_row + 1..5 等宽序号槽，点击即改判确认） ──
    let mut cand_section = rp_section(cx).child(rp_section_header("备选候选", None, cx));

    if subject.candidates.is_empty() {
        cand_section = cand_section.child(div().text_xs().text_color(muted).child("无备选"));
    } else {
        let cand_rows: Vec<AnyElement> = subject
            .candidates
            .iter()
            .take(5)
            .enumerate()
            .map(|(cand_idx, cand)| {
                let score_text = cand
                    .confidence
                    .map(|c| format!("{c:.1}%"))
                    .unwrap_or_else(|| "-".to_string());
                let mono_row = mono.clone();

                let cand_latin = (!cand.latin_name.trim().is_empty()
                    && cand.latin_name.trim() != cand.display_name.trim())
                .then(|| cand.latin_name.clone());

                rp_list_row(
                    SharedString::from(format!("review-candidate-{subj_idx}-{cand_idx}")),
                    false,
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    pick_subject_candidate(this, subj_idx, cand_idx, cx);
                }))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w(px(0.))
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .w(px(18.))
                                .h(px(18.))
                                .flex_shrink_0()
                                .rounded(radius)
                                .bg(surface_muted)
                                .border(BORDER_WIDTH)
                                .border_color(border_subtle)
                                .flex()
                                .items_center()
                                .justify_center()
                                .font_family(mono_row.clone())
                                .text_xs()
                                .font_medium()
                                .text_color(muted)
                                .child(format!("{}", cand_idx + 1)),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w(px(0.))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(fg)
                                        .truncate()
                                        .child(cand.display_name.clone()),
                                )
                                .when_some(cand_latin, |col, latin| {
                                    col.child(
                                        div()
                                            .italic()
                                            .text_xs()
                                            .text_color(muted)
                                            .truncate()
                                            .child(latin),
                                    )
                                }),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .font_family(mono_row)
                        .text_xs()
                        .text_color(muted)
                        .child(score_text),
                )
                .into_any_element()
            })
            .collect();

        cand_section = cand_section.child(v_flex().w_full().gap_1().children(cand_rows));
    }
    root = root.child(cand_section);

    // ── ⑥ 本张物种聚合 Chip 列表（独立 0.5px 边框 Chip + gap_1p5，零中点） ──
    if !clusters.is_empty() {
        let cluster_chips: Vec<AnyElement> = clusters
            .iter()
            .enumerate()
            .map(|(i, cluster)| {
                let species_key = cluster.display_name.clone();
                let mono_chip = mono.clone();
                h_flex()
                    .id(SharedString::from(format!("review-cluster-chip-{i}")))
                    .test_support()
                    .max_w_full()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py(px(3.))
                    .rounded(radius)
                    .bg(surface_popover)
                    .border(BORDER_WIDTH)
                    .border_color(border_subtle)
                    .cursor_pointer()
                    .hover(move |s| s.bg(list_hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.enter_species_cluster(species_key.clone(), cx);
                    }))
                    .child(
                        div()
                            .min_w(px(0.))
                            .text_xs()
                            .text_color(fg)
                            .truncate()
                            .child(cluster.display_name.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(mono_chip)
                            .text_xs()
                            .text_color(muted)
                            .child(format!("×{}", cluster.count)),
                    )
                    .into_any_element()
            })
            .collect();

        root = root.child(
            rp_section(cx)
                .child(rp_section_header("本张聚合", None, cx))
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap_1p5()
                        .children(cluster_chips),
                ),
        );
    }

    root.into_any_element()
}

/// 同种聚合裁片墙固定顶栏：「返回」按钮 + 物种名 + `N只` 等宽徽标。
fn render_cluster_sticky_top(
    species: &str,
    count: usize,
    cx: &mut Context<AppState>,
) -> AnyElement {
    let fg = cx.theme().foreground;
    let species_title = species.to_string();
    let species_tip = species_title.clone();

    h_flex()
        .w_full()
        .min_w(px(0.))
        .items_center()
        .justify_between()
        .gap_1p5()
        .child(
            Button::new("review-cluster-back")
                .xsmall()
                .ghost()
                .label("返回")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.exit_species_cluster(cx);
                })),
        )
        .child(
            h_flex()
                .flex_1()
                .min_w(px(0.))
                .items_center()
                .justify_end()
                .gap_1p5()
                .child(
                    div()
                        .id("review-cluster-species")
                        .min_w(px(0.))
                        .text_xs()
                        .font_semibold()
                        .text_color(fg)
                        .truncate()
                        .tooltip(move |window, cx| {
                            Tooltip::new(species_tip.clone()).build(window, cx)
                        })
                        .child(species_title),
                )
                .child(rp_mono_badge(format!("{count}只"), None, cx)),
        )
        .into_any_element()
}

/// 同种聚合裁片墙滚动主体：可选学名 + 2 列响应式裁片网格（按相似度升序，一眼找离群个体）。
fn render_cluster_wall_body(
    state: &AppState,
    meta: &CaptureMeta,
    species: &str,
    clusters: &[SpeciesCluster],
    cx: &mut Context<AppState>,
) -> AnyElement {
    let theme = cx.theme();
    let sem = semantic_colors(cx);
    let canvas = viewing_canvas_style(state.app_config.viewing_background, cx);
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let border_subtle = theme.border.opacity(0.6);
    let surface_popover = theme.popover;
    let selection_bg = theme.selection;
    let list_hover = theme.list_hover;
    let warning_color = sem.review;
    let success_color = sem.verified;
    let primary_color = theme.primary;
    let radius = theme.radius;
    let mono = theme.mono_font_family.clone();

    let threshold = state.app_config.recognition_review_threshold;
    let gap_threshold = state.app_config.recognition_review_gap_threshold;
    let (cell_max_w, cell_max_h) = cluster_crop_max_box(state.right_panel_width);

    let cluster = clusters.iter().find(|c| c.display_name == species);
    let indices: Vec<u32> = cluster
        .map(|c| c.subject_indices.clone())
        .unwrap_or_default();
    let latin = cluster
        .map(|c| c.latin_name.clone())
        .filter(|l| !l.trim().is_empty() && l.trim() != species.trim());

    let mut grid = v_flex().w_full().gap_2();
    for pair in indices.chunks(2) {
        let mut row = h_flex().w_full().items_stretch().gap_1p5();
        for &subj_idx in pair {
            let Some(subj) = meta.subjects.iter().find(|s| s.index == subj_idx) else {
                continue;
            };
            let is_selected = state.selected_subject_index == Some(subj_idx);
            let needs_review = subj.needs_review(threshold, gap_threshold);
            let crop = state.subject_cluster_crops.get(&subj_idx).cloned();
            let card_border = if is_selected {
                primary_color
            } else if needs_review {
                warning_color.opacity(0.85)
            } else {
                border_subtle
            };
            let card_bg = if is_selected {
                selection_bg
            } else {
                surface_popover
            };
            let score_label = if subj.source == SubjectSource::Manual {
                "人工".to_string()
            } else if subj.failure != RecognitionFailureStage::None {
                "待复核".to_string()
            } else if let Some(conf) = subj.confidence {
                format!("{conf:.1}%")
            } else {
                "-".to_string()
            };
            let mono_cell = mono.clone();

            row = row.child(
                v_flex()
                    .id(SharedString::from(format!(
                        "review-cluster-item-{subj_idx}"
                    )))
                    .test_support()
                    .flex_1()
                    .min_w(px(0.))
                    .gap_1()
                    .p_1()
                    .rounded(radius)
                    .bg(card_bg)
                    .border(BORDER_WIDTH)
                    .border_color(card_border)
                    .cursor_pointer()
                    .hover(move |s| s.bg(list_hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_subject(subj_idx, cx);
                    }))
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "review-cluster-crop-{subj_idx}"
                            )))
                            .test_support()
                            .w_full()
                            .h(px(80.))
                            .rounded(radius)
                            .bg(canvas.tile_well)
                            .border(BORDER_WIDTH)
                            .border_color(border_subtle)
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(if let Some(crop) = crop {
                                let (fw, fh) =
                                    fit_crop_box(cell_max_w, cell_max_h, crop.width, crop.height);
                                img(crop.image)
                                    .w(px(fw))
                                    .h(px(fh))
                                    .id(SharedString::from(format!(
                                        "review-cluster-crop-img-{subj_idx}"
                                    )))
                                    .test_support()
                                    .into_any_element()
                            } else {
                                div()
                                    .text_xs()
                                    .text_color(canvas.ink_muted)
                                    .child("载入中")
                                    .into_any_element()
                            }),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .font_family(mono_cell)
                            .text_xs()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_medium()
                                    .text_color(fg)
                                    .child(format!("#{}", subj_idx + 1)),
                            )
                            .child(
                                div()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_color(if subj.verified {
                                        success_color
                                    } else if needs_review {
                                        warning_color
                                    } else {
                                        muted
                                    })
                                    .child(score_label),
                            ),
                    ),
            );
        }
        if pair.len() == 1 {
            row = row.child(div().flex_1().min_w(px(0.)));
        }
        grid = grid.child(row);
    }

    rp_section_first()
        .id("review-cluster-wall")
        .test_support()
        .gap_2()
        .when_some(latin, |this, latin_str| {
            this.child(
                div()
                    .w_full()
                    .min_w(px(0.))
                    .italic()
                    .text_xs()
                    .text_color(muted)
                    .truncate()
                    .child(latin_str),
            )
        })
        .child(grid)
        .into_any_element()
}
