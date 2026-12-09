//! 鸟种名录与标本档案视图（Species Atlas / Life List，对应 `DESIGN_SYSTEM.md` §4.3 与 §7.5D）。
//!
//! 布局架构：
//! - 顶部紧凑内联 KPI 与检索栏（`0.5px` 底发丝线，零中点 `·`）：
//!   `记录鸟种` / `识别个体` / `覆盖目录` + 实时检索框 + 科属筛选芯片 + `导出 eBird CSV` / `返回图库`；
//! - 左栏索引（`320px` @ 1920，响应式 `260px` @ 1366）：
//!   排序分段控制（`照片数 / 最近目击 / 按科分组`）+ 可折叠按科分组头 + 物种行（中文名、斜体拉丁学名、
//!   占比条与计数、首末目击日期跨度）；
//! - 右栏标本档案区：
//!   物种主标头（`20px` 中文名 + 斜体拉丁双名法 + 中性目/科/属标签 + 首末见日期与张数）+
//!   真实 12 个月观测节律柱阵（`全年观测节律 1月–12月`）+ 校准中性画布跨目录标本照片墙（点击直达）。

use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::{
    AnyElement, Context, IntoElement, ScrollHandle, SharedString, Window, div, img, prelude::*, px,
};

use crate::actions::Escape;
use crate::model::atlas::{
    AtlasEntry, AtlasSortMode, MONTH_LABELS, SpeciesTaxonInfo, distinct_families, filter_entries,
    format_date_span, format_ymd, group_by_family, normalize_monthly_cadence, peak_month,
    resolve_species_taxon, sort_entries,
};
use crate::state::AppState;
use crate::state::app_state::StatsPhoto;
use crate::state::engine_ops::{
    defer_entity_action, open_stats_photo, select_stats_species, start_ebird_export,
};
use crate::theme::{BORDER_WIDTH, viewing_canvas_style};

