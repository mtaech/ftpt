//! 图库筛选栏与独立左对齐动作栏（仅网格态渲染）。
//!
//! 严格两行分离架构（符合 DESIGN_SYSTEM §4.1）：
//! - Row 1（36px，底 0.5px 发丝线）：紧凑搜索框 + 高频观鸟快筛（全部 / 入选 / 待复核 / 未识别）+ 更多筛选开关
//!   | 右侧：排序下拉 + 升降序 + 堆叠模式速切 + 列数下拉
//! - 条件激活筛选芯片条（有筛选时显现，全部中文化、零 `{:?}` 泄露、零 `·`，逐项 `×` + 清除全部）
//! - 可展开内联高级筛选面板（紧凑 2 行：格式 / 星级 / 旗标 / 识别态 / 色标 / 物种 / 镜头 / 0B 空文件）
//! - Row 2（34px，底 0.5px 发丝线，严格左对齐）：
//!   - 本地目录：AI 识别 / 连拍选优 / 入选 / 淘汰 / 导出 / 保存 / 近重复 / 重命名 / 重扫 / 已选计数
//!   - 可移动存储卡（SD/CF）：隐藏本地破坏性/非适用动作，提供 仅 JPEG / 含 RAW + 仅本层 / 含子目录 + 导入…

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::dock::DockPlacement;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
    combobox::Combobox,
    h_flex,
    input::Input,
    select::Select,
    v_flex,
};
use gpui_kit::{
    App, ClickEvent, Context, EntityId, Hsla, IntoElement, Window, div, prelude::*, px,
};
use photo_config::StackMode;
use photo_domain::{ColorLabel, Flag, ImageFormat, Rating, RecognitionFilter, SortDirection};

use crate::actions::{
    BurstCull, Export, RecognizeAllUnrecognized, RecognizeSelected, Rescan, SetFlagPick,
    SetFlagReject,
};
use crate::model::filter::{
    default_filter_criteria, has_active_filters, review_queue_summary,
};
use crate::state::AppState;
use crate::state::engine_ops::{defer_entity_action, open_import_from, start_scan};
use crate::theme::{
    BORDER_WIDTH, COLOR_LABEL_BLUE, COLOR_LABEL_GREEN, COLOR_LABEL_PURPLE, COLOR_LABEL_RED,
    COLOR_LABEL_YELLOW, hex_to_hsla, semantic_colors,
};
use crate::views::dock_panels::{DockPanelKind, activate_panel};

const SEARCH_PLACEHOLDER: &str = "搜索物种/文件";

thread_local! {
    static SYNCED_SEARCH_PLACEHOLDER_ENTITY: std::cell::Cell<Option<EntityId>> =
        const { std::cell::Cell::new(None) };
}

pub fn render_filter_bar(
    state: &AppState,
    window: &mut Window,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    // 镜头 / 物种下拉的候选项随目录变化：扫描完成后重建一次。
    // 渲染期才有 window（set_items 需要），所以走 defer_in 把实体先归还再改。
    if state.filter_options_generation != state.scan_generation {
        cx.defer_in(window, |state, window, cx| {
            state.sync_filter_option_selects(window, cx);
        });
    }

    // 把检索框占位文案收敛为适配 1366×768 的简短提示（按实体 ID 只同步一次）
    if let Some(search_input) = state.search_input.as_ref() {
        let id = search_input.entity_id();
        let needs_sync = SYNCED_SEARCH_PLACEHOLDER_ENTITY.with(|cell| {
            if cell.get() == Some(id) {
                false
            } else {
                cell.set(Some(id));
                true
            }
        });
        if needs_sync {
            cx.defer_in(window, |state, window, cx| {
                if let Some(input) = state.search_input.clone() {
                    input.update(cx, |s, cx| s.set_placeholder(SEARCH_PLACEHOLDER, window, cx));
                }
            });
        }
    }

    let has_filter = has_active_filters(&state.criteria);
    let is_expanded = state.filter_bar_expanded;
    let active_count = active_filter_count(&state.criteria);
    let (review_photos, _) = review_queue_summary(
        &state.items,
        state.app_config.recognition_review_threshold,
        state.app_config.recognition_review_gap_threshold,
    );
    let on_removable = current_on_removable(state);

    v_flex()
        .w_full()
        .flex_shrink_0()
        // ── Row 1：筛选与排布栏（36px，底 0.5px 发丝线） ──
        .child(render_filter_row(
            state,
            has_filter,
            is_expanded,
            active_count,
            review_photos,
            cx,
        ))
        // ── 条件激活筛选摘要条（仅当存在筛选时渲染，零 `{:?}` 泄露） ──
        .when(has_filter, |this| {
            this.child(render_active_chips_row(state, cx))
        })
        // ── 可展开内联高级筛选面板（紧凑 2 行） ──
        .when(is_expanded, |this| {
            this.child(render_more_filters_panel(state, has_filter, cx))
        })
        // ── Row 2：独立左对齐动作栏（34px，底 0.5px 发丝线） ──
        .child(render_action_row(state, on_removable, cx))
}

