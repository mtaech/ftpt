//! 照片网格视图组件（对应 §4.8 与 §9.5）。
//!
//! - 空态：图标 + 「从照片开始。」引导页（含最近浏览），不带来源栏
//! - 网格虚拟化：按行渲染，每行 `grid_columns`（2–5）个 cell
//! - Cell：缩略图、格式徽标、旗标角标、连拍/选优徽标、堆叠成员带、58px 信息区、3px 色标底条
//! - 选中态：2px 墨框 + 反相页脚条（黑底白字），不依赖照片明暗（§6.8）
//! - 无缩略图（视频等非图片格式 / 缓存未命中）：主题色占位 + 胶片图标，不显示破图

use std::path::PathBuf;

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    rating::Rating as ComponentRating,
    tag::Tag,
    v_flex,
};
use gpui_kit::base::ElementExt as _;
use gpui_kit::component::dock::DockPlacement;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarHandle as _};
use gpui_kit::{
    AnyElement, Context, IntoElement, MouseButton, Role, SharedString, TestSupportExt as _,
    Window, div, img, prelude::*, px, uniform_list,
};
use photo_domain::{ColorLabel, Flag, Rating};

use crate::actions::OpenDirectory;
use crate::state::engine_ops::{defer_entity_action, start_scan};
use crate::state::{AppState, ViewMode};
use crate::theme::{
    COLOR_LABEL_BLUE, COLOR_LABEL_GREEN, COLOR_LABEL_PURPLE, COLOR_LABEL_RED, COLOR_LABEL_YELLOW,
    hex_to_hsla,
};

pub fn render_photo_grid(
    state: &AppState,
    window: &mut Window,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    // ── 1. 空态：尚未打开目录 ──
    // 没有可导航的位置，来源栏不出现（对齐原型 C 空态：中部只有引导）。
    if state.current_dir.is_none() {
        return render_empty_state(state, cx).into_any_element();
    }

    let body: AnyElement = if state.stack_groups.is_empty() {
        render_no_match_state(cx).into_any_element()
    } else {
        render_grid_body(state, window, cx).into_any_element()
    };

    // 来源栏由中央面板（dock_panels）在筛选栏之前统一渲染（方案 C：先回答「我在哪、
    // 看什么范围」，再回答「筛选什么」）。这里不再画来源栏，否则会出现两条。
    v_flex()
        .size_full()
        .bg(cx.theme().background)
        // flex_1 + min_h(0) 把剩余高度交给网格；overflow_hidden 防止内容顶出停靠区
        .child(div().flex_1().min_h(px(0.)).overflow_hidden().child(body))
        .into_any_element()
}

