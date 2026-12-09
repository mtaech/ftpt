//! 照片网格视图组件（Calibrated Specimen Tile，100% 适配 `uniform_list` 等高虚拟化）。
//!
//! - Zone A 校准中性画布（严格零彩度，跟随主题或四档暗房灰阶）
//! - 堆叠与连拍显性化：多成员卡片顶部 3px 居中台阶条 + 左上语义角标（`JPG+ARW` / `连拍 ×N`）
//!   + 左下 `★ 最优` 标 + 选中堆叠卡片底部内嵌成员切换条（点击直切格式/连拍帧 + `Q/E` 提示）
//! - `fit_thumbnail()` 显式等比尺寸：彻底避免 GPUI `img()` 拉伸或裁切竖构图/宽幅照片
//! - 全界面统一 `0.5px` 发丝线、最低 `12px` 字号、零中点 `·`、零左彩条
//! - 完整保留 `photo-grid-a11y` / `("grid-row", usize)` / `("grid-cell", usize)` 无障碍与冒烟 ID

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::base::ElementExt as _;
use gpui_kit::component::dock::DockPlacement;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarHandle as _};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Icon, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, Context, IntoElement, MouseButton, Role, SharedString, TestSupportExt as _,
    Window, div, img, prelude::*, px, uniform_list,
};
use photo_domain::{CaptureMeta, ColorLabel, Flag, Rating, RecognitionStatus};

use crate::actions::OpenDirectory;
use crate::image::{THUMB_SIZE_GRID, source_file_of};
use crate::model::stacks::{
    StackGroup, format_short_label, stack_badge_label, stack_member_chip_label,
    visible_stack_member_positions,
};
use crate::state::engine_ops::{defer_entity_action, start_scan};
use crate::state::{AppState, ViewMode};
use crate::theme::{
    BORDER_WIDTH, COLOR_LABEL_BLUE, COLOR_LABEL_GREEN, COLOR_LABEL_PURPLE, COLOR_LABEL_RED,
    COLOR_LABEL_YELLOW, LightsOutMode, hex_to_hsla, semantic_colors, viewing_canvas_style_for,
};

/// 网格卡片顶部堆叠台阶槽固定高度（全部卡片统一预留，确保 `uniform_list` 严格等高）。
const STACK_STEP_SLOT_H: f32 = 5.0;
/// 卡片双行标本信息脚固定高度（13px 主行 + 12px 光学遥测/星级行）。
const TILE_FOOTER_H: f32 = 46.0;
/// 选中堆叠卡片内嵌成员切换条高度（绝对定位在图片槽底缘，不改变行高）。
const MEMBER_STRIP_H: f32 = 28.0;

pub fn render_photo_grid(
    state: &AppState,
    window: &mut Window,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    // 离开预览态回到图库后，下次切回预览时强制重新同步胶片条位置
    state.filmstrip_synced.set(None);
    // ── 1. 空态：尚未打开目录 ──
    if state.current_dir.is_none() {
        return render_empty_state(state, cx).into_any_element();
    }

    let canvas = viewing_canvas_style_for(state.app_config.viewing_background, state.lights_out, cx);
    let body: AnyElement = if state.stack_groups.is_empty() {
        render_no_match_state(canvas.bg, cx).into_any_element()
    } else {
        render_grid_body(state, window, cx).into_any_element()
    };

    v_flex()
        .size_full()
        .bg(canvas.bg)
        .child(div().flex_1().min_h(px(0.)).overflow_hidden().child(body))
        .into_any_element()
}