/// Row 1：紧凑搜索框 + 高频观鸟快筛 + 更多筛选 | 排序 + 升降序 + 堆叠速切 + 列数。
fn render_filter_row(
    state: &AppState,
    has_filter: bool,
    is_expanded: bool,
    active_count: usize,
    review_photos: usize,
    cx: &mut Context<AppState>,
) -> impl IntoElement {
    let theme = cx.theme();
    let sem = semantic_colors(cx);
    let sidebar_bg = theme.sidebar;
    let border = theme.border;
    let tab_bar = theme.tab_bar;
    let popover = theme.popover;
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let primary = theme.primary;
    let selection = theme.selection;
    let hover_bg = theme.accent;
    let radius = theme.radius;

    let has_search = !state.criteria.search_query.trim().is_empty();
    let is_all_quick = state.criteria.flag_filter.is_none()
        && !state.criteria.unflagged_filter
        && state.criteria.recognition_filter == RecognitionFilter::All;
    let is_pick_quick = state.criteria.flag_filter == Some(Flag::Pick);
    let is_review_quick =
        state.criteria.recognition_filter == RecognitionFilter::NeedsReviewSubject;
    let is_unrecog_quick =
        state.criteria.recognition_filter == RecognitionFilter::NotRecognized;

    let review_label = if review_photos > 0 {
        format!("待复核 {review_photos}")
    } else {
        "待复核".to_string()
    };

    let more_label = if active_count > 0 {
        format!("更多筛选 {active_count}")
    } else {
        "更多筛选".to_string()
    };

    let stack_mode = state.app_config.stack_mode;
    let stack_label = stack_mode_short_label(stack_mode);
    let stack_active = stack_mode != StackMode::None;
    let stack_tip = match stack_mode {
        StackMode::None => "堆叠模式：全部展开（点击切换同名合并）",
        StackMode::ByFileName => "堆叠模式：同名 RAW+JPG 合并（点击切换连拍堆叠）",
        StackMode::ByTime => "堆叠模式：连拍时间堆叠（点击全部展开）",
    };

    let sort_asc = state.sort_direction == SortDirection::Ascending;

    h_flex()
        .w_full()
        .h(px(36.))
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .bg(sidebar_bg)
        .border_b(BORDER_WIDTH)
        .border_color(border)
        // ── 左区：搜索框 + 高频快筛 + 更多筛选 ──
        .child(
            h_flex()
                .flex_1()
                .min_w(px(0.))
                .items_center()
                .gap_1p5()
                .overflow_x_hidden()
                // 紧凑搜索框（绑定 Wave 1 预接线 `state.search_input`）
                .when_some(state.search_input.clone(), |this, input| {
                    this.child(
                        h_flex()
                            .id("filter-search-box")
                            .flex_shrink_0()
                            .w(px(148.))
                            .h(px(24.))
                            .items_center()
                            .gap_1()
                            .px_1p5()
                            .rounded(radius)
                            .bg(tab_bar)
                            .border(BORDER_WIDTH)
                            .border_color(if has_search {
                                primary.opacity(0.6)
                            } else {
                                border
                            })
                            .child(
                                Icon::new(IconName::Search)
                                    .size(px(12.))
                                    .text_color(if has_search { primary } else { muted }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .child(Input::new(&input).appearance(false).small().w_full()),
                            )
                            .when(has_search, |box_el| {
                                box_el.child(
                                    div()
                                        .id("btn-clear-search")
                                        .flex_shrink_0()
                                        .w(px(18.))
                                        .h(px(18.))
                                        .rounded(px(3.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .tooltip(|window, cx| {
                                            Tooltip::new("清空搜索").build(window, cx)
                                        })
                                        .child(Icon::new(IconName::X).size(px(12.)).text_color(muted))
                                        .on_click(cx.listener(|state, _, window, cx| {
                                            state.clear_search_query(window, cx);
                                        })),
                                )
                            }),
                    )
                })
                // 高频观鸟快捷筛选分段组：全部 / 入选 / 待复核 / 未识别
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .p(px(2.))
                        .gap(px(2.))
                        .rounded(radius)
                        .bg(tab_bar)
                        .border(BORDER_WIDTH)
                        .border_color(border)
                        .child(render_triage_pill(
                            "triage-all",
                            "全部".to_string(),
                            is_all_quick,
                            None,
                            cx,
                            cx.listener(|state, _, _, cx| {
                                state.criteria.flag_filter = None;
                                state.criteria.unflagged_filter = false;
                                state.criteria.recognition_filter = RecognitionFilter::All;
                                state.recompute_pipeline();
                                cx.notify();
                            }),
                        ))
                        .child(render_triage_pill(
                            "triage-pick",
                            "入选".to_string(),
                            is_pick_quick,
                            Some(sem.pick),
                            cx,
                            cx.listener(|state, _, _, cx| {
                                state.criteria.unflagged_filter = false;
                                state.criteria.flag_filter =
                                    if state.criteria.flag_filter == Some(Flag::Pick) {
                                        None
                                    } else {
                                        Some(Flag::Pick)
                                    };
                                state.recompute_pipeline();
                                cx.notify();
                            }),
                        ))
                        .child(render_triage_pill(
                            "triage-review",
                            review_label,
                            is_review_quick,
                            Some(sem.review),
                            cx,
                            cx.listener(|state, _, _, cx| {
                                if state.criteria.recognition_filter
                                    == RecognitionFilter::NeedsReviewSubject
                                {
                                    state.criteria.recognition_filter = RecognitionFilter::All;
                                } else {
                                    state.criteria.review_threshold =
                                        state.app_config.recognition_review_threshold;
                                    state.criteria.review_gap_threshold =
                                        state.app_config.recognition_review_gap_threshold;
                                    state.criteria.recognition_filter =
                                        RecognitionFilter::NeedsReviewSubject;
                                }
                                state.recompute_pipeline();
                                cx.notify();
                            }),
                        ))
                        .child(render_triage_pill(
                            "triage-unrecognized",
                            "未识别".to_string(),
                            is_unrecog_quick,
                            None,
                            cx,
                            cx.listener(|state, _, _, cx| {
                                state.criteria.recognition_filter =
                                    if state.criteria.recognition_filter
                                        == RecognitionFilter::NotRecognized
                                    {
                                        RecognitionFilter::All
                                    } else {
                                        RecognitionFilter::NotRecognized
                                    };
                                state.recompute_pipeline();
                                cx.notify();
                            }),
                        )),
                )
                // 更多筛选展开按钮
                .child(
                    h_flex()
                        .id("btn-filter-expand")
                        .flex_shrink_0()
                        .h(px(24.))
                        .items_center()
                        .gap_1()
                        .px_2()
                        .rounded(radius)
                        .cursor_pointer()
                        .text_xs()
                        .border(BORDER_WIDTH)
                        .when(is_expanded || has_filter, |d| {
                            d.bg(selection)
                                .border_color(primary.opacity(0.5))
                                .text_color(primary)
                                .font_medium()
                        })
                        .when(!is_expanded && !has_filter, |d| {
                            d.bg(popover)
                                .border_color(border)
                                .text_color(muted)
                                .hover(move |s| s.bg(hover_bg).text_color(fg))
                        })
                        .child(Icon::new(IconName::Funnel).size(px(12.)))
                        .child(more_label)
                        .child(
                            Icon::new(if is_expanded {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            })
                            .size(px(12.)),
                        )
                        .on_click(cx.listener(|state, _, _, cx| {
                            state.filter_bar_expanded = !state.filter_bar_expanded;
                            cx.notify();
                        })),
                ),
        )
        // ── 右区：排序 + 升降序 + 堆叠速切 + 列数 ──
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_1p5()
                .when_some(state.sort_select.clone(), |this, select| {
                    this.child(
                        Select::new(&select)
                            .small()
                            .w(px(108.))
                            .menu_width(px(148.)),
                    )
                })
                .child(
                    div()
                        .id("btn-sort-dir")
                        .flex_shrink_0()
                        .w(px(24.))
                        .h(px(24.))
                        .rounded(radius)
                        .border(BORDER_WIDTH)
                        .border_color(border)
                        .bg(popover)
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .tooltip(move |window, cx| {
                            Tooltip::new(if sort_asc {
                                "当前升序（点击切降序）"
                            } else {
                                "当前降序（点击切升序）"
                            })
                            .build(window, cx)
                        })
                        .child(
                            Icon::new(if sort_asc {
                                IconName::ArrowUp
                            } else {
                                IconName::ArrowDown
                            })
                            .size(px(12.))
                            .text_color(fg),
                        )
                        .on_click(cx.listener(|state, _, _, cx| {
                            state.sort_direction = match state.sort_direction {
                                SortDirection::Ascending => SortDirection::Descending,
                                SortDirection::Descending => SortDirection::Ascending,
                            };
                            state.recompute_pipeline();
                            cx.notify();
                        })),
                )
                .child(
                    h_flex()
                        .id("btn-stack-mode")
                        .flex_shrink_0()
                        .h(px(24.))
                        .items_center()
                        .gap_1()
                        .px_2()
                        .rounded(radius)
                        .cursor_pointer()
                        .text_xs()
                        .border(BORDER_WIDTH)
                        .when(stack_active, |d| {
                            d.bg(selection)
                                .border_color(primary.opacity(0.5))
                                .text_color(primary)
                                .font_medium()
                        })
                        .when(!stack_active, |d| {
                            d.bg(popover)
                                .border_color(border)
                                .text_color(muted)
                                .hover(move |s| s.bg(hover_bg).text_color(fg))
                        })
                        .tooltip(move |window, cx| Tooltip::new(stack_tip).build(window, cx))
                        .child(Icon::new(IconName::Layers).size(px(12.)))
                        .child(stack_label)
                        .on_click(cx.listener(|state, _, _, cx| {
                            let next = match state.app_config.stack_mode {
                                StackMode::None => StackMode::ByFileName,
                                StackMode::ByFileName => StackMode::ByTime,
                                StackMode::ByTime => StackMode::None,
                            };
                            state.set_stack_mode(next, cx);
                        })),
                )
                .when_some(state.grid_cols_select.clone(), |this, select| {
                    this.child(
                        Select::new(&select)
                            .small()
                            .w(px(74.))
                            .menu_width(px(96.)),
                    )
                }),
        )
}

/// 激活筛选条件摘要芯片条（仅当至少一个条件生效时显示，零 `{:?}` Debug 泄露，零 `·`）。
fn render_active_chips_row(state: &AppState, cx: &mut Context<AppState>) -> impl IntoElement {
    let theme = cx.theme();
    let sem = semantic_colors(cx);
    let border = theme.border;
    let sidebar_bg = theme.sidebar;
    let muted = theme.muted_foreground;
    let hover_bg = theme.accent;
    let fg = theme.foreground;
    let radius = theme.radius;

    let search_q = state.criteria.search_query.trim().to_string();

    h_flex()
        .w_full()
        .flex_wrap()
        .items_center()
        .gap_1p5()
        .px_3()
        .py_1()
        .bg(sidebar_bg)
        .border_b(BORDER_WIDTH)
        .border_color(border)
        .when(!search_q.is_empty(), |this| {
            this.child(active_chip(
                "clear-search-chip",
                format!("搜索: {search_q}"),
                None,
                None,
                "清除搜索词",
                cx,
                cx.listener(|state, _, window, cx| {
                    state.clear_search_query(window, cx);
                }),
            ))
        })
        .when_some(state.criteria.format_filter.clone(), |this, fmt| {
            this.child(active_chip(
                "clear-format",
                format_filter_label(&fmt),
                None,
                None,
                "清除格式筛选",
                cx,
                cx.listener(|state, _, _, cx| {
                    state.criteria.format_filter = None;
                    state.recompute_pipeline();
                    cx.notify();
                }),
            ))
        })
        .when_some(state.criteria.min_rating, |this, r| {
            this.child(active_chip(
                "clear-rating",
                rating_filter_label(r).to_string(),
                None,
                Some(sem.rating),
                "清除评分筛选",
                cx,
                cx.listener(|state, _, _, cx| {
                    state.criteria.min_rating = None;
                    state.recompute_pipeline();
                    cx.notify();
                }),
            ))
        })
        .when_some(state.criteria.flag_filter, |this, f| {
            let tint = match f {
                Flag::Pick => Some(sem.pick),
                Flag::Reject => Some(sem.reject),
            };
            this.child(active_chip(
                "clear-flag",
                flag_filter_label(f).to_string(),
                None,
                tint,
                "清除旗标筛选",
                cx,
                cx.listener(|state, _, _, cx| {
                    state.criteria.flag_filter = None;
                    state.recompute_pipeline();
                    cx.notify();
                }),
            ))
        })
        .when(state.criteria.unflagged_filter, |this| {
            this.child(active_chip(
                "clear-unflagged",
                "未标记".to_string(),
                None,
                None,
                "清除未标记筛选",
                cx,
                cx.listener(|state, _, _, cx| {
                    state.criteria.unflagged_filter = false;
                    state.recompute_pipeline();
                    cx.notify();
                }),
            ))
        })
        .when(
            state.criteria.recognition_filter != RecognitionFilter::All,
            |this| {
                let rf = state.criteria.recognition_filter;
                let tint = match rf {
                    RecognitionFilter::Confirmed => Some(sem.verified),
                    RecognitionFilter::NeedsReview | RecognitionFilter::NeedsReviewSubject => {
                        Some(sem.review)
                    }
                    _ => None,
                };
                this.child(active_chip(
                    "clear-recog",
                    recognition_filter_label(rf).to_string(),
                    None,
                    tint,
                    "清除识别状态筛选",
                    cx,
                    cx.listener(|state, _, _, cx| {
                        state.criteria.recognition_filter = RecognitionFilter::All;
                        state.recompute_pipeline();
                        cx.notify();
                    }),
                ))
            },
        )
        .when_some(state.criteria.color_label, |this, cl| {
            if cl == ColorLabel::None {
                this
            } else {
                this.child(active_chip(
                    "clear-color",
                    color_label_name(cl).to_string(),
                    color_label_swatch(cl),
                    None,
                    "清除色标筛选",
                    cx,
                    cx.listener(|state, _, _, cx| {
                        state.criteria.color_label = None;
                        state.recompute_pipeline();
                        cx.notify();
                    }),
                ))
            }
        })
        .when(state.criteria.empty_source_only, |this| {
            this.child(active_chip(
                "clear-empty-source",
                "空文件 (0B)".to_string(),
                None,
                Some(sem.reject),
                "清除空文件筛选",
                cx,
                cx.listener(|state, _, _, cx| {
                    state.criteria.empty_source_only = false;
                    state.recompute_pipeline();
                    cx.notify();
                }),
            ))
        })
        .when(!state.criteria.lens_filter.is_empty(), |this| {
            let text = multi_value_label("镜头", &state.criteria.lens_filter);
            this.child(active_chip(
                "clear-lens-filter",
                text,
                None,
                None,
                "清除镜头筛选",
                cx,
                cx.listener(|state, _, _, cx| {
                    state.criteria.lens_filter.clear();
                    if let Some(select) = state.lens_filter_select.clone() {
                        select.update(cx, |s, cx| s.clear_selection(cx));
                    }
                    state.recompute_pipeline();
                    cx.notify();
                }),
            ))
        })
        .when(!state.criteria.taxon_names.is_empty(), |this| {
            let text = multi_value_label("物种", &state.criteria.taxon_names);
            this.child(active_chip(
                "clear-taxon-filter",
                text,
                None,
                None,
                "清除物种筛选",
                cx,
                cx.listener(|state, _, _, cx| {
                    state.criteria.taxon_names.clear();
                    if let Some(select) = state.species_filter_select.clone() {
                        select.update(cx, |s, cx| s.clear_selection(cx));
                    }
                    state.recompute_pipeline();
                    cx.notify();
                }),
            ))
        })
        .when(!state.criteria.keyword_filter.is_empty(), |this| {
            let text = multi_value_label("关键词", &state.criteria.keyword_filter);
            this.child(active_chip(
                "clear-keyword-filter",
                text,
                None,
                None,
                "清除关键词筛选",
                cx,
                cx.listener(|state, _, _, cx| {
                    state.criteria.keyword_filter.clear();
                    state.recompute_pipeline();
                    cx.notify();
                }),
            ))
        })
        .child(
            div()
                .id("btn-clear-all-filters")
                .flex_shrink_0()
                .h(px(22.))
                .px_2()
                .rounded(radius)
                .flex()
                .items_center()
                .cursor_pointer()
                .text_xs()
                .text_color(muted)
                .hover(move |s| s.bg(hover_bg).text_color(fg))
                .child("清除全部")
                .on_click(cx.listener(|state, _, window, cx| {
                    clear_all_filters(state, window, cx);
                })),
        )
}

/// 可展开内联高级筛选面板（紧凑 2 行，0.5px 边框）。
fn render_more_filters_panel(
    state: &AppState,
    has_filter: bool,
    cx: &mut Context<AppState>,
) -> impl IntoElement {
    let theme = cx.theme();
    let border = theme.border;
    let sidebar_bg = theme.sidebar;
    let tab_bar = theme.tab_bar;
    let muted = theme.muted_foreground;
    let fg = theme.foreground;
    let hover_bg = theme.accent;
    let primary = theme.primary;
    let radius = theme.radius;

    v_flex()
        .w_full()
        .px_3()
        .py_2()
        .gap_2()
        .bg(sidebar_bg)
        .border_b(BORDER_WIDTH)
        .border_color(border)
        // ── 展开第 1 行：格式 | 星级 | 旗标 | 识别状态 ──
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .items_center()
                .gap_x_3()
                .gap_y_1p5()
                // 格式
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(filter_group_label("格式", muted))
                        .child(render_filter_chip(
                            "fmt-all",
                            "全部",
                            state.criteria.format_filter.is_none(),
                            cx,
                            cx.listener(|state, _, _, cx| {
                                state.criteria.format_filter = None;
                                state.recompute_pipeline();
                                cx.notify();
                            }),
                        ))
                        .child(render_filter_chip(
                            "fmt-jpeg",
                            "JPEG",
                            matches!(state.criteria.format_filter, Some(ImageFormat::Jpeg)),
                            cx,
                            cx.listener(|state, _, _, cx| {
                                state.criteria.format_filter = Some(ImageFormat::Jpeg);
                                state.recompute_pipeline();
                                cx.notify();
                            }),
                        ))
                        .child(render_filter_chip(
                            "fmt-raw",
                            "RAW",
                            matches!(state.criteria.format_filter, Some(ImageFormat::Raw(_))),
                            cx,
                            cx.listener(|state, _, _, cx| {
                                state.criteria.format_filter =
                                    Some(ImageFormat::Raw("RAW".to_string()));
                                state.recompute_pipeline();
                                cx.notify();
                            }),
                        ))
                        .child(render_filter_chip(
                            "fmt-video",
                            "视频",
                            matches!(state.criteria.format_filter, Some(ImageFormat::Other)),
                            cx,
                            cx.listener(|state, _, _, cx| {
                                state.criteria.format_filter = Some(ImageFormat::Other);
                                state.recompute_pipeline();
                                cx.notify();
                            }),
                        )),
                )
                .child(hairline_v(border))
                // 星级（1★–5★ >=N 语义）
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(filter_group_label("星级", muted))
                        .child(render_filter_chip(
                            "rate-all",
                            "全部",
                            state.criteria.min_rating.is_none(),
                            cx,
                            cx.listener(|state, _, _, cx| {
                                state.criteria.min_rating = None;
                                state.recompute_pipeline();
                                cx.notify();
                            }),
                        ))
                        .children(
                            [
                                ("rate-1", "1★", Rating::One),
                                ("rate-2", "2★", Rating::Two),
                                ("rate-3", "3★", Rating::Three),
                                ("rate-4", "4★", Rating::Four),
                                ("rate-5", "5★", Rating::Five),
                            ]
                            .into_iter()
                            .map(|(id, label, r)| {
                                render_filter_chip(
                                    id,
                                    label,
                                    state.criteria.min_rating == Some(r),
                                    cx,
                                    cx.listener(move |state, _, _, cx| {
                                        state.criteria.min_rating =
                                            if state.criteria.min_rating == Some(r) {
                                                None
                                            } else {
                                                Some(r)
                                            };
                                        state.recompute_pipeline();
                                        cx.notify();
                                    }),
                                )
                            }),
                        ),
                )
                .child(hairline_v(border))
                // 旗标
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(filter_group_label("旗标", muted))
                        .child(render_filter_chip(
                            "flag-all",
                            "全部",
                            state.criteria.flag_filter.is_none()
                                && !state.criteria.unflagged_filter,
                            cx,
                            cx.listener(|state, _, _, cx| {
                                state.criteria.flag_filter = None;
                                state.criteria.unflagged_filter = false;
                                state.recompute_pipeline();
                                cx.notify();
                            }),
                        ))
                        .child(render_filter_chip(
                            "flag-f-pick",
                            "入选",
                            state.criteria.flag_filter == Some(Flag::Pick),
                            cx,
                            cx.listener(|state, _, _, cx| {
                                state.criteria.flag_filter = Some(Flag::Pick);
                                state.criteria.unflagged_filter = false;
                                state.recompute_pipeline();
                                cx.notify();
                            }),
                        ))
                        .child(render_filter_chip(
                            "flag-f-reject",
                            "淘汰",
                            state.criteria.flag_filter == Some(Flag::Reject),
                            cx,
                            cx.listener(|state, _, _, cx| {
                                state.criteria.flag_filter = Some(Flag::Reject);
                                state.criteria.unflagged_filter = false;
                                state.recompute_pipeline();
                                cx.notify();
                            }),
                        ))
                        .child(render_filter_chip(
                            "flag-f-unflagged",
                            "未标记",
                            state.criteria.unflagged_filter,
                            cx,
                            cx.listener(|state, _, _, cx| {
                                state.criteria.flag_filter = None;
                                state.criteria.unflagged_filter = true;
                                state.recompute_pipeline();
                                cx.notify();
                            }),
                        )),
                )
                .child(hairline_v(border))
                // 识别状态
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .child(filter_group_label("识别", muted))
                        .children(
                            [
                                ("rec-all", "全部", RecognitionFilter::All),
                                ("rec-confirmed", "已识别", RecognitionFilter::Confirmed),
                                ("rec-needs-review", "待确认", RecognitionFilter::NeedsReview),
                                (
                                    "rec-review-subj",
                                    "待复核",
                                    RecognitionFilter::NeedsReviewSubject,
                                ),
                                ("rec-unrec", "未检出", RecognitionFilter::Unrecognized),
                                ("rec-notrec", "未识别", RecognitionFilter::NotRecognized),
                            ]
                            .into_iter()
                            .map(|(id, label, rf)| {
                                render_filter_chip(
                                    id,
                                    label,
                                    state.criteria.recognition_filter == rf,
                                    cx,
                                    cx.listener(move |state, _, _, cx| {
                                        if rf == RecognitionFilter::NeedsReviewSubject {
                                            state.criteria.review_threshold =
                                                state.app_config.recognition_review_threshold;
                                            state.criteria.review_gap_threshold =
                                                state.app_config.recognition_review_gap_threshold;
                                        }
                                        state.criteria.recognition_filter = rf;
                                        state.recompute_pipeline();
                                        cx.notify();
                                    }),
                                )
                            }),
                        ),
                ),
        )
        // ── 展开第 2 行：色标 | 物种多选 | 镜头多选 | 0B 空文件 | 重置 ──
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .items_center()
                .gap_x_3()
                .gap_y_1p5()
                // 摄影五色标方片
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(filter_group_label("色标", muted))
                        .child(render_filter_chip(
                            "color-all",
                            "全部",
                            state.criteria.color_label.is_none(),
                            cx,
                            cx.listener(|state, _, _, cx| {
                                state.criteria.color_label = None;
                                state.recompute_pipeline();
                                cx.notify();
                            }),
                        ))
                        .children(
                            [
                                ("color-red", ColorLabel::Red, COLOR_LABEL_RED, "红色"),
                                ("color-yellow", ColorLabel::Yellow, COLOR_LABEL_YELLOW, "黄色"),
                                ("color-green", ColorLabel::Green, COLOR_LABEL_GREEN, "绿色"),
                                ("color-blue", ColorLabel::Blue, COLOR_LABEL_BLUE, "蓝色"),
                                ("color-purple", ColorLabel::Purple, COLOR_LABEL_PURPLE, "紫色"),
                            ]
                            .into_iter()
                            .map(|(id, cl, rgba, tip)| {
                                let active = state.criteria.color_label == Some(cl);
                                div()
                                    .id(id)
                                    .w(px(20.))
                                    .h(px(20.))
                                    .rounded(radius)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .border(if active { px(1.5) } else { BORDER_WIDTH })
                                    .border_color(if active { primary } else { border })
                                    .bg(if active {
                                        hex_to_hsla(rgba).opacity(0.18)
                                    } else {
                                        tab_bar
                                    })
                                    .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                                    .child(
                                        div()
                                            .w(px(12.))
                                            .h(px(12.))
                                            .rounded(px(2.))
                                            .bg(hex_to_hsla(rgba)),
                                    )
                                    .on_click(cx.listener(move |state, _, _, cx| {
                                        state.criteria.color_label =
                                            if state.criteria.color_label == Some(cl) {
                                                None
                                            } else {
                                                Some(cl)
                                            };
                                        state.recompute_pipeline();
                                        cx.notify();
                                    }))
                            }),
                        ),
                )
                .child(hairline_v(border))
                // 物种可搜索多选下拉
                .when_some(state.species_filter_select.clone(), |this, select| {
                    this.child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(filter_group_label("物种", muted))
                            .child(
                                h_flex()
                                    .w(px(176.))
                                    .h(px(24.))
                                    .items_center()
                                    .px_1()
                                    .rounded(radius)
                                    .bg(tab_bar)
                                    .border(BORDER_WIDTH)
                                    .border_color(border)
                                    .child(
                                        Combobox::new(&select)
                                            .appearance(false)
                                            .placeholder("全部物种")
                                            .menu_width(px(280.))
                                            .menu_max_h(px(300.))
                                            .search_placeholder("搜索物种…")
                                            .cleanable(true),
                                    ),
                            ),
                    )
                })
                // 镜头可搜索多选下拉
                .when_some(state.lens_filter_select.clone(), |this, select| {
                    this.child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(filter_group_label("镜头", muted))
                            .child(
                                h_flex()
                                    .w(px(176.))
                                    .h(px(24.))
                                    .items_center()
                                    .px_1()
                                    .rounded(radius)
                                    .bg(tab_bar)
                                    .border(BORDER_WIDTH)
                                    .border_color(border)
                                    .child(
                                        Combobox::new(&select)
                                            .appearance(false)
                                            .placeholder("全部镜头")
                                            .menu_width(px(280.))
                                            .menu_max_h(px(300.))
                                            .search_placeholder("搜索镜头…")
                                            .cleanable(true),
                                    ),
                            ),
                    )
                })
                .child(hairline_v(border))
                // 0B 空文件开关
                .child(render_filter_chip(
                    "empty-source-only",
                    "仅 0B 空文件",
                    state.criteria.empty_source_only,
                    cx,
                    cx.listener(|state, _, _, cx| {
                        state.criteria.empty_source_only = !state.criteria.empty_source_only;
                        state.recompute_pipeline();
                        cx.notify();
                    }),
                ))
                // 重置全部按钮
                .when(has_filter, |this| {
                    this.child(
                        div()
                            .id("btn-reset-filters")
                            .h(px(22.))
                            .px_2()
                            .rounded(radius)
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .text_xs()
                            .text_color(muted)
                            .hover(move |s| s.bg(hover_bg).text_color(fg))
                            .child("重置全部筛选")
                            .on_click(cx.listener(|state, _, window, cx| {
                                clear_all_filters(state, window, cx);
                            })),
                    )
                }),
        )
}