pub fn render_stats_view(
    state: &AppState,
    window: &mut Window,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    // 离开图库/预览进入名录后，切回图库或预览时强制重新定位到当前主选中照片
    state.grid_synced.set(None);
    state.filmstrip_synced.set(None);
    let viewport_w = f32::from(window.viewport_size().width);
    let compact = viewport_w < 1480.0;
    let left_w = if compact { px(260.) } else { px(320.) };

    let global_db = state.global_db.as_ref();
    let stats = global_db
        .and_then(|db| db.species_stats().ok())
        .unwrap_or_default();
    let folder_count = global_db
        .and_then(|db| db.distinct_folder_count().ok())
        .unwrap_or(0);

    let total_species = stats.len();
    let total_photos: i64 = stats.iter().map(|s| s.photo_count).sum();
    let ebird_candidates = crate::model::ebird::ebird_candidates(&state.items);

    // 补全每个物种的分类学信息（进程内 O(1) 缓存）
    let all_entries: Vec<AtlasEntry> = stats
        .into_iter()
        .map(|stat| {
            let taxon = resolve_species_taxon(&stat.species_name);
            AtlasEntry { stat, taxon }
        })
        .collect();

    let families = distinct_families(&all_entries);
    let search_query = state
        .atlas_search_input
        .as_ref()
        .map(|input| input.read(cx).value().to_string())
        .unwrap_or_default();
    let family_filter = state.atlas_family_filter.clone();
    let sort_mode = state.atlas_sort;

    let mut filtered = filter_entries(&all_entries, &search_query, family_filter.as_deref());
    sort_entries(&mut filtered, sort_mode);

    let selected = state.stats_selected_species.clone();
    let selected_entry = selected
        .as_deref()
        .and_then(|name| all_entries.iter().find(|e| e.stat.species_name == name))
        .cloned();
    let photos = state.stats_photos.clone();
    let photo_total = state.stats_photo_total;
    let monthly_counts = state.atlas_monthly_counts;
    let photo_dates = state.atlas_photo_dates.clone();
    let selected_hotspot = state.atlas_selected_hotspot.clone();
    let viewing_bg = state.app_config.viewing_background;

    let (bg, sidebar_bg, border, fg, muted, selection, primary, radius, mono) = {
        let t = cx.theme();
        (
            t.background,
            t.sidebar,
            t.border,
            t.foreground,
            t.muted_foreground,
            t.selection,
            t.primary,
            t.radius,
            t.mono_font_family.clone(),
        )
    };

    let show_family_strip = families.len() > 1 || family_filter.is_some();

    v_flex()
        .id("species-atlas-view")
        .w_full()
        .h_full()
        .min_h_0()
        .bg(bg)
        // ── 顶部紧凑内联 KPI 与检索栏 ──
        .child(
            h_flex()
                .w_full()
                .h(px(48.))
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .gap_3()
                .px_4()
                .bg(sidebar_bg)
                .border_b(BORDER_WIDTH)
                .border_color(border)
                // 左：紧凑内联 KPI（0.5px 竖线分隔，零中点）
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_3()
                        .child(render_inline_kpi(
                            "记录鸟种",
                            total_species.to_string(),
                            fg,
                            muted,
                            mono.clone(),
                        ))
                        .child(div().w(BORDER_WIDTH).h(px(18.)).bg(border))
                        .child(render_inline_kpi(
                            "识别个体",
                            total_photos.to_string(),
                            fg,
                            muted,
                            mono.clone(),
                        ))
                        .child(div().w(BORDER_WIDTH).h(px(18.)).bg(border))
                        .child(render_inline_kpi(
                            "覆盖目录",
                            folder_count.to_string(),
                            fg,
                            muted,
                            mono.clone(),
                        )),
                )
                // 右：实时检索框 + 导出 eBird CSV + 返回图库
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .when_some(state.atlas_search_input.clone(), |this, input| {
                            this.child(
                                div()
                                    .w(if compact { px(164.) } else { px(216.) })
                                    .child(Input::new(&input).small().cleanable(true).w_full()),
                            )
                        })
                        .child(
                            Button::new("btn-export-ebird")
                                .secondary()
                                .small()
                                .icon(IconName::Download)
                                .label("导出 eBird CSV")
                                .disabled(ebird_candidates == 0 || state.is_ebird_exporting)
                                .tooltip(if ebird_candidates == 0 {
                                    "当前目录没有带物种结论的照片"
                                } else {
                                    "导出当前目录的观鸟记录 CSV（汇总有物种结论的记录）"
                                })
                                .on_click(cx.listener(|_state, _, _window, cx| {
                                    let entity = cx.entity();
                                    defer_entity_action(cx, entity, |entity, cx| {
                                        start_ebird_export(entity, cx)
                                    });
                                })),
                        )
                        .child(
                            Button::new("btn-exit-stats")
                                .ghost()
                                .small()
                                .icon(IconName::Close)
                                .label(if compact { "返回" } else { "返回图库" })
                                .tooltip("退出鸟种名录返回图库 (Esc)")
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(Escape), cx);
                                }),
                        ),
                ),
        )
        // ── 条件按科筛选芯片行（多科或已选科时展示） ──
        .when(show_family_strip, |this| {
            this.child(
                h_flex()
                    .w_full()
                    .flex_shrink_0()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5()
                    .px_4()
                    .py_1p5()
                    .bg(bg)
                    .border_b(BORDER_WIDTH)
                    .border_color(border)
                    .child(
                        div()
                            .id("atlas-family-chip-all")
                            .flex_shrink_0()
                            .px_2()
                            .py_0p5()
                            .rounded(radius)
                            .cursor_pointer()
                            .border(BORDER_WIDTH)
                            .border_color(if family_filter.is_none() {
                                primary.opacity(0.65)
                            } else {
                                border
                            })
                            .bg(if family_filter.is_none() {
                                selection
                            } else {
                                sidebar_bg
                            })
                            .text_xs()
                            .text_color(if family_filter.is_none() { fg } else { muted })
                            .on_click(cx.listener(|state, _, _, cx| {
                                state.atlas_family_filter = None;
                                cx.notify();
                            }))
                            .child(format!("全部科 ({total_species})")),
                    )
                    .children(families.iter().take(16).enumerate().map(|(i, (fam, cnt))| {
                        let active = family_filter.as_deref() == Some(fam.as_str());
                        let fam_click = fam.clone();
                        div()
                            .id(("atlas-family-chip", i))
                            .flex_shrink_0()
                            .px_2()
                            .py_0p5()
                            .rounded(radius)
                            .cursor_pointer()
                            .border(BORDER_WIDTH)
                            .border_color(if active {
                                primary.opacity(0.65)
                            } else {
                                border
                            })
                            .bg(if active { selection } else { sidebar_bg })
                            .text_xs()
                            .text_color(if active { fg } else { muted })
                            .hover(move |s| s.text_color(fg))
                            .on_click(cx.listener(move |state, _, _, cx| {
                                if state.atlas_family_filter.as_deref() == Some(fam_click.as_str())
                                {
                                    state.atlas_family_filter = None;
                                } else {
                                    state.atlas_family_filter = Some(fam_click.clone());
                                }
                                cx.notify();
                            }))
                            .child(format!("{fam} {cnt}"))
                    })),
            )
        })
        // ── 主体双栏：左鸟种名录索引 / 右标本档案与跨目录照片墙 ──
        .child(
            h_flex()
                .w_full()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(render_atlas_index(
                    left_w,
                    &filtered,
                    sort_mode,
                    selected.as_deref(),
                    &state.atlas_collapsed_families,
                    &state.stats_species_scroll,
                    cx,
                ))
                .child(render_specimen_dossier(
                    selected.as_deref(),
                    selected_entry.as_ref(),
                    &photos,
                    photo_total,
                    &monthly_counts,
                    &photo_dates,
                    selected_hotspot.as_deref(),
                    viewing_bg,
                    &state.stats_photos_scroll,
                    state.thumb_image_cache.as_ref(),
                    cx,
                )),
        )
        .into_any_element()
}