/// 网格主体（按行虚拟化渲染，严格等高）。
fn render_grid_body(
    state: &AppState,
    window: &mut Window,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let cols = state.grid_columns.clamp(2, 5);
    let total_groups = state.stack_groups.len();
    let row_count = total_groups.div_ceil(cols);

    // 名录跳转 / 预览切回图库 / 筛选排序重排后，把主选中照片所在行居中滚入可视区
    let sync_key = (
        state.scan_generation,
        state.pipeline_version,
        cols,
        state.primary_selected_index(),
    );
    if state.grid_synced.get() != Some(sync_key) {
        cx.defer_in(window, move |state, _window, cx| {
            if state.grid_synced.get() == Some(sync_key) {
                return;
            }
            state.sync_grid_to_active(sync_key);
            cx.notify();
        });
    }

    let list_vw = f32::from(state.grid_scroll.viewport_bounds().size.width);
    let container_w = state
        .grid_viewport_size
        .map(|(w, _)| w as f32)
        .unwrap_or_else(|| estimate_grid_width(state, window, cx));
    let content_w = if list_vw > 10.0 {
        list_vw
    } else {
        (container_w - 24.0).max(0.0)
    };
    let thumb_edge = thumb_edge_for(content_w, cols);

    let scroll_handle = state.grid_scroll.clone();
    let canvas = viewing_canvas_style_for(state.app_config.viewing_background, state.lights_out, cx);

    div()
        .id("photo-grid-viewport")
        .w_full()
        .h_full()
        // Zone A 校准中性画布（关灯态同步压入暗房深黑，浅色主题下亦无白底刺眼）
        .bg(canvas.bg)
        .p(px(12.))
        .on_prepaint({
            let entity = cx.entity().clone();
            move |bounds, _window, cx| {
                let w = f32::from(bounds.size.width) as f64;
                let h = f32::from(bounds.size.height) as f64;
                if w > 10.0 && h > 10.0 {
                    entity.update(cx, |state, cx| {
                        let changed = match state.grid_viewport_size {
                            Some((cur_w, cur_h)) => {
                                (cur_w - w).abs() >= 1.0 || (cur_h - h).abs() >= 1.0
                            }
                            None => true,
                        };
                        if changed {
                            state.grid_viewport_size = Some((w, h));
                            cx.notify();
                        }
                    });
                }
            }
        })
        .child(
            div()
                .id("photo-grid-a11y")
                .role(Role::Grid)
                .aria_label(crate::model::grid_container_label(
                    state.display_order.len(),
                    cols,
                    state.selected_indices.len(),
                ))
                .aria_row_count(row_count)
                .aria_column_count(cols)
                .test_support()
                .relative()
                .size_full()
                .child(
                    uniform_list(
                        "grid-rows",
                        row_count,
                        cx.processor(move |state, range: std::ops::Range<usize>, _window, cx| {
                            state.prioritize_grid_thumbnails(range.clone(), cols);
                            let mut rows = Vec::new();
                            for row_idx in range {
                                let start: usize = row_idx * cols;
                                let end: usize = (start + cols).min(total_groups);
                                let groups_in_row = &state.stack_groups[start..end];

                                rows.push(
                                    div()
                                        .id(("grid-row", row_idx))
                                        .role(Role::Row)
                                        .aria_row_index(row_idx)
                                        .test_support()
                                        .w_full()
                                        .pb(px(12.))
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .gap(px(12.))
                                                .children(groups_in_row.iter().enumerate().map(
                                                    |(c_idx, group)| {
                                                        let global_group_idx = start + c_idx;
                                                        render_grid_cell(
                                                            state,
                                                            group,
                                                            global_group_idx,
                                                            thumb_edge,
                                                            cols,
                                                            row_count,
                                                            cx,
                                                        )
                                                    },
                                                ))
                                                .when(groups_in_row.len() < cols, |this| {
                                                    let filler_count = cols - groups_in_row.len();
                                                    this.children(
                                                        (0..filler_count).map(|_| div().flex_1()),
                                                    )
                                                }),
                                        ),
                                );
                            }
                            rows
                        }),
                    )
                    .h_full()
                    .track_scroll(&scroll_handle),
                )
                .child(Scrollbar::vertical(&scroll_handle)),
        )
        .into_any_element()
}

/// 空态：尚未打开任何目录。
fn render_empty_state(
    state: &AppState,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let recents: Vec<PathBuf> = state.recent_dirs.iter().take(4).cloned().collect();
    let border = cx.theme().border;
    let muted = cx.theme().muted_foreground;
    let foreground = cx.theme().foreground;
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .bg(cx.theme().background)
        .child(
            v_flex()
                .w(px(480.))
                .max_w_full()
                .p_6()
                .gap_4()
                .child(
                    h_flex()
                        .items_center()
                        .gap_3()
                        .child(
                            Icon::new(IconName::FolderOpen)
                                .size(px(24.))
                                .text_color(foreground),
                        )
                        .child(
                            div()
                                .text_xl()
                                .font_semibold()
                                .text_color(foreground)
                                .child("从照片开始"),
                        ),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child("打开照片文件夹直接浏览、筛选与物种识别，原始文件不会被搬动。"),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_3()
                        .child(
                            Button::new("btn-empty-open")
                                .primary()
                                .icon(IconName::FolderOpen)
                                .label("打开文件夹…")
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(OpenDirectory), cx);
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child("支持拖入目录或 Ctrl+O"),
                        ),
                )
                .when(!recents.is_empty(), |this| {
                    this.child(div().w_full().border_t(BORDER_WIDTH).border_color(border))
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(muted)
                                .child("最近浏览"),
                        )
                        .children(recents.into_iter().map(|dir| {
                            let removable = state
                                .removable_drives
                                .iter()
                                .any(|d| dir.starts_with(&d.path));
                            render_recent_row(dir, removable, cx)
                        }))
                }),
        )
}