/// Row 2：独立左对齐动作栏（34px，紧贴筛选栏下方，底 0.5px 发丝线）。
///
/// 在 `1366×768`（中央 898px）下所有常用动作紧凑排布、零横向裁切；
/// 可移动存储卡（SD/CF）模式下隐藏删除/近重复/重命名等本地破坏性或非适用动作，
/// 改为显示 `仅 JPEG / 含 RAW` + `仅本层 / 含子目录` + `导入…`。
fn render_action_row(
    state: &AppState,
    on_removable: bool,
    cx: &mut Context<AppState>,
) -> impl IntoElement {
    let theme = cx.theme();
    let sem = semantic_colors(cx);
    let bg = theme.background;
    let border = theme.border;
    let tab_bar = theme.tab_bar;
    let primary = theme.primary;
    let selection = theme.selection;
    let radius = theme.radius;
    let mono = theme.mono_font_family.clone();

    let selected_count = state.selected_indices.len();
    let has_items = !state.items.is_empty();
    let has_dir = state.current_dir.is_some();
    let has_bursts = !state.burst_groups.is_empty();
    let is_recognizing = state.is_recognizing;
    let is_scanning = state.is_scanning;
    let is_exporting = state.is_exporting;

    let (rec_label, rec_disabled, rec_tip) = if is_recognizing {
        ("识别中…".to_string(), true, "物种识别进行中")
    } else if selected_count > 0 {
        (
            format!("识别选中 {selected_count}"),
            false,
            "识别当前选中的照片 (B)",
        )
    } else {
        (
            "AI 识别".to_string(),
            !has_items,
            "识别当前目录未识别的照片 (Ctrl+B)",
        )
    };

    let skip_raw = state.scan_skip_raw || state.app_config.skip_raw_on_removable;
    let recursive = state.scan_recursive;
    let current_dir = state.current_dir.clone();
    let import_src = current_removable_import_source(state);

    h_flex()
        .id("grid-action-bar")
        .w_full()
        .h(px(34.))
        .flex_shrink_0()
        .items_center()
        .justify_start()
        .gap_1p5()
        .px_3()
        .bg(bg)
        .border_b(BORDER_WIDTH)
        .border_color(border)
        .overflow_x_hidden()
        // 1. AI 识别 / 识别选中
        .child(action_button(
            "act-recognize",
            IconName::Sparkles,
            rec_label,
            rec_disabled,
            true,
            None,
            rec_tip,
            cx,
            move |_, window, cx| {
                if selected_count > 0 {
                    window.dispatch_action(Box::new(RecognizeSelected), cx);
                } else {
                    window.dispatch_action(Box::new(RecognizeAllUnrecognized), cx);
                }
            },
        ))
        // 2. 本地目录：连拍选优 (K)
        .when(!on_removable, |this| {
            this.child(action_button(
                "act-burst-cull",
                IconName::Layers,
                "连拍选优".to_string(),
                !has_bursts,
                false,
                None,
                "连拍组自动保留最优帧并标记其余淘汰 (K)",
                cx,
                |_, window, cx| {
                    window.dispatch_action(Box::new(BurstCull), cx);
                },
            ))
        })
        .child(hairline_v(border))
        // 3. 入选 (P) / 淘汰 (X)
        .child(action_button(
            "act-flag-pick",
            IconName::Check,
            "入选".to_string(),
            selected_count == 0,
            false,
            Some(sem.pick),
            "标记选中照片为入选 (P)",
            cx,
            |_, window, cx| {
                window.dispatch_action(Box::new(SetFlagPick), cx);
            },
        ))
        .child(action_button(
            "act-flag-reject",
            IconName::X,
            "淘汰".to_string(),
            selected_count == 0,
            false,
            Some(sem.reject),
            "标记选中照片为淘汰 (X)",
            cx,
            |_, window, cx| {
                window.dispatch_action(Box::new(SetFlagReject), cx);
            },
        ))
        .child(hairline_v(border))
        // 4. 导出 / 保存
        .child(action_button(
            "act-export",
            IconName::ExternalLink,
            "导出".to_string(),
            !has_items || is_exporting,
            false,
            None,
            "导出照片到目标目录 (Ctrl+E)",
            cx,
            |_, window, cx| {
                window.dispatch_action(Box::new(Export), cx);
            },
        ))
        .child(action_button(
            "act-save-copy",
            IconName::Copy,
            "保存".to_string(),
            !has_items,
            false,
            None,
            "打开右侧「保存到电脑」面板",
            cx,
            cx.listener(|state, _, window, cx| {
                if let Some(area) = state.dock_area.clone() {
                    if !area.read(cx).is_dock_open(DockPlacement::Right) {
                        area.update(cx, |a, cx| {
                            a.toggle_dock(DockPlacement::Right, window, cx);
                        });
                    }
                    activate_panel(&area, DockPanelKind::Copy, window, cx);
                }
            }),
        ))
        // 5. 本地目录专属：近重复 / 重命名（可移动卡隐藏）
        .when(!on_removable, |this| {
            this.child(action_button(
                "act-duplicates",
                IconName::Scan,
                "近重复".to_string(),
                !has_items,
                false,
                None,
                "检测当前目录中的近重复/相似照片",
                cx,
                cx.listener(|state, _, _, cx| {
                    state.open_duplicates_dialog(cx);
                }),
            ))
            .child(action_button(
                "act-rename",
                IconName::FileText,
                "重命名".to_string(),
                !has_items,
                false,
                None,
                "按命名模板批量重命名当前照片",
                cx,
                cx.listener(|state, _, window, cx| {
                    state.open_rename_dialog(window, cx);
                }),
            ))
        })
        // 6. 重扫 (F5)
        .child(action_button(
            "act-rescan",
            IconName::RefreshCw,
            "重扫".to_string(),
            !has_dir || is_scanning,
            false,
            None,
            "重新扫描当前目录 (F5)",
            cx,
            |_, window, cx| {
                window.dispatch_action(Box::new(Rescan), cx);
            },
        ))
        // 7. 可移动存储卡专属控件：仅 JPEG / 含 RAW + 仅本层 / 含子目录 + 导入…
        .when(on_removable, |this| {
            let dir_jpeg = current_dir.clone();
            let dir_raw = current_dir.clone();
            let dir_flat = current_dir.clone();
            let dir_rec = current_dir.clone();
            this.child(hairline_v(border))
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .p(px(2.))
                        .gap(px(2.))
                        .rounded(radius)
                        .bg(tab_bar)
                        .border(BORDER_WIDTH)
                        .border_color(border)
                        .child(sd_seg_item(
                            "act-sd-jpeg-only",
                            "仅 JPEG",
                            skip_raw,
                            cx,
                            cx.listener(move |state, _, _, cx| {
                                if state.app_config.skip_raw_on_removable && state.scan_skip_raw {
                                    return;
                                }
                                state.app_config.skip_raw_on_removable = true;
                                state.save_config();
                                let rec = state.scan_recursive;
                                if let Some(dir) = dir_jpeg.clone() {
                                    let entity = cx.entity().clone();
                                    defer_entity_action(cx, entity, move |entity, cx| {
                                        start_scan(entity, dir, rec, cx);
                                    });
                                }
                            }),
                        ))
                        .child(sd_seg_item(
                            "act-sd-with-raw",
                            "含 RAW",
                            !skip_raw,
                            cx,
                            cx.listener(move |state, _, _, cx| {
                                if !state.app_config.skip_raw_on_removable && !state.scan_skip_raw {
                                    return;
                                }
                                state.app_config.skip_raw_on_removable = false;
                                state.save_config();
                                let rec = state.scan_recursive;
                                if let Some(dir) = dir_raw.clone() {
                                    let entity = cx.entity().clone();
                                    defer_entity_action(cx, entity, move |entity, cx| {
                                        start_scan(entity, dir, rec, cx);
                                    });
                                }
                            }),
                        )),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .p(px(2.))
                        .gap(px(2.))
                        .rounded(radius)
                        .bg(tab_bar)
                        .border(BORDER_WIDTH)
                        .border_color(border)
                        .child(sd_seg_item(
                            "act-sd-flat",
                            "仅本层",
                            !recursive,
                            cx,
                            cx.listener(move |state, _, _, cx| {
                                if !state.scan_recursive {
                                    return;
                                }
                                state.app_config.include_subdirectories = false;
                                state.scan_recursive = false;
                                state.save_config();
                                if let Some(dir) = dir_flat.clone() {
                                    let entity = cx.entity().clone();
                                    defer_entity_action(cx, entity, move |entity, cx| {
                                        start_scan(entity, dir, false, cx);
                                    });
                                }
                            }),
                        ))
                        .child(sd_seg_item(
                            "act-sd-recursive",
                            "含子目录",
                            recursive,
                            cx,
                            cx.listener(move |state, _, _, cx| {
                                if state.scan_recursive {
                                    return;
                                }
                                state.app_config.include_subdirectories = true;
                                state.scan_recursive = true;
                                state.save_config();
                                if let Some(dir) = dir_rec.clone() {
                                    let entity = cx.entity().clone();
                                    defer_entity_action(cx, entity, move |entity, cx| {
                                        start_scan(entity, dir, true, cx);
                                    });
                                }
                            }),
                        )),
                )
                .child(action_button(
                    "act-sd-import",
                    IconName::Download,
                    "导入…".to_string(),
                    false,
                    true,
                    None,
                    "从当前存储卡打开导入工作区 (Ctrl+Shift+I)",
                    cx,
                    cx.listener(move |_state, _, window, cx| {
                        let entity = cx.entity().clone();
                        let src = import_src.clone();
                        window.defer(cx, move |window, cx| {
                            open_import_from(entity, src, None, window, cx);
                        });
                    }),
                ))
        })
        // 8. 紧凑选中计数（非零时显现）
        .when(selected_count > 0, |this| {
            this.child(
                div()
                    .flex_shrink_0()
                    .h(px(22.))
                    .px_1p5()
                    .rounded(radius)
                    .bg(selection)
                    .border(BORDER_WIDTH)
                    .border_color(primary.opacity(0.35))
                    .flex()
                    .items_center()
                    .font_family(mono)
                    .text_xs()
                    .font_medium()
                    .text_color(primary)
                    .child(format!("已选 {selected_count}")),
            )
        })
}