/// 网格主体（原 render_photo_grid 在空态 / 无匹配判定之后的部分）。
fn render_grid_body(
    state: &AppState,
    window: &mut Window,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    // ── 3. 网格按行渲染 ──
    let cols = state.grid_columns.clamp(2, 5) as usize;
    let total_groups = state.stack_groups.len();
    let row_count = (total_groups + cols - 1) / cols;

    // 缩略图区边长 = cell 的实际宽度（正方形，§9.5「object-cover 正方裁切」）。
    // 必须给确定像素高度——uniform_list 假定每行等高，让高度反过来跟宽度联动
    // （aspect-ratio）会被它测量歪，行内容直接被裁掉。
    // 宽度优先用**列表自己的视口宽度**（与滚动条同源、就是 cell 摊开的那个宽度）；
    // 拿不到时退回「容器实测宽 − 内边距」，再退到按窗口估算。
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

    // 滚动条：GPUI 的溢出滚动容器只负责滚、不负责画——必须把 uniform_list 绑到
    // AppState 的句柄上（跨帧保留滚动位置），再把 Scrollbar 叠在同一个视口里。
    let scroll_handle = state.grid_scroll.clone();

    div()
        .id("photo-grid-viewport")
        .w_full()
        .h_full()
        // 观片背景（设置 → 观片背景）：默认跟随当前明暗主题，也可切四档固定暗房灰阶
        .bg(crate::theme::viewing_background_color(
            state.app_config.viewing_background,
            cx,
        ))
        .p(px(12.))
        // 实测容器宽度回填 AppState（post-layout）；只有变化才 notify，避免自激重绘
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
            // 无障碍（§13.4「网格无表格语义」）：网格 = Grid 容器（带行列数），
            // 行 = Row，格子 = GridCell（带行列下标 + 名称 + 选中态）。
            // 读屏软件靠 role + aria_label 才能念出「第几行第几列、哪张、选没选中」。
            // `.test_support()` 是 gpui-base 的观察点（未启用 test-support 时原样返回），
            // `a11y_smoke` 用它把 role / label / selected 读回来做断言。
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
                                                this.children((0..filler_count).map(|_| div().flex_1()))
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

/// 空态：还没打开任何目录（对齐原型 C）。
///
/// 文案刻意把两件事分开：打开 / 浏览是默认动作，复制到电脑是「需要保存时」再做的事，
/// 底部再补一句「默认不搬动照片」，回应「会不会建库 / 动原文件」的顾虑。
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
                    this.child(div().w_full().border_t_1().border_color(border))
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

/// 「继续上次浏览」的一行：路径末几段 + 已连接 / 本机标签，点击进入。
fn render_recent_row(
    dir: PathBuf,
    removable: bool,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let display = display_path(&dir);
    let full = dir.to_string_lossy().to_string();
    let hover_bg = cx.theme().accent;
    let muted = cx.theme().muted_foreground;
    let foreground = cx.theme().foreground;
    h_flex()
        .id(SharedString::from(format!("empty-recent-{full}")))
        .w_full()
        .items_center()
        .gap_3()
        .px_2()
        .py_1p5()
        .rounded(cx.theme().radius)
        .cursor_pointer()
        .aria_label(SharedString::from(full.clone()))
        .tooltip({
            let full = full.clone();
            move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(full.clone()).build(window, cx)
            }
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
            Tag::success().small().child("已连接")
        } else {
            Tag::secondary().small().child("本机")
        })
        .on_click(cx.listener(move |_state, _, _, cx| {
            let dir = dir.clone();
            let entity = cx.entity().clone();
            defer_entity_action(cx, entity, move |entity, cx| {
                // 与左栏目录行同一口径：新目录是否递归由配置默认值决定（空目录由 start_scan 自愈）
                let recursive = entity.read(cx).app_config.include_subdirectories;
                start_scan(entity, dir, recursive, cx);
            });
        }))
}

/// 取路径末 3 段做短标签：完整路径在窄容器里会被截成省略号。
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

fn render_no_match_state(cx: &Context<AppState>) -> impl IntoElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .bg(cx.theme().background)
        .child(
            v_flex()
                .items_center()
                .justify_center()
                .px_8()
                .py_6()
                .gap_2()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().popover)
                .child(
                    Icon::new(IconName::ChevronsUpDown)
                        .size(px(22.))
                        .text_color(cx.theme().muted_foreground),
                )
                .child(
                    div()
                        .font_semibold()
                        .text_sm()
                        .text_color(cx.theme().foreground)
                        .child("没有找到匹配筛选条件的照片"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("请在上方筛选栏调整或重置筛选条件"),
                ),
        )
}

/// cell 内图片区边长（正方形）=（内容宽 − 列间距）/ 列数。
fn thumb_edge_for(content_w: f32, cols: usize) -> f32 {
    let gaps = 12.0 * (cols.saturating_sub(1)) as f32; // 行内 h_flex gap(px(12.))
    ((content_w - gaps) / cols as f32).max(1.0)
}