/// 空态最近浏览行：路径末三段 + 已连接/本机状态标，点击扫描进入。
fn render_recent_row(
    dir: PathBuf,
    removable: bool,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let display = display_path(&dir);
    let full = dir.to_string_lossy().to_string();
    let theme = cx.theme();
    let sem = semantic_colors(cx);
    let hover_bg = theme.accent;
    let muted = theme.muted_foreground;
    let foreground = theme.foreground;
    let border = theme.border;
    let popover = theme.popover;
    let radius = theme.radius;

    h_flex()
        .id(SharedString::from(format!("empty-recent-{full}")))
        .w_full()
        .items_center()
        .gap_3()
        .px_2()
        .py_1p5()
        .rounded(radius)
        .cursor_pointer()
        .aria_label(SharedString::from(full.clone()))
        .tooltip({
            let full = full.clone();
            move |window, cx| Tooltip::new(full.clone()).build(window, cx)
        })
        .hover(move |s| s.bg(hover_bg))
        .child(
            Icon::new(if removable {
                IconName::HardDrive
            } else {
                IconName::Folder
            })
            .size(px(15.))
            .text_color(muted),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .text_sm()
                .text_color(foreground)
                .child(display),
        )
        .child(if removable {
            div()
                .flex_shrink_0()
                .px_1p5()
                .py(px(1.))
                .rounded(radius)
                .bg(sem.pick.opacity(0.14))
                .border(BORDER_WIDTH)
                .border_color(sem.pick.opacity(0.36))
                .text_xs()
                .font_medium()
                .text_color(sem.pick)
                .child("已连接")
        } else {
            div()
                .flex_shrink_0()
                .px_1p5()
                .py(px(1.))
                .rounded(radius)
                .bg(popover)
                .border(BORDER_WIDTH)
                .border_color(border)
                .text_xs()
                .text_color(muted)
                .child("本机")
        })
        .on_click(cx.listener(move |_state, _, _, cx| {
            let dir = dir.clone();
            let entity = cx.entity().clone();
            defer_entity_action(cx, entity, move |entity, cx| {
                let recursive = entity.read(cx).app_config.include_subdirectories;
                start_scan(entity, dir, recursive, cx);
            });
        }))
}

/// 取路径末 3 段做短标签（`/` 分隔，零 `·`）。
fn display_path(dir: &std::path::Path) -> String {
    let parts: Vec<String> = dir
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(n) => Some(n.to_string_lossy().to_string()),
            _ => None,
        })
        .collect();
    let start = parts.len().saturating_sub(3);
    let joined = parts[start..].join(" / ");
    if joined.is_empty() {
        dir.to_string_lossy().to_string()
    } else {
        joined
    }
}