// ── 基础原语 ──

fn hairline_v(border: Hsla) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .w(BORDER_WIDTH)
        .h(px(14.))
        .mx_0p5()
        .bg(border)
}

fn filter_group_label(text: &'static str, muted: Hsla) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .text_xs()
        .font_medium()
        .text_color(muted)
        .child(text)
}

fn render_triage_pill(
    id: &'static str,
    label: String,
    active: bool,
    semantic_tint: Option<Hsla>,
    cx: &Context<AppState>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let popover = theme.popover;
    let border = theme.border;
    let transparent = gpui_kit::rgba(0x0000_0000);

    h_flex()
        .id(id)
        .flex_shrink_0()
        .h(px(20.))
        .items_center()
        .px_2()
        .rounded(px(3.))
        .cursor_pointer()
        .text_xs()
        .border(BORDER_WIDTH)
        .when(active, |d| {
            if let Some(tint) = semantic_tint {
                d.bg(tint.opacity(0.16))
                    .border_color(tint.opacity(0.45))
                    .text_color(tint)
                    .font_medium()
            } else {
                d.bg(popover)
                    .border_color(border)
                    .text_color(fg)
                    .font_medium()
            }
        })
        .when(!active, |d| {
            d.border_color(transparent)
                .text_color(muted)
                .hover(move |s| s.text_color(fg))
        })
        .child(label)
        .on_click(on_click)
}