/// 首帧兜底：按「窗口宽 − 左活动栏 − 停靠区」估算网格容器宽度
fn estimate_grid_width(state: &AppState, window: &mut Window, cx: &mut Context<AppState>) -> f32 {
    let mut avail = f32::from(window.viewport_size().width) - 40.0; // 左活动栏 40px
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
    group: &crate::model::stacks::StackGroup,
    group_idx: usize,
    thumb_edge: f32,
    cols: usize,
    row_count: usize,
    cx: &Context<AppState>,
) -> impl IntoElement {
    let active_item_idx = group.active;
    // 表格语义里的行列下标（0 基）：uniform_list 按行喂数据，格子位置由组序号推出
    let cell_row = group_idx / cols.max(1);
    let cell_col = group_idx % cols.max(1);
    let meta = state.items.get(active_item_idx);

    let is_selected = state.selected_indices.contains(&active_item_idx);
    let canvas = crate::theme::viewing_canvas_style(state.app_config.viewing_background, cx);
    let (ink, ink_muted) = (canvas.ink, canvas.ink_muted);

    // 显示用文件名：base_name（无扩展名）+ 主路径真实扩展名（domain::display_name）
    let file_name = meta
        .map(|m| m.display_name())
        .unwrap_or_else(|| "IMG".to_string());
    let file_size_str = meta
        .and_then(|m| m.file_size)
        .map(|s| format!("{:.1}M", s as f64 / 1_048_576.0))
        .unwrap_or_default();
    let format_str = meta.map(|m| m.primary_format.clone()).unwrap_or_default();
    let badge_str = if format_str == "OTHER" {
        meta.and_then(|m| {
            std::path::Path::new(&m.primary_path)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_uppercase())
        })
        .unwrap_or_else(|| "OTHER".to_string())
    } else {
        format_str.clone()
    };
    let show_format_badge = !matches!(badge_str.as_str(), "JPG" | "JPEG" | "");
    let rating = meta.map(|m| m.rating).unwrap_or(Rating::None);
    let color_label = meta.map(|m| m.color_label).unwrap_or(ColorLabel::None);
    let flag = meta.and_then(|m| m.flag);
    let taxon_name = meta.and_then(|m| m.taxon_name.clone());
    let is_best = meta.is_some_and(|m| state.best_frame_paths.contains(&m.primary_path));

    let thumb_path = meta.and_then(|m| state.image_manager.ready_thumb_for_meta(m));

    let thumb_border = if is_selected {
        canvas.accent
    } else {
        gpui_kit::rgba(0x0000_0000).into()
    };
    let hover_border = if is_selected {
        canvas.accent
    } else {
        canvas.hover_border
    };

    v_flex()
        .id(("grid-cell", active_item_idx))
        .flex_1()
        .min_w(px(0.))
        .cursor_pointer()
        .tooltip({
            let full = file_name.clone();
            move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(full.clone()).build(window, cx)
            }
        })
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
            meta.map_or(false, |m| m.has_adjustments),
        ))
        .aria_selected(is_selected)
        .aria_row_index(cell_row)
        .aria_column_index(cell_col)
        .aria_row_count(row_count)
        .aria_column_count(cols)
        .test_support()
        // ── 1. 无框片格图片区（2px 微圆角 + 2px 选中框） ──
        .child(
            div()
                .w_full()
                .h(px(thumb_edge))
                .flex_shrink_0()
                .rounded(px(2.))
                .border_2()
                .border_color(thumb_border)
                .hover(move |s| s.border_color(hover_border))
                .bg(canvas.tile_well)
                .relative()
                .overflow_hidden()
                .when_some(thumb_path, |this, path| {
                    this.child(
                        img(path)
                            .when_some(state.thumb_image_cache.as_ref(), |el, c| el.image_cache(c))
                            .size_full()
                            .object_fit(gpui_kit::ObjectFit::Cover),
                    )
                })
                .when(meta.is_some(), |this| {
                    this
                        // 左上角：非 JPEG 格式标 / 已调整 / 空文件
                        .when(
                            show_format_badge
                                || meta.map_or(false, |m| m.has_adjustments)
                                || meta.is_some_and(|m| m.is_empty_source()),
                            |this| {
                                this.child(
                                    h_flex()
                                        .absolute()
                                        .top_1p5()
                                        .left_1p5()
                                        .gap_1()
                                        .when(show_format_badge, |this| {
                                            this.child(
                                                div()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded(px(2.))
                                                    .bg(gpui_kit::rgba(0x0d0d_0fc0))
                                                    .text_xs()
                                                    .font_medium()
                                                    .text_color(gpui_kit::white())
                                                    .child(badge_str.clone()),
                                            )
                                        })
                                        .when(meta.map_or(false, |m| m.has_adjustments), |this| {
                                            this.child(
                                                div()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded(px(2.))
                                                    .bg(cx.theme().primary)
                                                    .text_xs()
                                                    .font_medium()
                                                    .text_color(cx.theme().primary_foreground)
                                                    .child("已调整"),
                                            )
                                        })
                                        .when(meta.is_some_and(|m| m.is_empty_source()), |this| {
                                            this.child(
                                                div()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded(px(2.))
                                                    .bg(crate::theme::hex_to_hsla(
                                                        crate::theme::COLOR_REJECT,
                                                    ))
                                                    .text_xs()
                                                    .font_medium()
                                                    .text_color(gpui_kit::white())
                                                    .child("空文件"),
                                            )
                                        }),
                                )
                            },
                        )
                        // 居中：非图片格式（视频）
                        .when(format_str == "OTHER", |this| {
                            this.child(
                                v_flex()
                                    .absolute()
                                    .inset_0()
                                    .items_center()
                                    .justify_center()
                                    .gap_1()
                                    .text_color(ink_muted)
                                    .child(Icon::new(IconName::Play).size(px(24.)))
                                    .child(div().text_xs().font_medium().child("视频")),
                            )
                        })
                        // 右上角：旗标角标（极简小方标）
                        .when_some(flag, |this, f| {
                            this.child(
                                div()
                                    .absolute()
                                    .top_1p5()
                                    .right_1p5()
                                    .w(px(18.))
                                    .h(px(18.))
                                    .rounded(px(2.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .bg(crate::theme::hex_to_hsla(match f {
                                        Flag::Pick => crate::theme::COLOR_PICK,
                                        Flag::Reject => crate::theme::COLOR_REJECT,
                                    }))
                                    .child(
                                        Icon::new(match f {
                                            Flag::Pick => IconName::Check,
                                            Flag::Reject => IconName::Close,
                                        })
                                        .size(px(11.))
                                        .text_color(gpui_kit::white()),
                                    ),
                            )
                        })
                        // 右下角：多主体数量徽标（>1 主体时显示 ×N）
                        .when(meta.map_or(false, |m| m.subjects.len() > 1), |this| {
                            this.child(
                                div()
                                    .absolute()
                                    .bottom_1p5()
                                    .right_1p5()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(px(2.))
                                    .bg(gpui_kit::rgba(0x0d0d_0fc0))
                                    .text_xs()
                                    .font_medium()
                                    .text_color(gpui_kit::white())
                                    .child(format!("×{}", meta.map_or(0, |m| m.subjects.len()))),
                            )
                        })
                        // 左下角：连拍选优徽标
                        .when(is_best, |this| {
                            this.child(
                                div()
                                    .absolute()
                                    .bottom_1p5()
                                    .left_1p5()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(px(2.))
                                    .bg(gpui_kit::rgba(0x0d0d_0fc0))
                                    .text_xs()
                                    .font_medium()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1()
                                            .child(
                                                Icon::new(IconName::Star).size(px(11.)).text_color(
                                                    crate::theme::hex_to_hsla(
                                                        crate::theme::COLOR_RATING,
                                                    ),
                                                ),
                                            )
                                            .child(div().text_color(gpui_kit::white()).child("最优")),
                                    ),
                            )
                        })
                }),
        )
        // ── 2. 透明轻信息区（44px） ──
        .child(
            v_flex()
                .w_full()
                .h(px(44.))
                .flex_shrink_0()
                .pt_1p5()
                .px_0p5()
                .justify_between()
                .gap_0p5()
                // 第 1 行：文件名 + 色标方点 + 文件大小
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
                                        .text_xs()
                                        .when(is_selected, |t| t.font_semibold().text_color(ink))
                                        .when(!is_selected, |t| t.text_color(ink.opacity(0.9)))
                                        .truncate()
                                        .child(file_name.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .text_color(ink_muted)
                                .child(file_size_str),
                        ),
                )
                // 第 2 行：星级评分 + 物种名称
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .child(render_rating_stars(active_item_idx, rating))
                        .child(
                            div()
                                .text_xs()
                                .truncate()
                                .text_color(if is_selected { ink } else { ink_muted })
                                .child(taxon_name.unwrap_or_default()),
                        ),
                ),
        )
}

fn render_rating_stars(idx: usize, rating: Rating) -> impl IntoElement {
    let stars = match rating {
        Rating::None => 0,
        Rating::One => 1,
        Rating::Two => 2,
        Rating::Three => 3,
        Rating::Four => 4,
        Rating::Five => 5,
    };

    if stars == 0 {
        return div().into_any_element();
    }

    ComponentRating::new(format!("grid-star-{idx}"))
        .value(stars)
        .max(5)
        .disabled(true)
        .small()
        .into_any_element()
}