/// 顶部单组紧凑内联 KPI：标签（`12px`）+ 等宽主数字（`20px`）。
fn render_inline_kpi(
    label: &'static str,
    value: String,
    fg: gpui_kit::Hsla,
    muted: gpui_kit::Hsla,
    mono: SharedString,
) -> AnyElement {
    h_flex()
        .items_baseline()
        .gap_1p5()
        .child(div().text_xs().text_color(muted).child(label))
        .child(
            div()
                .font_family(mono)
                .text_size(px(20.))
                .font_semibold()
                .text_color(fg)
                .child(value),
        )
        .into_any_element()
}

/// 左栏：鸟种名录索引（排序分段 + 平铺列表或可折叠科分组）。
#[allow(clippy::too_many_arguments)]
fn render_atlas_index(
    width: gpui_kit::Pixels,
    entries: &[AtlasEntry],
    sort_mode: AtlasSortMode,
    selected: Option<&str>,
    collapsed_families: &std::collections::HashSet<String>,
    scroll: &ScrollHandle,
    cx: &mut Context<AppState>,
) -> AnyElement {
    let (sidebar_bg, bg, popover, tab_bar, border, fg, muted, accent, radius, mono) = {
        let t = cx.theme();
        (
            t.sidebar,
            t.background,
            t.popover,
            t.tab_bar,
            t.border,
            t.foreground,
            t.muted_foreground,
            t.accent,
            t.radius,
            t.mono_font_family.clone(),
        )
    };

    let max_count = entries
        .iter()
        .map(|e| e.stat.photo_count)
        .max()
        .unwrap_or(1)
        .max(1);

    let mut list_items: Vec<AnyElement> = Vec::new();
    if entries.is_empty() {
        list_items.push(
            v_flex()
                .w_full()
                .py_8()
                .items_center()
                .justify_center()
                .gap_2()
                .child(Icon::new(IconName::Search).size(px(20.)).text_color(muted))
                .child(div().text_xs().text_color(muted).child("没有匹配的鸟种记录"))
                .into_any_element(),
        );
    } else if sort_mode == AtlasSortMode::ByFamily {
        let groups = group_by_family(entries);
        let mut row_seq = 0usize;
        for (g_idx, grp) in groups.into_iter().enumerate() {
            let is_collapsed = collapsed_families.contains(&grp.family_cn);
            let fam_toggle = grp.family_cn.clone();
            let species_cnt = grp.entries.len();

            // 可折叠科分组头
            list_items.push(
                h_flex()
                    .id(("atlas-family-hdr", g_idx))
                    .w_full()
                    .h(px(28.))
                    .px_2()
                    .gap_1p5()
                    .items_center()
                    .justify_between()
                    .rounded(radius)
                    .bg(bg)
                    .border(BORDER_WIDTH)
                    .border_color(border.opacity(0.6))
                    .cursor_pointer()
                    .hover(move |s| s.bg(accent))
                    .on_click(cx.listener(move |state, _, _, cx| {
                        if !state.atlas_collapsed_families.remove(&fam_toggle) {
                            state.atlas_collapsed_families.insert(fam_toggle.clone());
                        }
                        cx.notify();
                    }))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(if is_collapsed {
                                    IconName::ChevronRight
                                } else {
                                    IconName::ChevronDown
                                })
                                .size(px(12.))
                                .text_color(muted),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(fg)
                                    .child(grp.family_cn),
                            )
                            .when_some(grp.family_latin, |el, lat| {
                                el.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .italic()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(lat),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(mono.clone())
                            .text_xs()
                            .text_color(muted)
                            .child(format!("{species_cnt} 种")),
                    )
                    .into_any_element(),
            );

            if !is_collapsed {
                for entry in grp.entries {
                    list_items.push(render_species_row(
                        row_seq,
                        &entry,
                        max_count,
                        selected == Some(entry.stat.species_name.as_str()),
                        cx,
                    ));
                    row_seq += 1;
                }
            }
        }
    } else {
        for (idx, entry) in entries.iter().enumerate() {
            list_items.push(render_species_row(
                idx,
                entry,
                max_count,
                selected == Some(entry.stat.species_name.as_str()),
                cx,
            ));
        }
    }

    let sort_modes = [
        AtlasSortMode::PhotoCount,
        AtlasSortMode::Recent,
        AtlasSortMode::ByFamily,
    ];

    v_flex()
        .w(width)
        .flex_shrink_0()
        .h_full()
        .min_h_0()
        .bg(sidebar_bg)
        .border_r(BORDER_WIDTH)
        .border_color(border)
        // 顶部排序分段控制器
        .child(
            div()
                .w_full()
                .flex_shrink_0()
                .px_3()
                .py_2()
                .border_b(BORDER_WIDTH)
                .border_color(border.opacity(0.7))
                .child(
                    h_flex()
                        .w_full()
                        .p(px(2.))
                        .gap(px(2.))
                        .rounded(radius)
                        .bg(tab_bar)
                        .border(BORDER_WIDTH)
                        .border_color(border)
                        .children(sort_modes.into_iter().map(|mode| {
                            let active = sort_mode == mode;
                            div()
                                .id(SharedString::from(format!("atlas-sort-{mode:?}")))
                                .flex_1()
                                .h(px(22.))
                                .rounded(px(3.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_xs()
                                .when(active, |d| {
                                    d.bg(popover)
                                        .text_color(fg)
                                        .font_medium()
                                        .border(BORDER_WIDTH)
                                        .border_color(border)
                                })
                                .when(!active, |d| {
                                    d.border(BORDER_WIDTH)
                                        .border_color(gpui_kit::rgba(0x0000_0000))
                                        .text_color(muted)
                                        .hover(move |s| s.text_color(fg))
                                })
                                .on_click(cx.listener(move |state, _, _, cx| {
                                    state.atlas_sort = mode;
                                    cx.notify();
                                }))
                                .child(mode.label())
                        })),
                ),
        )
        // 物种滚动索引区（保留 stats_species_scroll 句柄与 stats-species-scroll ID）
        .child(
            crate::views::scroll_area::scroll_area_v(
                "stats-species-scroll",
                scroll,
                v_flex().w_full().p_2().gap_1().children(list_items),
            )
            .w_full()
            .flex_1()
            .min_h_0(),
        )
        .into_any_element()
}

/// 左栏单条物种行：中文名 + 斜体拉丁学名 + 首末目击跨度 + 占比条与计数（零左彩条）。
fn render_species_row(
    idx: usize,
    entry: &AtlasEntry,
    max_count: i64,
    is_selected: bool,
    cx: &mut Context<AppState>,
) -> AnyElement {
    let (fg, muted, primary, selection, accent, tab_bar, radius, mono) = {
        let t = cx.theme();
        (
            t.foreground,
            t.muted_foreground,
            t.primary,
            t.selection,
            t.accent,
            t.tab_bar,
            t.radius,
            t.mono_font_family.clone(),
        )
    };

    let ratio = (entry.stat.photo_count as f32 / max_count as f32).clamp(0.04, 1.0);
    let name_for_click = entry.stat.species_name.clone();
    let latin = entry.taxon.latin_name.clone();
    let span = format_date_span(
        entry.stat.first_date.as_deref(),
        entry.stat.last_date.as_deref(),
    );

    v_flex()
        .id(("stats-species-row", idx))
        .w_full()
        .px_2p5()
        .py_2()
        .gap_1()
        .rounded(radius)
        .border(BORDER_WIDTH)
        .border_color(if is_selected {
            primary.opacity(0.65)
        } else {
            gpui_kit::rgba(0x0000_0000).into()
        })
        .bg(if is_selected {
            selection
        } else {
            gpui_kit::rgba(0x0000_0000).into()
        })
        .cursor_pointer()
        .when(!is_selected, |d| d.hover(move |s| s.bg(accent)))
        .on_click(cx.listener(move |state, _, _, cx| {
            select_stats_species(state, &name_for_click);
            cx.notify();
        }))
        // 第 1 行：中文名 + 照片计数
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .font_medium()
                        .text_color(fg)
                        .child(entry.stat.species_name.clone()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .font_family(mono.clone())
                        .text_xs()
                        .text_color(if is_selected { fg } else { muted })
                        .child(format!("{} 条", entry.stat.photo_count)),
                ),
        )
        // 第 2 行：斜体拉丁双名法 + 首末目击跨度
        .when(latin.is_some() || span.is_some(), |el| {
            el.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .italic()
                            .text_xs()
                            .text_color(muted)
                            .child(latin.unwrap_or_default()),
                    )
                    .when_some(span, |row, s| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .font_family(mono.clone())
                                .text_xs()
                                .text_color(muted)
                                .child(s),
                        )
                    }),
            )
        })
        // 第 3 行：极简 3px 占比条
        .child(
            div()
                .w_full()
                .h(px(3.))
                .rounded(px(1.5))
                .bg(tab_bar)
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .rounded(px(1.5))
                        .bg(if is_selected {
                            primary
                        } else {
                            primary.opacity(0.6)
                        })
                        .w(gpui_kit::relative(ratio)),
                ),
        )
        .into_any_element()
}