fn sd_seg_item(
    id: &'static str,
    label: &'static str,
    active: bool,
    cx: &Context<AppState>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let popover = theme.popover;
    let border = theme.border;
    let transparent = gpui_kit::rgba(0x0000_0000);

    h_flex()
        .id(id)
        .flex_shrink_0()
        .h(px(20.))
        .items_center()
        .px_1p5()
        .rounded(px(3.))
        .cursor_pointer()
        .text_xs()
        .border(BORDER_WIDTH)
        .when(active, |d| {
            d.bg(popover)
                .border_color(border)
                .text_color(fg)
                .font_medium()
        })
        .when(!active, |d| {
            d.border_color(transparent)
                .text_color(muted)
                .hover(move |s| s.text_color(fg))
        })
        .child(label)
        .on_click(on_click)
}

#[allow(clippy::too_many_arguments)]
fn action_button(
    id: &'static str,
    icon: IconName,
    label: String,
    disabled: bool,
    accent: bool,
    icon_tint: Option<Hsla>,
    tooltip: &'static str,
    cx: &Context<AppState>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let popover = theme.popover;
    let border = theme.border;
    let hover_bg = theme.accent;
    let primary = theme.primary;
    let selection = theme.selection;
    let radius = theme.radius;

    let (bg_color, border_color, text_color) = if disabled {
        (popover.opacity(0.45), border.opacity(0.6), muted.opacity(0.55))
    } else if accent {
        (selection, primary.opacity(0.45), primary)
    } else {
        (popover, border, fg)
    };
    let icon_color = if disabled {
        muted.opacity(0.5)
    } else {
        icon_tint.unwrap_or(text_color)
    };

    h_flex()
        .id(id)
        .flex_shrink_0()
        .h(px(24.))
        .items_center()
        .gap_1()
        .px_2()
        .rounded(radius)
        .bg(bg_color)
        .border(BORDER_WIDTH)
        .border_color(border_color)
        .text_xs()
        .text_color(text_color)
        .when(accent && !disabled, |d| d.font_medium())
        .when(!disabled, |d| {
            d.cursor_pointer()
                .hover(move |s| {
                    if accent {
                        s.bg(primary.opacity(0.22)).border_color(primary.opacity(0.65))
                    } else {
                        s.bg(hover_bg)
                    }
                })
                .on_click(on_click)
        })
        .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx))
        .child(Icon::new(icon).size(px(12.)).text_color(icon_color))
        .child(label)
}