fn render_no_match_state(canvas_bg: gpui_kit::Hsla, cx: &Context<AppState>) -> impl IntoElement {
    let theme = cx.theme();
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .bg(canvas_bg)
        .child(
            v_flex()
                .items_center()
                .justify_center()
                .px_8()
                .py_6()
                .gap_2()
                .rounded(theme.radius)
                .border(BORDER_WIDTH)
                .border_color(theme.border)
                .bg(theme.popover)
                .child(
                    Icon::new(IconName::FunnelX)
                        .size(px(22.))
                        .text_color(theme.muted_foreground),
                )
                .child(
                    div()
                        .font_semibold()
                        .text_sm()
                        .text_color(theme.foreground)
                        .child("没有找到匹配筛选条件的照片"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("请在上方筛选栏调整或清除筛选条件"),
                ),
        )
}

/// 将图片自然像素尺寸 `size` 按原比例适配进 `edge × edge` 正方形内框，
/// 保证两边都不超出且至少一边贴满——彻底避免 GPUI `img()` 按内在比例撑坏容器。
pub(crate) fn fit_thumbnail(edge: f32, size: (u32, u32)) -> (f32, f32) {
    let edge = edge.max(1.0);
    let w = size.0.max(1) as f32;
    let h = size.1.max(1) as f32;
    let scale = (edge / w).min(edge / h);
    ((w * scale).max(1.0), (h * scale).max(1.0))
}

/// 解析缩略图路径与精确像素尺寸：
/// - 优先从 `ThumbReadyIndex` 内存索引直取（0 次系统调用）；
/// - 首次绘制若尚未记录尺寸，仅读一次 JPEG SOF 头部并回填进 `ThumbReadyIndex`（不解码像素、不重读）；
/// - 读头失败回退 `meta.image_width/height`，最后兜底正方 `(1, 1)`。
fn resolve_thumb_with_dims(
    state: &AppState,
    meta: &CaptureMeta,
) -> Option<(PathBuf, Option<(u32, u32)>)> {
    if meta.has_crop
        && meta.crop_hash != 0
        && let Some((hash, path, dims)) = state.cropped_thumbs.get(&meta.primary_path)
        && *hash == meta.crop_hash
    {
        return Some((path.clone(), Some(*dims)));
    }
    let cache = state.image_manager.thumbnail_cache()?;
    let ready = state.image_manager.ready_index()?;
    let source = source_file_of(meta)?;
    let key = cache.cache_key(&source, THUMB_SIZE_GRID, "std");
    let entry = ready.get_ready(&key)?;
    if let Some(dims) = entry.dimensions {
        return Some((entry.path, Some(dims)));
    }
    let dims = photo_engine::thumbnail::read_jpeg_dimensions(&entry.path)
        .or_else(|| meta.image_width.zip(meta.image_height));
    ready.mark_ready(key, entry.path.clone(), dims.or(Some((1, 1))));
    Some((entry.path, dims))
}

/// cell 内图片区边长（正方形）=（内容宽 − 列间距）/ 列数。
fn thumb_edge_for(content_w: f32, cols: usize) -> f32 {
    let gaps = 12.0 * (cols.saturating_sub(1)) as f32;
    ((content_w - gaps) / cols as f32).floor().max(1.0)
}

/// 首帧兜底：按「窗口宽 − 停靠区」估算网格容器宽度。
fn estimate_grid_width(state: &AppState, window: &mut Window, cx: &mut Context<AppState>) -> f32 {
    let mut avail = f32::from(window.viewport_size().width);
    if let Some(area) = &state.dock_area {
        let area = area.read(cx);
        if area.is_dock_open(DockPlacement::Left) {
            avail -= area
                .dock_size(DockPlacement::Left)
                .map(f32::from)
                .unwrap_or(state.left_panel_width);
        }
        if area.is_dock_open(DockPlacement::Right) {
            avail -= area
                .dock_size(DockPlacement::Right)
                .map(f32::from)
                .unwrap_or(state.right_panel_width);
        }
    } else {
        avail -= state.left_panel_width + state.right_panel_width;
    }
    avail.max(200.0)
}

fn render_grid_cell(
    state: &AppState,
    group: &StackGroup,
    group_idx: usize,
    thumb_edge: f32,
    cols: usize,
    row_count: usize,
    cx: &Context<AppState>,
) -> impl IntoElement {
    let active_item_idx = group.active;
    let cell_row = group_idx / cols.max(1);
    let cell_col = group_idx % cols.max(1);
    let meta = state.items.get(active_item_idx);

    let is_selected = state.selected_indices.contains(&active_item_idx);
    let is_anchor = state.anchor_index == Some(active_item_idx);
    let is_stacked = group.members.len() > 1;
    let group_selected = is_selected
        || (is_stacked
            && group
                .members
                .iter()
                .any(|m| state.selected_indices.contains(m)));
    let show_member_strip = is_stacked && group_selected;

    let canvas = viewing_canvas_style_for(state.app_config.viewing_background, state.lights_out, cx);
    let sem = semantic_colors(cx);
    let mono_font = cx.theme().mono_font_family.clone();
    let (ink, ink_muted) = (canvas.ink, canvas.ink_muted);

    let file_name = meta
        .map(|m| m.display_name())
        .unwrap_or_else(|| "IMG".to_string());
    let file_size_str = meta
        .and_then(|m| m.file_size)
        .map(|s| format!("{:.1}M", s as f64 / 1_048_576.0))
        .unwrap_or_default();
    let format_str = meta.map(|m| m.primary_format.clone()).unwrap_or_default();
    let short_fmt = meta.map(format_short_label).unwrap_or_default();
    let stack_badge = stack_badge_label(group, &state.items);
    let show_single_format_badge =
        !is_stacked && !matches!(short_fmt.as_str(), "JPG" | "JPEG" | "");

    let rating = meta.map(|m| m.rating).unwrap_or(Rating::None);
    let color_label = meta.map(|m| m.color_label).unwrap_or(ColorLabel::None);
    let flag = meta.and_then(|m| m.flag);
    let is_rejected = flag == Some(Flag::Reject);
    let taxon_name = meta
        .and_then(|m| m.taxon_name.clone())
        .filter(|n| !n.trim().is_empty());
    let is_best = meta.is_some_and(|m| state.best_frame_paths.contains(&m.primary_path));
    let has_adjustments = meta.is_some_and(|m| m.has_adjustments);
    let has_crop = meta.is_some_and(|m| m.has_crop);
    let is_empty_source = meta.is_some_and(|m| m.is_empty_source());
    let subject_count = meta.map_or(0, |m| m.subjects.len());
    let needs_review = meta.is_some_and(|m| {
        m.has_subject_needing_review(
            state.app_config.recognition_review_threshold,
            state.app_config.recognition_review_gap_threshold,
        )
    });
    let is_unrecognized =
        meta.is_some_and(|m| m.recognition_status == Some(RecognitionStatus::Unrecognized));

    let thumb_resolved = meta.and_then(|m| resolve_thumb_with_dims(state, m));

    let ring_color = if is_selected {
        if is_anchor || state.selected_indices.len() <= 1 {
            canvas.accent
        } else {
            canvas.accent.opacity(0.68)
        }
    } else {
        gpui_kit::rgba(0x0000_0000).into()
    };
    let hover_ring = if is_selected {
        ring_color
    } else {
        canvas.hover_border
    };

    let step_border = if group_selected {
        canvas.accent.opacity(0.65)
    } else if canvas.is_light {
        canvas.ink.opacity(0.24)
    } else {
        canvas.ink.opacity(0.28)
    };

    let badge_bg = gpui_kit::rgba(0x1010_10d4);
    let badge_line = gpui_kit::rgba(0xffff_ff28);
    let badge_bottom_px = if show_member_strip {
        MEMBER_STRIP_H + 4.0
    } else {
        6.0
    };

    // 悬停提示：文件名 + 体积 + 物种名（空格分隔，零中点 `·`）
    let tooltip_text = {
        let mut parts = vec![file_name.clone()];
        if !file_size_str.is_empty() {
            parts.push(file_size_str.clone());
        }
        if let Some(ref sp) = taxon_name {
            parts.push(sp.clone());
        }
        parts.join("  ")
    };

    // 光学遥测行（焦距 + 快门，缺失则回退文件名或体积，零 `·`）
    let telemetry_line = build_tile_telemetry(meta, taxon_name.is_some(), &file_name, &file_size_str);
    let primary_title = taxon_name.clone().unwrap_or_else(|| file_name.clone());

    let inner_edge = (thumb_edge - 4.0).max(1.0);

    // 选中堆叠成员切换条数据（按窗口化限制最多 5 枚芯片，保证窄屏不溢出）
    let member_strip_data = if show_member_strip {
        let active_pos = group
            .members
            .iter()
            .position(|&idx| idx == active_item_idx)
            .unwrap_or(0);
        let positions = visible_stack_member_positions(group.members.len(), active_pos, 5);
        let chips: Vec<(usize, String, String, bool)> = positions
            .into_iter()
            .filter_map(|pos| {
                let &m_idx = group.members.get(pos)?;
                let label = stack_member_chip_label(group, pos, m_idx, &state.items);
                let tip = state
                    .items
                    .get(m_idx)
                    .map(|m| m.display_name())
                    .unwrap_or_else(|| label.clone());
                Some((m_idx, label, tip, m_idx == active_item_idx))
            })
            .collect();
        let qe_hint = if group.members.len() > 5 {
            format!("{}/{} Q/E", active_pos + 1, group.members.len())
        } else {
            "Q/E".to_string()
        };
        Some((chips, qe_hint))
    } else {
        None
    };

    v_flex()
        .id(("grid-cell", active_item_idx))
        .flex_1()
        .min_w(px(0.))
        .cursor_pointer()
        .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(
                move |state: &mut AppState, event: &gpui_kit::MouseDownEvent, _window, cx| {
                    let target = active_item_idx;
                    if event.click_count == 2 {
                        state.select_single(target);
                        state.view_mode = ViewMode::Preview;
                        cx.notify();
                        return;
                    }

                    let is_ctrl = event.modifiers.control || event.modifiers.platform;
                    let is_shift = event.modifiers.shift;

                    if is_ctrl {
                        state.toggle_select(target);
                    } else if is_shift {
                        state.select_range(target);
                    } else {
                        state.select_single(target);
                    }
                    cx.notify();
                },
            ),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(
                move |state: &mut AppState, event: &gpui_kit::MouseDownEvent, _window, cx| {
                    let target = active_item_idx;
                    state.focus_selection_on(target);
                    let path = state
                        .items
                        .get(target)
                        .map(|m| m.primary_path.clone())
                        .unwrap_or_default();
                    state.open_photo_context_menu(
                        f32::from(event.position.x),
                        f32::from(event.position.y),
                        path,
                        cx,
                    );
                },
            ),
        )
        .role(Role::GridCell)
        .aria_label(crate::model::grid_cell_label(
            &file_name,
            is_selected,
            rating,
            flag,
            taxon_name.as_deref(),
            has_adjustments,
        ))
        .aria_selected(is_selected)
        .aria_row_index(cell_row)
        .aria_column_index(cell_col)
        .aria_row_count(row_count)
        .aria_column_count(cols)
        .test_support()
        // ── 0. 顶部堆叠台阶槽（固定 5px：多成员堆叠绘制居中 3px 暗房台阶条，单张透明占位保等高） ──
        .child(
            div()
                .w_full()
                .h(px(STACK_STEP_SLOT_H))
                .flex_shrink_0()
                .px_2p5()
                .flex()
                .items_end()
                .justify_center()
                .when(is_stacked, |slot| {
                    slot.child(
                        div()
                            .w_full()
                            .h(px(3.))
                            .mb(px(1.))
                            .rounded_t(px(2.))
                            .bg(canvas.tile_well)
                            .border_t(BORDER_WIDTH)
                            .border_l(BORDER_WIDTH)
                            .border_r(BORDER_WIDTH)
                            .border_color(step_border),
                    )
                }),
        )
        // ── 1. 校准中性图片舞台（正方形 thumb_edge × thumb_edge，fit_thumbnail 等比居中） ──
        .child(
            div()
                .w_full()
                .h(px(thumb_edge))
                .flex_shrink_0()
                .rounded(px(2.))
                .bg(canvas.tile_well)
                .relative()
                .overflow_hidden()
                // 图片层 / 视频占位 / 加载占位
                .child(if format_str == "OTHER" {
                    v_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .gap_1()
                        .text_color(ink_muted)
                        .child(Icon::new(IconName::Play).size(px(24.)))
                        .child(div().text_xs().font_medium().child("视频"))
                        .into_any_element()
                } else if let Some((thumb_path, dims)) = thumb_resolved {
                    let (fit_w, fit_h) = dims
                        .map(|sz| fit_thumbnail(inner_edge, sz))
                        .unwrap_or((inner_edge, inner_edge));
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(is_rejected, |d| d.opacity(0.48))
                        .child(
                            img(thumb_path)
                                .when_some(state.thumb_image_cache.as_ref(), |el, c| {
                                    el.image_cache(c)
                                })
                                .w(px(fit_w))
                                .h(px(fit_h))
                                .object_fit(gpui_kit::ObjectFit::Contain),
                        )
                        .into_any_element()
                } else {
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(IconName::Image)
                                .size(px(20.))
                                .text_color(ink_muted.opacity(0.42)),
                        )
                        .into_any_element()
                })
                // 非侵入 2px 选中/悬停描边层（不挤压图片等比空间）
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(2.))
                        .border_2()
                        .border_color(ring_color)
                        .hover(move |s| s.border_color(hover_ring)),
                )
                // 左上角：堆叠语义标（JPG+ARW / 连拍 ×N）或非 JPEG 格式标 + 已调 + 空文件
                .when(
                    stack_badge.is_some()
                        || show_single_format_badge
                        || has_adjustments
                        || has_crop
                        || is_empty_source,
                    |this| {
                        this.child(
                            h_flex()
                                .absolute()
                                .top_1p5()
                                .left_1p5()
                                .gap_1()
                                .when_some(stack_badge.clone(), |row, label| {
                                    row.child(
                                        h_flex()
                                            .items_center()
                                            .gap_1()
                                            .px_1p5()
                                            .py(px(1.))
                                            .rounded(px(3.))
                                            .bg(badge_bg)
                                            .border(BORDER_WIDTH)
                                            .border_color(badge_line)
                                            .font_family(mono_font.clone())
                                            .text_xs()
                                            .font_medium()
                                            .text_color(gpui_kit::white())
                                            .child(
                                                Icon::new(IconName::Layers)
                                                    .size(px(12.))
                                                    .text_color(gpui_kit::white()),
                                            )
                                            .child(label),
                                    )
                                })
                                .when(show_single_format_badge, |row| {
                                    row.child(
                                        div()
                                            .px_1p5()
                                            .py(px(1.))
                                            .rounded(px(3.))
                                            .bg(badge_bg)
                                            .border(BORDER_WIDTH)
                                            .border_color(badge_line)
                                            .font_family(mono_font.clone())
                                            .text_xs()
                                            .font_medium()
                                            .text_color(gpui_kit::white())
                                            .child(short_fmt.clone()),
                                    )
                                })
                                .when(has_adjustments, |row| {
                                    row.child(
                                        div()
                                            .px_1p5()
                                            .py(px(1.))
                                            .rounded(px(3.))
                                            .bg(badge_bg)
                                            .border(BORDER_WIDTH)
                                            .border_color(canvas.accent.opacity(0.65))
                                            .text_xs()
                                            .font_medium()
                                            .text_color(canvas.accent)
                                            .child("已调"),
                                    )
                                })
                                .when(has_crop, |row| {
                                    row.child(
                                        div()
                                            .px_1()
                                            .py(px(1.))
                                            .rounded(px(3.))
                                            .bg(badge_bg)
                                            .border(BORDER_WIDTH)
                                            .border_color(canvas.accent.opacity(0.65))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                Icon::new(IconName::Crop)
                                                    .size(px(12.))
                                                    .text_color(canvas.accent),
                                            ),
                                    )
                                })
                                .when(is_empty_source, |row| {
                                    row.child(
                                        div()
                                            .px_1p5()
                                            .py(px(1.))
                                            .rounded(px(3.))
                                            .bg(sem.reject)
                                            .text_xs()
                                            .font_medium()
                                            .text_color(gpui_kit::white())
                                            .child("空文件"),
                                    )
                                }),
                        )
                    },
                )
                // 右上角：旗标语义块（20×20px，仅已标旗显现）
                .when_some(flag, |this, f| {
                    this.child(
                        div()
                            .absolute()
                            .top_1p5()
                            .right_1p5()
                            .w(px(20.))
                            .h(px(20.))
                            .rounded(px(4.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(match f {
                                Flag::Pick => sem.pick,
                                Flag::Reject => sem.reject,
                            })
                            .child(
                                Icon::new(match f {
                                    Flag::Pick => IconName::Check,
                                    Flag::Reject => IconName::X,
                                })
                                .size(px(12.))
                                .text_color(gpui_kit::white()),
                            ),
                    )
                })
                // 左下角：连拍选优 `★ 最优` 徽标（成员条显现时自动抬高，零遮挡）
                .when(is_best, |this| {
                    this.child(
                        h_flex()
                            .absolute()
                            .bottom(px(badge_bottom_px))
                            .left_1p5()
                            .items_center()
                            .gap_1()
                            .px_1p5()
                            .py(px(1.))
                            .rounded(px(3.))
                            .bg(badge_bg)
                            .border(BORDER_WIDTH)
                            .border_color(badge_line)
                            .text_xs()
                            .font_medium()
                            .child(
                                Icon::new(IconName::StarFill)
                                    .size(px(12.))
                                    .text_color(sem.rating),
                            )
                            .child(div().text_color(gpui_kit::white()).child("最优")),
                    )
                })
                // 右下角：多主体数量徽标（>1 主体时显示 ×N，含待复核主体描边切琥珀色）
                .when(subject_count > 1, |this| {
                    this.child(
                        div()
                            .absolute()
                            .bottom(px(badge_bottom_px))
                            .right_1p5()
                            .px_1p5()
                            .py(px(1.))
                            .rounded(px(3.))
                            .bg(badge_bg)
                            .border(BORDER_WIDTH)
                            .border_color(if needs_review {
                                sem.review
                            } else {
                                badge_line.into()
                            })
                            .font_family(mono_font.clone())
                            .text_xs()
                            .font_medium()
                            .text_color(if needs_review {
                                sem.review
                            } else {
                                gpui_kit::white()
                            })
                            .child(format!("×{subject_count}")),
                    )
                })
                // 底部内嵌堆叠成员切换条（仅选中堆叠卡片显现，点击直切格式/连拍帧 + Q/E 提示）
                .when_some(member_strip_data, |this, (chips, qe_hint)| {
                    let accent = canvas.accent;
                    let accent_fg = canvas.accent_fg;
                    let strip_mono = mono_font.clone();
                    let hint_mono = mono_font.clone();
                    this.child(
                        h_flex()
                            .id(("grid-stack-strip", active_item_idx))
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .right_0()
                            .h(px(MEMBER_STRIP_H))
                            .px_1p5()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .bg(gpui_kit::rgba(0x1517_16eb))
                            .border_t(BORDER_WIDTH)
                            .border_color(gpui_kit::rgba(0xffff_ff26))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .items_center()
                                    .gap_1()
                                    .overflow_x_hidden()
                                    .children(chips.into_iter().map(
                                        move |(member_idx, chip_label, tip, is_active_member)| {
                                            div()
                                                .id(("grid-stack-member", member_idx))
                                                .flex_shrink_0()
                                                .h(px(20.))
                                                .px_1p5()
                                                .rounded(px(3.))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .font_family(strip_mono.clone())
                                                .text_xs()
                                                .when(is_active_member, |el| {
                                                    el.bg(accent)
                                                        .text_color(accent_fg)
                                                        .font_semibold()
                                                })
                                                .when(!is_active_member, |el| {
                                                    el.bg(gpui_kit::rgba(0xffff_ff18))
                                                        .text_color(gpui_kit::rgba(0xf0f0_f2e6))
                                                        .hover(|s| {
                                                            s.bg(gpui_kit::rgba(0xffff_ff30))
                                                        })
                                                })
                                                .tooltip(move |window, cx| {
                                                    Tooltip::new(tip.clone()).build(window, cx)
                                                })
                                                .child(chip_label)
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |state, _, _, cx| {
                                                        cx.stop_propagation();
                                                        if let Some(g) = state
                                                            .stack_groups
                                                            .iter_mut()
                                                            .find(|g| {
                                                                g.members.contains(&member_idx)
                                                            })
                                                        {
                                                            g.active = member_idx;
                                                        }
                                                        state.select_single(member_idx);
                                                        cx.notify();
                                                    }),
                                                )
                                        },
                                    )),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(hint_mono)
                                    .text_xs()
                                    .text_color(gpui_kit::rgba(0xffff_ffa0))
                                    .child(qe_hint),
                            ),
                    )
                }),
        )
        // ── 2. 双行标本信息脚（固定 46px，最低 12px，零 `·`） ──
        .child(
            v_flex()
                .w_full()
                .h(px(TILE_FOOTER_H))
                .flex_shrink_0()
                .pt_1p5()
                .px_0p5()
                .justify_between()
                .gap(px(2.))
                .when(state.lights_out == LightsOutMode::Blackout, |el| {
                    el.opacity(if group_selected { 0.88 } else { 0.45 })
                })
                // 第 1 行：色标方点 + 物种中文名（未识别则文件名） | 待复核/未检出或体积
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_1p5()
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w(px(0.))
                                .items_center()
                                .gap_1p5()
                                .when(color_label != ColorLabel::None, |this| {
                                    this.child(
                                        div()
                                            .flex_shrink_0()
                                            .w(px(8.))
                                            .h(px(8.))
                                            .rounded(px(2.))
                                            .bg(match color_label {
                                                ColorLabel::Red => hex_to_hsla(COLOR_LABEL_RED),
                                                ColorLabel::Yellow => {
                                                    hex_to_hsla(COLOR_LABEL_YELLOW)
                                                }
                                                ColorLabel::Green => hex_to_hsla(COLOR_LABEL_GREEN),
                                                ColorLabel::Blue => hex_to_hsla(COLOR_LABEL_BLUE),
                                                ColorLabel::Purple => {
                                                    hex_to_hsla(COLOR_LABEL_PURPLE)
                                                }
                                                ColorLabel::None => {
                                                    gpui_kit::rgba(0x0000_0000).into()
                                                }
                                            }),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .text_size(px(13.))
                                        .line_height(px(18.))
                                        .when(is_selected, |t| t.font_semibold().text_color(ink))
                                        .when(!is_selected, |t| {
                                            t.font_medium().text_color(ink.opacity(0.92))
                                        })
                                        .truncate()
                                        .child(primary_title),
                                ),
                        )
                        .when(needs_review, |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(sem.review)
                                    .child("待复核"),
                            )
                        })
                        .when(!needs_review && is_unrecognized, |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(ink_muted)
                                    .child("未检出"),
                            )
                        })
                        .when(
                            !needs_review && !is_unrecognized && !file_size_str.is_empty(),
                            |row| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family(mono_font.clone())
                                        .text_xs()
                                        .text_color(ink_muted)
                                        .child(file_size_str.clone()),
                                )
                            },
                        ),
                )
                // 第 2 行：光学遥测（焦距 / 快门 或 文件名） | 语义星级
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .truncate()
                                .font_family(mono_font)
                                .text_xs()
                                .text_color(ink_muted)
                                .child(telemetry_line),
                        )
                        .child(render_rating_stars(rating, sem.rating)),
                ),
        )
}