/// 右栏：物种标本档案头 + 12 个月观测节律柱阵 + 校准画布跨目录标本照片墙。
#[allow(clippy::too_many_arguments)]
fn render_specimen_dossier(
    selected: Option<&str>,
    selected_entry: Option<&AtlasEntry>,
    photos: &[StatsPhoto],
    total: usize,
    monthly_counts: &[usize; 12],
    photo_dates: &std::collections::HashMap<String, String>,
    selected_hotspot: Option<&str>,
    viewing_bg: photo_config::ViewingBackground,
    scroll: &ScrollHandle,
    thumb_cache: Option<&gpui_kit::Entity<crate::image::LruImageCache>>,
    cx: &mut Context<AppState>,
) -> AnyElement {
    let (bg, sidebar_bg, border, fg, muted, primary, selection, muted_bg, radius, mono) = {
        let t = cx.theme();
        (
            t.background,
            t.sidebar,
            t.border,
            t.foreground,
            t.muted_foreground,
            t.primary,
            t.selection,
            t.muted,
            t.radius,
            t.mono_font_family.clone(),
        )
    };
    let canvas = viewing_canvas_style(viewing_bg, cx);

    let Some(species) = selected else {
        return v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(bg)
            .items_center()
            .justify_center()
            .gap_3()
            .p_6()
            .child(
                Icon::new(IconName::BookOpen)
                    .size(px(28.))
                    .text_color(muted),
            )
            .child(
                div()
                    .text_sm()
                    .font_medium()
                    .text_color(fg)
                    .child("鸟种标本档案"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("从左侧名录选择一个物种，查看拉丁学名、全年观测节律与跨目录照片记录"),
            )
            .into_any_element();
    };

    let taxon: SpeciesTaxonInfo = selected_entry
        .map(|e| e.taxon.clone())
        .unwrap_or_else(|| resolve_species_taxon(species));
    let first_ymd = selected_entry
        .and_then(|e| e.stat.first_date.as_deref())
        .and_then(format_ymd);
    let last_ymd = selected_entry
        .and_then(|e| e.stat.last_date.as_deref())
        .and_then(format_ymd);

    // 跨目录统计与可选点位过滤
    let mut folders: Vec<String> = photos.iter().map(|p| p.folder.clone()).collect();
    folders.sort_unstable();
    folders.dedup();
    let folder_kinds = folders.len();
    let truncated = photos.len() < total;

    let visible_photos: Vec<&StatsPhoto> = match selected_hotspot {
        Some(dir) => photos.iter().filter(|p| p.folder == dir).collect(),
        None => photos.iter().collect(),
    };

    // 分类层级中性芯片（目 / 科 / 属）
    let mut rank_pills: Vec<String> = Vec::new();
    if let Some(order) = &taxon.order_cn {
        rank_pills.push(order.clone());
    }
    if let Some(fam) = &taxon.family_cn {
        rank_pills.push(fam.clone());
    }
    if let Some(genus) = &taxon.genus_cn {
        rank_pills.push(genus.clone());
    }

    // 12 个月观测节律柱阵数据
    let normalized = normalize_monthly_cadence(monthly_counts);
    let peak = peak_month(monthly_counts);

    let cadence_bars: Vec<AnyElement> = (0..12)
        .map(|m| {
            let count = monthly_counts[m];
            let ratio = normalized[m];
            let bar_h = if count > 0 {
                (ratio * 24.0).max(4.0)
            } else {
                2.0
            };
            let tip = format!("{}：{} 张照片", MONTH_LABELS[m], count);
            v_flex()
                .id(("atlas-month-bar", m))
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_1()
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .child(
                    div()
                        .w_full()
                        .h(px(26.))
                        .flex()
                        .items_end()
                        .justify_center()
                        .child(
                            div()
                                .w_full()
                                .max_w(px(28.))
                                .h(px(bar_h))
                                .rounded_t(px(2.))
                                .bg(if count > 0 { primary } else { border }),
                        ),
                )
                .child(
                    div()
                        .font_family(mono.clone())
                        .text_xs()
                        .text_color(if count > 0 { fg } else { muted })
                        .child(MONTH_LABELS[m]),
                )
                .into_any_element()
        })
        .collect();

    // 跨目录照片墙卡片
    let tiles: Vec<AnyElement> = visible_photos
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let folder = p.folder.clone();
            let rel_path = p.rel_path.clone();
            let full_label = p.full_path.to_string_lossy().to_string();
            let date_str = photo_dates.get(&full_label).cloned();
            let folder_tail = Path::new(&p.folder)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| p.folder.clone());
            let file_label = p
                .full_path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| p.rel_path.clone());
            let tip = match &date_str {
                Some(d) => format!("{full_label}  {d}"),
                None => full_label.clone(),
            };
            let hover_border = canvas.accent;
            let well = canvas.tile_well;
            let ink = canvas.ink;
            let ink_muted = canvas.ink_muted;

            v_flex()
                .id(("stats-photo", i))
                .w(px(148.))
                .flex_shrink_0()
                .gap_1()
                .cursor_pointer()
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_click(cx.listener(move |_state, _, _, cx| {
                    let entity = cx.entity().clone();
                    let folder = folder.clone();
                    let rel_path = rel_path.clone();
                    defer_entity_action(cx, entity, move |entity, cx| {
                        open_stats_photo(entity, folder.clone(), rel_path.clone(), cx);
                    });
                }))
                .child(
                    div()
                        .w(px(148.))
                        .h(px(108.))
                        .rounded(px(2.))
                        .border(BORDER_WIDTH)
                        .border_color(border.opacity(0.6))
                        .bg(well)
                        .overflow_hidden()
                        .hover(move |s| s.border_color(hover_border))
                        .child(match &p.thumb_path {
                            Some(thumb) => img(thumb.clone())
                                .when_some(thumb_cache, |el, c| el.image_cache(c))
                                .size_full()
                                .object_fit(gpui_kit::ObjectFit::Cover)
                                .into_any_element(),
                            None => v_flex()
                                .size_full()
                                .items_center()
                                .justify_center()
                                .p_2()
                                .child(
                                    div()
                                        .w_full()
                                        .truncate()
                                        .text_center()
                                        .text_xs()
                                        .text_color(ink_muted)
                                        .child(file_label.clone()),
                                )
                                .into_any_element(),
                        }),
                )
                .child(
                    v_flex()
                        .w_full()
                        .gap_0p5()
                        .child(
                            div()
                                .w_full()
                                .truncate()
                                .font_family(mono.clone())
                                .text_xs()
                                .text_color(ink)
                                .child(date_str.unwrap_or(file_label)),
                        )
                        .child(
                            div()
                                .w_full()
                                .truncate()
                                .text_xs()
                                .text_color(ink_muted)
                                .child(folder_tail),
                        ),
                )
                .into_any_element()
        })
        .collect();

    v_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .min_h_0()
        // ── 标本档案头 + 12 月观测节律 ──
        .child(
            v_flex()
                .w_full()
                .flex_shrink_0()
                .px_4()
                .py_3()
                .gap_2p5()
                .bg(sidebar_bg)
                .border_b(BORDER_WIDTH)
                .border_color(border)
                // 物种标题行（20px 中文名 + 斜体拉丁名 + 中性分类层级芯片）
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .items_baseline()
                        .justify_between()
                        .gap_2()
                        .child(
                            h_flex()
                                .items_baseline()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(px(20.))
                                        .font_semibold()
                                        .text_color(fg)
                                        .child(species.to_string()),
                                )
                                .when_some(taxon.latin_name.clone(), |el, lat| {
                                    el.child(
                                        div()
                                            .italic()
                                            .text_sm()
                                            .text_color(muted)
                                            .child(lat),
                                    )
                                }),
                        )
                        .when(!rank_pills.is_empty(), |el| {
                            el.child(h_flex().items_center().gap_1p5().children(
                                rank_pills.into_iter().map(|pill| {
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded(radius)
                                        .bg(muted_bg)
                                        .border(BORDER_WIDTH)
                                        .border_color(border)
                                        .text_xs()
                                        .text_color(muted)
                                        .child(pill)
                                }),
                            ))
                        }),
                )
                // 观测遥测行（首末见日期 + 照片数 + 目录分布，竖向 0.5px 线分隔，零中点）
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .font_family(mono.clone())
                        .text_xs()
                        .text_color(muted)
                        .child(format!("{total} 张照片"))
                        .when_some(first_ymd, |el, d| {
                            el.child(div().w(BORDER_WIDTH).h(px(12.)).bg(border))
                                .child(format!("首见 {d}"))
                        })
                        .when_some(last_ymd, |el, d| {
                            el.child(div().w(BORDER_WIDTH).h(px(12.)).bg(border))
                                .child(format!("末见 {d}"))
                        })
                        .child(div().w(BORDER_WIDTH).h(px(12.)).bg(border))
                        .child(if truncated {
                            format!("跨 {folder_kinds} 处目录（仅展示前 {} 张）", photos.len())
                        } else {
                            format!("跨 {folder_kinds} 处目录")
                        }),
                )
                // 多目录时提供目录点位快筛芯片
                .when(folders.len() > 1, |el| {
                    el.child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .id("atlas-hotspot-all")
                                    .px_2()
                                    .py_0p5()
                                    .rounded(radius)
                                    .cursor_pointer()
                                    .border(BORDER_WIDTH)
                                    .border_color(if selected_hotspot.is_none() {
                                        primary.opacity(0.65)
                                    } else {
                                        border
                                    })
                                    .bg(if selected_hotspot.is_none() {
                                        selection
                                    } else {
                                        bg
                                    })
                                    .text_xs()
                                    .text_color(if selected_hotspot.is_none() { fg } else { muted })
                                    .on_click(cx.listener(|state, _, _, cx| {
                                        state.atlas_selected_hotspot = None;
                                        cx.notify();
                                    }))
                                    .child("全部目录"),
                            )
                            .children(folders.iter().take(8).enumerate().map(|(i, dir)| {
                                let active = selected_hotspot == Some(dir.as_str());
                                let tail = Path::new(dir)
                                    .file_name()
                                    .map(|n| n.to_string_lossy().to_string())
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or_else(|| dir.clone());
                                let dir_click = dir.clone();
                                div()
                                    .id(("atlas-hotspot", i))
                                    .px_2()
                                    .py_0p5()
                                    .rounded(radius)
                                    .cursor_pointer()
                                    .border(BORDER_WIDTH)
                                    .border_color(if active {
                                        primary.opacity(0.65)
                                    } else {
                                        border
                                    })
                                    .bg(if active { selection } else { bg })
                                    .text_xs()
                                    .text_color(if active { fg } else { muted })
                                    .on_click(cx.listener(move |state, _, _, cx| {
                                        if state.atlas_selected_hotspot.as_deref()
                                            == Some(dir_click.as_str())
                                        {
                                            state.atlas_selected_hotspot = None;
                                        } else {
                                            state.atlas_selected_hotspot = Some(dir_click.clone());
                                        }
                                        cx.notify();
                                    }))
                                    .child(tail)
                            })),
                    )
                })
                // 12 个月观测节律柱阵（全年观测节律 1月–12月）
                .child(
                    v_flex()
                        .w_full()
                        .p_2p5()
                        .gap_1p5()
                        .rounded(radius)
                        .bg(bg)
                        .border(BORDER_WIDTH)
                        .border_color(border)
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(fg)
                                        .child("全年观测节律"),
                                )
                                .child(
                                    div()
                                        .font_family(mono.clone())
                                        .text_xs()
                                        .text_color(muted)
                                        .child(match peak {
                                            Some((m, c)) => format!("峰值 {m}月（{c} 张）"),
                                            None => "暂无拍摄日期数据".to_string(),
                                        }),
                                ),
                        )
                        .child(h_flex().w_full().items_end().gap_1().children(cadence_bars)),
                ),
        )
        // ── 跨目录标本照片墙（Zone A 校准中性画布 + stats_photos_scroll 句柄） ──
        .child(
            div()
                .w_full()
                .flex_1()
                .min_h_0()
                .bg(canvas.bg)
                .child(if tiles.is_empty() {
                    v_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .text_color(canvas.ink_muted)
                        .child("该物种暂无可展示的照片记录")
                        .into_any_element()
                } else {
                    crate::views::scroll_area::scroll_area_v(
                        "stats-photos-scroll",
                        scroll,
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .p_3()
                            .gap_2p5()
                            .children(tiles),
                    )
                    .w_full()
                    .h_full()
                    .into_any_element()
                }),
        )
        .into_any_element()
}