#[allow(clippy::too_many_arguments)]
fn active_chip(
    clear_id: &'static str,
    label: String,
    swatch: Option<Hsla>,
    semantic_tint: Option<Hsla>,
    clear_tip: &'static str,
    cx: &Context<AppState>,
    on_clear: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let popover = theme.popover;
    let border = theme.border;
    let hover_bg = theme.accent;
    let radius = theme.radius;

    let (bg_c, border_c, text_c) = if let Some(tint) = semantic_tint {
        (tint.opacity(0.12), tint.opacity(0.38), tint)
    } else {
        (popover, border, fg)
    };

    h_flex()
        .flex_shrink_0()
        .h(px(22.))
        .items_center()
        .gap_1()
        .pl_2()
        .pr_1()
        .rounded(radius)
        .bg(bg_c)
        .border(BORDER_WIDTH)
        .border_color(border_c)
        .text_xs()
        .text_color(text_c)
        .when_some(swatch, |d, color| {
            d.child(div().w(px(8.)).h(px(8.)).rounded(px(2.)).bg(color))
        })
        .child(label)
        .child(
            div()
                .id(clear_id)
                .w(px(16.))
                .h(px(16.))
                .rounded(px(3.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .tooltip(move |window, cx| Tooltip::new(clear_tip).build(window, cx))
                .child(Icon::new(IconName::X).size(px(12.)).text_color(muted))
                .on_click(on_clear),
        )
}

fn render_filter_chip(
    id: &'static str,
    label: &'static str,
    active: bool,
    cx: &Context<AppState>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let popover = theme.popover;
    let border = theme.border;
    let hover_bg = theme.accent;
    let selection = theme.selection;
    let primary = theme.primary;
    let radius = theme.radius;

    h_flex()
        .id(id)
        .flex_shrink_0()
        .h(px(22.))
        .items_center()
        .gap_1()
        .px_2()
        .rounded(radius)
        .cursor_pointer()
        .text_xs()
        .border(BORDER_WIDTH)
        .when(active, |this| {
            this.bg(selection)
                .text_color(primary)
                .font_medium()
                .border_color(primary.opacity(0.55))
        })
        .when(!active, |this| {
            this.bg(popover)
                .text_color(muted)
                .border_color(border)
                .hover(move |s| s.bg(hover_bg).text_color(fg))
        })
        .child(label)
        .on_click(on_click)
}

// ── 状态与中文格式化纯函数 ──

fn clear_all_filters(state: &mut AppState, window: &mut Window, cx: &mut Context<AppState>) {
    state.criteria = default_filter_criteria();
    state.criteria.review_threshold = state.app_config.recognition_review_threshold;
    state.criteria.review_gap_threshold = state.app_config.recognition_review_gap_threshold;
    if let Some(select) = state.lens_filter_select.clone() {
        select.update(cx, |s, cx| s.clear_selection(cx));
    }
    if let Some(select) = state.species_filter_select.clone() {
        select.update(cx, |s, cx| s.clear_selection(cx));
    }
    if let Some(input) = state.search_input.clone() {
        input.update(cx, |s, cx| {
            if !s.value().is_empty() {
                s.set_value("", window, cx);
            }
        });
    }
    state.recompute_pipeline();
    cx.notify();
}

fn current_on_removable(state: &AppState) -> bool {
    if state.scan_skip_raw || state.scan_removable_device.is_some() {
        return true;
    }
    let Some(dir) = state.current_dir.as_deref() else {
        return false;
    };
    state
        .removable_drives
        .iter()
        .any(|d| dir.starts_with(&d.path))
}

fn current_removable_import_source(state: &AppState) -> Option<PathBuf> {
    let dir = state.current_dir.as_deref()?;
    if let Some(drive) = state
        .removable_drives
        .iter()
        .find(|d| dir.starts_with(&d.path))
    {
        return Some(
            drive
                .dcim_path
                .clone()
                .unwrap_or_else(|| PathBuf::from(&drive.path)),
        );
    }
    Some(dir.to_path_buf())
}

fn stack_mode_short_label(mode: StackMode) -> &'static str {
    match mode {
        StackMode::None => "展开",
        StackMode::ByFileName => "同名",
        StackMode::ByTime => "连拍",
    }
}

fn active_filter_count(criteria: &crate::model::filter::FilterCriteria) -> usize {
    let mut n = 0;
    if !criteria.search_query.trim().is_empty() {
        n += 1;
    }
    if criteria.format_filter.is_some() {
        n += 1;
    }
    if criteria.min_rating.is_some() {
        n += 1;
    }
    if criteria.flag_filter.is_some() || criteria.unflagged_filter {
        n += 1;
    }
    if criteria.recognition_filter != RecognitionFilter::All {
        n += 1;
    }
    if criteria.color_label.is_some_and(|c| c != ColorLabel::None) {
        n += 1;
    }
    if criteria.empty_source_only {
        n += 1;
    }
    if !criteria.lens_filter.is_empty() {
        n += 1;
    }
    if !criteria.taxon_names.is_empty() {
        n += 1;
    }
    if !criteria.keyword_filter.is_empty() {
        n += 1;
    }
    if criteria.date_from.is_some() || criteria.date_to.is_some() {
        n += 1;
    }
    if criteria.iso_min.is_some() || criteria.iso_max.is_some() {
        n += 1;
    }
    if criteria.focal_min.is_some() || criteria.focal_max.is_some() {
        n += 1;
    }
    n
}

fn format_filter_label(fmt: &ImageFormat) -> String {
    match fmt {
        ImageFormat::Jpeg => "JPEG".to_string(),
        ImageFormat::Png => "PNG".to_string(),
        ImageFormat::Tiff => "TIFF".to_string(),
        ImageFormat::Heif => "HEIF".to_string(),
        ImageFormat::WebP => "WebP".to_string(),
        ImageFormat::Bmp => "BMP".to_string(),
        ImageFormat::Gif => "GIF".to_string(),
        ImageFormat::Raw(ext) => {
            if ext.trim().is_empty() || ext.eq_ignore_ascii_case("RAW") {
                "RAW".to_string()
            } else {
                ext.to_ascii_uppercase()
            }
        }
        ImageFormat::Other => "视频".to_string(),
    }
}

fn rating_filter_label(rating: Rating) -> &'static str {
    match rating {
        Rating::None => "无星",
        Rating::One => "≥ 1星",
        Rating::Two => "≥ 2星",
        Rating::Three => "≥ 3星",
        Rating::Four => "≥ 4星",
        Rating::Five => "≥ 5星",
    }
}