/// 组装卡片次行等宽光学遥测（严禁中点 `·`，改用双空格间距）。
fn build_tile_telemetry(
    meta: Option<&CaptureMeta>,
    has_taxon: bool,
    file_name: &str,
    file_size_str: &str,
) -> String {
    let Some(m) = meta else {
        return String::new();
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some(fl) = m.focal_length.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(fl.to_string());
    }
    if let Some(et) = m.exposure_time.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(et.to_string());
    }
    if !parts.is_empty() {
        return parts.join("  ");
    }
    if has_taxon {
        file_name.to_string()
    } else if !file_size_str.is_empty() {
        format_short_label(m)
    } else {
        String::new()
    }
}

fn render_rating_stars(rating: Rating, star_color: gpui_kit::Hsla) -> impl IntoElement {
    let stars = match rating {
        Rating::None => 0,
        Rating::One => 1,
        Rating::Two => 2,
        Rating::Three => 3,
        Rating::Four => 4,
        Rating::Five => 5,
    };

    if stars == 0 {
        return div().flex_shrink_0().into_any_element();
    }

    h_flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(1.))
        .children((0..stars).map(|_| {
            Icon::new(IconName::StarFill)
                .size(px(12.))
                .text_color(star_color)
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fit_thumbnail_preserves_aspect_ratio_without_overflow() {
        for dims in [(6000, 4000), (4000, 6000), (4000, 4000), (2560, 1080), (1, 1)] {
            let (w, h) = fit_thumbnail(240.0, dims);
            assert!(w <= 240.01 && h <= 240.01, "dims={dims:?} => ({w}, {h})");
            assert!(
                (w - 240.0).abs() < 0.01 || (h - 240.0).abs() < 0.01,
                "at least one edge must fit tightly: dims={dims:?} => ({w}, {h})"
            );
            let want_ratio = dims.0 as f32 / dims.1 as f32;
            let got_ratio = w / h;
            assert!(
                (want_ratio - got_ratio).abs() < 1e-3,
                "aspect ratio drifted: {want_ratio} vs {got_ratio}"
            );
        }
    }
}