fn flag_filter_label(flag: Flag) -> &'static str {
    match flag {
        Flag::Pick => "入选",
        Flag::Reject => "淘汰",
    }
}

fn color_label_name(label: ColorLabel) -> &'static str {
    match label {
        ColorLabel::None => "无色标",
        ColorLabel::Red => "红色",
        ColorLabel::Yellow => "黄色",
        ColorLabel::Green => "绿色",
        ColorLabel::Blue => "蓝色",
        ColorLabel::Purple => "紫色",
    }
}

fn color_label_swatch(label: ColorLabel) -> Option<Hsla> {
    match label {
        ColorLabel::None => None,
        ColorLabel::Red => Some(hex_to_hsla(COLOR_LABEL_RED)),
        ColorLabel::Yellow => Some(hex_to_hsla(COLOR_LABEL_YELLOW)),
        ColorLabel::Green => Some(hex_to_hsla(COLOR_LABEL_GREEN)),
        ColorLabel::Blue => Some(hex_to_hsla(COLOR_LABEL_BLUE)),
        ColorLabel::Purple => Some(hex_to_hsla(COLOR_LABEL_PURPLE)),
    }
}

fn recognition_filter_label(rf: RecognitionFilter) -> &'static str {
    match rf {
        RecognitionFilter::All => "全部",
        RecognitionFilter::Confirmed => "已识别",
        RecognitionFilter::NeedsReview => "待人工确认",
        RecognitionFilter::NeedsReviewSubject => "待复核",
        RecognitionFilter::Unrecognized => "未检出",
        RecognitionFilter::NotRecognized => "未识别",
    }
}

fn multi_value_label(prefix: &'static str, values: &[String]) -> String {
    let shown = values
        .iter()
        .take(2)
        .cloned()
        .collect::<Vec<_>>()
        .join(" / ");
    if values.len() > 2 {
        format!("{prefix}: {shown} 等 {} 项", values.len())
    } else {
        format!("{prefix}: {shown}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_filter_chip_labels_are_localized_chinese_without_debug_leaks() {
        assert_eq!(format_filter_label(&ImageFormat::Jpeg), "JPEG");
        assert_eq!(format_filter_label(&ImageFormat::Raw("RAW".into())), "RAW");
        assert_eq!(format_filter_label(&ImageFormat::Raw("arw".into())), "ARW");
        assert_eq!(format_filter_label(&ImageFormat::Other), "视频");

        assert_eq!(rating_filter_label(Rating::One), "≥ 1星");
        assert_eq!(rating_filter_label(Rating::Four), "≥ 4星");
        assert_eq!(rating_filter_label(Rating::Five), "≥ 5星");

        assert_eq!(flag_filter_label(Flag::Pick), "入选");
        assert_eq!(flag_filter_label(Flag::Reject), "淘汰");

        assert_eq!(color_label_name(ColorLabel::Red), "红色");
        assert_eq!(color_label_name(ColorLabel::Yellow), "黄色");
        assert_eq!(color_label_name(ColorLabel::Green), "绿色");
        assert_eq!(color_label_name(ColorLabel::Blue), "蓝色");
        assert_eq!(color_label_name(ColorLabel::Purple), "紫色");

        assert_eq!(recognition_filter_label(RecognitionFilter::Confirmed), "已识别");
        assert_eq!(
            recognition_filter_label(RecognitionFilter::NeedsReviewSubject),
            "待复核"
        );
        assert_eq!(
            recognition_filter_label(RecognitionFilter::NotRecognized),
            "未识别"
        );
        assert_eq!(
            recognition_filter_label(RecognitionFilter::Unrecognized),
            "未检出"
        );

        let multi = multi_value_label("物种", &["普通翠鸟".into(), "黑脸琵鹭".into(), "白鹭".into()]);
        assert_eq!(multi, "物种: 普通翠鸟 / 黑脸琵鹭 等 3 项");
        assert!(!multi.contains('·'));
    }
}
