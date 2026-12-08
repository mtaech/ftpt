//! 左栏组件：目录导航与批量操作（Obsidian Slate / Archival Herbarium，0.5px 发丝线，最低 12px，零 `·`，零左彩条）。
//!
//! 适配 `200px` 默认窄左栏（1366×768 断点下内宽 180px）：
//! - 可移动存储卡单行卡片：在线点 + 图标 + `min_w_0 overflow_hidden truncate` 卷名 + 紧凑剩余容量 + `flex_shrink_0` 导入按钮，绝不换行；
//! - 目录行（收藏 / 文件夹 / 最近打开）：名称 `flex_1 min_w_0 overflow_hidden truncate` + 独立 `flex_shrink_0` 行尾操作槽（星标 / 移除），
//!   按钮绝不遮挡目录名且保持 `stop_propagation()` 不误触父行打开。

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{Context, IntoElement, SharedString, TestSupportExt as _, div, prelude::*, px};

use crate::model::filter::has_active_filters;
use crate::state::engine_ops::{
    defer_entity_action, open_import_from, open_removable_source, pick_batch_target_dir, start_scan,
};
use crate::state::{ActiveDialog, AppState};
use crate::theme::{BORDER_WIDTH, semantic_colors};

/// 目录行的类别：决定行尾操作槽挂哪些按钮。
/// - `Plain`（当前目录 / 子目录）：星标（收藏 / 取消收藏）
/// - `Favorite`：星标 = 取消收藏
/// - `Recent`：星标 + × = 从「最近打开」移除（仅动列表，不碰磁盘）
#[derive(Clone, Copy, PartialEq, Eq)]
enum DirRowKind {
    Plain,
    Favorite,
    Recent,
}

/// 目录列表单行：左对齐图标 + 弹性截断目录名 + 独立 `flex_shrink_0` 行尾操作槽。
///
/// 行尾星标 / × 显式调用 `cx.stop_propagation()`，彻底阻止点击事件向父行冒泡触发扫描。
fn render_dir_row(
    id: String,
    dir: PathBuf,
    icon: IconName,
    current: bool,
    kind: DirRowKind,
    favorited: bool,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| dir.to_string_lossy().to_string());
    let full_path = dir.to_string_lossy().to_string();

    let theme = cx.theme();
    let sem = semantic_colors(cx);
    let hover_bg = theme.accent;
    let highlight = theme.selection;
    let primary = theme.primary;
    let foreground = theme.foreground;
    let muted = theme.muted_foreground;
    let radius = theme.radius;
    let transparent = gpui_kit::rgba(0x0000_0000);

    h_flex()
        .id(SharedString::from(id))
        .w_full()
        .h(px(26.))
        .items_center()
        .gap_1p5()
        .px_1p5()
        .rounded(radius)
        .border(BORDER_WIDTH)
        .cursor_pointer()
        .aria_label(SharedString::from(full_path.clone()))
        .tooltip({
            let full = full_path.clone();
            move |window, cx| Tooltip::new(full.clone()).build(window, cx)
        })
        .when(current, |this| {
            this.bg(highlight).border_color(primary.opacity(0.45))
        })
        .when(!current, |this| {
            this.border_color(transparent)
                .hover(move |s| s.bg(hover_bg))
        })
        .child(
            Icon::new(icon)
                .size(px(13.))
                .text_color(if current { primary } else { muted }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .truncate()
                .text_xs()
                .when(current, |this| this.font_medium().text_color(foreground))
                .when(!current, |this| this.text_color(foreground))
                .child(name),
        )
        // 独立固定宽度操作槽：绝不与目录名重叠
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(2.))
                // 收藏星标（所有目录行统一保留 `star-{full_path}` ID 与 test_support）
                .child({
                    let dir_for_star = dir.clone();
                    let star_label = if favorited { "取消收藏" } else { "加入收藏" };
                    let star_color = if favorited {
                        sem.rating
                    } else {
                        muted.opacity(0.65)
                    };
                    div()
                        .id(SharedString::from(format!("star-{full_path}")))
                        .test_support()
                        .flex_shrink_0()
                        .w(px(20.))
                        .h(px(20.))
                        .rounded(px(3.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .aria_label(SharedString::from(star_label))
                        .tooltip(move |window, cx| Tooltip::new(star_label).build(window, cx))
                        .hover(move |s| s.bg(hover_bg))
                        .child(
                            Icon::new(if favorited {
                                IconName::StarFill
                            } else {
                                IconName::Star
                            })
                            .size(px(12.))
                            .text_color(star_color),
                        )
                        .on_click(cx.listener(move |state, _, _, cx| {
                            cx.stop_propagation();
                            state.toggle_favorite_dir(&dir_for_star);
                            cx.notify();
                        }))
                })
                // 「最近打开」专属移除按钮（保留 `recent-remove-{full_path}` ID 与 test_support）
                .when(kind == DirRowKind::Recent, |slot| {
                    let dir_for_remove = dir.clone();
                    slot.child(
                        div()
                            .id(SharedString::from(format!("recent-remove-{full_path}")))
                            .test_support()
                            .flex_shrink_0()
                            .w(px(20.))
                            .h(px(20.))
                            .rounded(px(3.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .aria_label("从「最近打开」移除")
                            .tooltip(|window, cx| {
                                Tooltip::new("从「最近打开」移除").build(window, cx)
                            })
                            .hover(move |s| s.bg(hover_bg))
                            .child(
                                Icon::new(IconName::X)
                                    .size(px(12.))
                                    .text_color(muted.opacity(0.7)),
                            )
                            .on_click(cx.listener(move |state, _, _, cx| {
                                cx.stop_propagation();
                                state.remove_recent_dir(&dir_for_remove);
                                cx.notify();
                            })),
                    )
                }),
        )
        .on_click(cx.listener(move |_state, _event, _window, cx| {
            let dir = dir.clone();
            let entity = cx.entity().clone();
            defer_entity_action(cx, entity, move |entity, cx| {
                let recursive = entity.read(cx).app_config.include_subdirectories;
                start_scan(entity, dir, recursive, cx);
            });
        }))
}

/// 左栏「文件树」来源导航：打开入口 → 存储设备 → 收藏目录 → 文件夹 → 最近打开 → 近重复入口。
pub fn render_file_tree_tab(
    state: &AppState,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let current = state.current_dir.clone();
    let current_is_device = current.as_ref().is_some_and(|c| {
        state
            .removable_drives
            .iter()
            .any(|d| PathBuf::from(&d.path) == *c)
    });
    let subdirs: Vec<PathBuf> = state
        .subdirs
        .iter()
        .filter(|d| current.as_deref() != Some(d.as_path()))
        .cloned()
        .collect();
    let favs = state.favorite_dirs.clone();
    let recents: Vec<PathBuf> = state.recent_dirs.iter().take(5).cloned().collect();

    let border = cx.theme().border;
    let muted = cx.theme().muted_foreground;
    let hover_bg = cx.theme().accent;
    let fg = cx.theme().foreground;
    let radius = cx.theme().radius;

    v_flex()
        .w_full()
        .flex_1()
        .gap_2p5()
        // 顶部紧凑入口：打开文件夹 (Ctrl+O)
        .child(
            Button::new("btn-left-open-folder")
                .secondary()
                .small()
                .w_full()
                .icon(IconName::FolderOpen)
                .label("打开文件夹…")
                .on_click(|_, window, cx| {
                    window.dispatch_action(Box::new(crate::actions::OpenDirectory), cx);
                }),
        )
        // ── 1. 存储设备（单行紧凑卡片，严格适配 200px） ──
        .child(
            crate::theme::section(cx)
                .gap_1()
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(nav_section_title(cx, "存储设备"))
                        .child(
                            div()
                                .id("btn-refresh-devices")
                                .w(px(22.))
                                .h(px(22.))
                                .rounded(radius)
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .tooltip(|window, cx| {
                                    Tooltip::new("刷新可移动设备").build(window, cx)
                                })
                                .child(
                                    Icon::new(IconName::RefreshCw)
                                        .size(px(12.))
                                        .text_color(muted),
                                )
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(
                                        Box::new(crate::actions::RefreshRemovableDrives),
                                        cx,
                                    );
                                }),
                        ),
                )
                .when(state.removable_drives.is_empty(), |this| {
                    this.child(nav_hint(cx, "未检测到存储卡"))
                })
                .children(state.removable_drives.iter().map(|drive| {
                    let is_current = current.as_deref() == Some(Path::new(&drive.path));
                    render_device_row(drive, is_current, cx)
                })),
        )
        // ── 2. 收藏目录 ──
        .child(
            crate::theme::section(cx)
                .gap_0p5()
                .child(nav_section_title(cx, "收藏目录"))
                .when(favs.is_empty(), |this| {
                    this.child(nav_hint(cx, "暂无收藏"))
                })
                .children(favs.into_iter().map(|dir| {
                    let current_row = current.as_deref() == Some(dir.as_path());
                    render_dir_row(
                        format!("fav-{}", dir.to_string_lossy()),
                        dir,
                        IconName::Folder,
                        current_row,
                        DirRowKind::Favorite,
                        true,
                        cx,
                    )
                })),
        )
        // ── 3. 文件夹（当前目录 + 子目录） ──
        .child(
            crate::theme::section(cx)
                .gap_0p5()
                .child(nav_section_title(cx, "文件夹"))
                .when_some(current.clone(), |this, dir| {
                    if current_is_device {
                        this
                    } else {
                        let favorited = state.favorite_dirs.contains(&dir);
                        this.child(render_dir_row(
                            format!("current-dir-{}", dir.to_string_lossy()),
                            dir,
                            IconName::FolderOpen,
                            true,
                            DirRowKind::Plain,
                            favorited,
                            cx,
                        ))
                    }
                })
                .when(subdirs.is_empty(), |this| {
                    this.child(nav_hint(cx, "无子目录"))
                })
                .children(subdirs.into_iter().map(|dir| {
                    let current_row = current.as_deref() == Some(dir.as_path());
                    let favorited = state.favorite_dirs.contains(&dir);
                    render_dir_row(
                        format!("subdir-{}", dir.to_string_lossy()),
                        dir,
                        IconName::Folder,
                        current_row,
                        DirRowKind::Plain,
                        favorited,
                        cx,
                    )
                })),
        )
        // ── 4. 最近打开 ──
        .child(
            crate::theme::section(cx)
                .gap_0p5()
                .child(nav_section_title(cx, "最近打开"))
                .when(recents.is_empty(), |this| {
                    this.child(nav_hint(cx, "无记录"))
                })
                .children(recents.into_iter().map(|dir| {
                    let current_row = current.as_deref() == Some(dir.as_path());
                    let favorited = state.favorite_dirs.contains(&dir);
                    render_dir_row(
                        format!("recent-{}", dir.to_string_lossy()),
                        dir,
                        IconName::Clock,
                        current_row,
                        DirRowKind::Recent,
                        favorited,
                        cx,
                    )
                })),
        )
        // ── 底部固定区（0.5px 顶线）：近重复照片入口 ──
        .child(div().flex_1())
        .child(
            div()
                .w_full()
                .pt_2()
                .border_t(BORDER_WIDTH)
                .border_color(border.opacity(0.7))
                .child(
                    h_flex()
                        .id("btn-find-duplicates")
                        .w_full()
                        .h(px(28.))
                        .items_center()
                        .justify_center()
                        .gap_1p5()
                        .px_2()
                        .rounded(radius)
                        .border(BORDER_WIDTH)
                        .border_color(border)
                        .bg(cx.theme().popover)
                        .cursor_pointer()
                        .text_xs()
                        .text_color(fg)
                        .hover(move |s| s.bg(hover_bg))
                        .child(Icon::new(IconName::Scan).size(px(13.)).text_color(muted))
                        .child("查找近重复照片…")
                        .on_click(cx.listener(|state, _, _, cx| {
                            state.open_duplicates_dialog(cx);
                        })),
                ),
        )
}

/// 分区标题（12px semibold）。
fn nav_section_title(cx: &Context<AppState>, text: &str) -> impl IntoElement + use<> {
    div()
        .px_1p5()
        .py_0p5()
        .text_xs()
        .font_semibold()
        .text_color(cx.theme().muted_foreground)
        .child(text.to_string())
}

/// 空分区提示（12px muted）。
fn nav_hint(cx: &Context<AppState>, text: &str) -> impl IntoElement + use<> {
    div()
        .px_1p5()
        .py_1()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text.to_string())
}

/// 单行可移动存储设备卡片（严格适配 200px 左栏，零换行、零裁切）：
/// `[绿点] [盘图标] [弹性截断卷名] [紧凑剩余容量] [导入]`。
fn render_device_row(
    drive: &photo_engine::removable::DriveInfo,
    current: bool,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let label = drive
        .label
        .clone()
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| {
            Path::new(&drive.path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| drive.path.clone())
        });
    let full_path = drive.path.clone();
    let drive_for_click = PathBuf::from(&drive.path);
    let import_source = drive
        .dcim_path
        .clone()
        .unwrap_or_else(|| PathBuf::from(&drive.path));
    let import_tip = if drive.dcim_path.is_some() {
        format!("从 {}（DCIM）导入照片", label)
    } else {
        format!("从 {} 导入照片", label)
    };
    let row_tip = format_device_tooltip(drive, &label);
    let cap_short = drive.available_bytes.and_then(format_compact_capacity);

    let theme = cx.theme();
    let sem = semantic_colors(cx);
    let hover_bg = theme.accent;
    let highlight = theme.selection;
    let primary = theme.primary;
    let popover = theme.popover;
    let tab_bar = theme.tab_bar;
    let border = theme.border;
    let foreground = theme.foreground;
    let muted = theme.muted_foreground;
    let radius = theme.radius;
    let mono = theme.mono_font_family.clone();

    h_flex()
        .id(SharedString::from(format!("device-{full_path}")))
        .w_full()
        .h(px(28.))
        .items_center()
        .gap_1()
        .px_1p5()
        .rounded(radius)
        .border(BORDER_WIDTH)
        .cursor_pointer()
        .aria_label(SharedString::from(full_path.clone()))
        .tooltip(move |window, cx| Tooltip::new(row_tip.clone()).build(window, cx))
        .when(current, |this| {
            this.bg(highlight).border_color(primary.opacity(0.45))
        })
        .when(!current, |this| {
            this.bg(popover)
                .border_color(border)
                .hover(move |s| s.bg(hover_bg))
        })
        // 在线圆点（只读卡用琥珀色，普通可移动卡用绿色）
        .child(
            div()
                .flex_shrink_0()
                .w(px(6.))
                .h(px(6.))
                .rounded_full()
                .bg(if drive.is_read_only {
                    sem.removable_amber
                } else {
                    sem.pick
                }),
        )
        .child(
            Icon::new(IconName::HardDrive)
                .size(px(13.))
                .text_color(if current { primary } else { muted }),
        )
        // 卷名：弹性截断，确保 200px 宽零换行
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .truncate()
                .text_xs()
                .when(current, |t| t.font_medium().text_color(foreground))
                .when(!current, |t| t.text_color(foreground))
                .child(label),
        )
        // 紧凑可用容量（如 248G）
        .when_some(cap_short, |row, cap| {
            row.child(
                div()
                    .flex_shrink_0()
                    .font_family(mono)
                    .text_xs()
                    .text_color(muted)
                    .child(cap),
            )
        })
        // 行尾固定「导入」快捷按钮（stop_propagation 避免触发父行浏览）
        .child(
            div()
                .id(SharedString::from(format!("device-import-{full_path}")))
                .test_support()
                .flex_shrink_0()
                .h(px(20.))
                .px_1p5()
                .rounded(px(3.))
                .border(BORDER_WIDTH)
                .border_color(border)
                .bg(tab_bar)
                .flex()
                .items_center()
                .cursor_pointer()
                .text_xs()
                .text_color(foreground)
                .aria_label(SharedString::from(import_tip.clone()))
                .tooltip(move |window, cx| Tooltip::new(import_tip.clone()).build(window, cx))
                .hover(move |s| s.bg(hover_bg).border_color(primary.opacity(0.5)))
                .child("导入")
                .on_click(cx.listener(move |_state, _, window, cx| {
                    cx.stop_propagation();
                    let entity = cx.entity().clone();
                    let src = import_source.clone();
                    window.defer(cx, move |window, cx| {
                        open_import_from(entity, Some(src), None, window, cx);
                    });
                })),
        )
        .on_click(cx.listener(move |_state, _, _, cx| {
            let drive = drive_for_click.clone();
            let entity = cx.entity().clone();
            defer_entity_action(cx, entity, move |entity, cx| {
                open_removable_source(entity, drive, cx);
            });
        }))
}

pub fn render_batch_ops_tab(
    state: &AppState,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let has_filter = has_active_filters(&state.criteria);
    let unlocked = has_filter || state.batch_ignore_filter;
    let total_count = state.items.len();
    let target_count = state.display_order.len();

    let theme = cx.theme();
    let sem = semantic_colors(cx);
    let radius = theme.radius;
    let popover = theme.popover;
    let border = theme.border;
    let muted = theme.muted_foreground;
    let primary = theme.primary;

    v_flex()
        .w_full()
        .flex_1()
        .gap_2p5()
        // 筛选安全门控提示（0.5px 边框，零左彩条）
        .when(!has_filter && !state.batch_ignore_filter, |this| {
            this.child(
                v_flex()
                    .p_2p5()
                    .rounded(radius)
                    .bg(popover)
                    .border(BORDER_WIDTH)
                    .border_color(sem.review.opacity(0.45))
                    .gap_1p5()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(IconName::TriangleAlert)
                                    .size(px(14.))
                                    .text_color(sem.review),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(sem.review)
                                    .child("先设置筛选再批量处理"),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("无筛选时批量动作锁定，防止误操作全目录。"),
                    )
                    .child(
                        Button::new("btn-batch-unlock")
                            .secondary()
                            .small()
                            .w_full()
                            .label(format!("允许作用全目录 ({total_count} 项)"))
                            .on_click(cx.listener(|state, _, _, cx| {
                                state.batch_ignore_filter = true;
                                cx.notify();
                            })),
                    ),
            )
        })
        // 已显式解锁：清晰风险提示 + 一键恢复保护
        .when(!has_filter && state.batch_ignore_filter, |this| {
            this.child(
                v_flex()
                    .p_2p5()
                    .rounded(radius)
                    .bg(sem.reject.opacity(0.12))
                    .border(BORDER_WIDTH)
                    .border_color(sem.reject.opacity(0.45))
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .text_color(sem.reject)
                            .child(format!("已解除筛选保护：将作用全目录 {total_count} 项")),
                    )
                    .child(
                        Button::new("btn-batch-relock")
                            .ghost()
                            .small()
                            .w_full()
                            .label("恢复筛选保护")
                            .on_click(cx.listener(|state, _, _, cx| {
                                state.batch_ignore_filter = false;
                                cx.notify();
                            })),
                    ),
            )
        })
        .when(has_filter, |this| {
            this.child(
                div()
                    .w_full()
                    .p_2()
                    .rounded(radius)
                    .bg(theme.selection)
                    .border(BORDER_WIDTH)
                    .border_color(primary.opacity(0.4))
                    .text_xs()
                    .font_medium()
                    .text_color(primary)
                    .child(format!("作用于当前筛选的 {target_count} 项")),
            )
        })
        // 最近一次批量操作结果
        .when_some(state.batch_result.clone(), |this, msg| {
            this.child(
                div()
                    .w_full()
                    .p_2()
                    .rounded(radius)
                    .bg(popover)
                    .border(BORDER_WIDTH)
                    .border_color(border)
                    .text_xs()
                    .text_color(muted)
                    .child(msg),
            )
        })
        // 批量操作按钮区
        .child(
            crate::theme::section(cx)
                .gap_1p5()
                .child(
                    Button::new("btn-batch-copy")
                        .secondary()
                        .small()
                        .w_full()
                        .disabled(!unlocked)
                        .icon(IconName::Copy)
                        .label(format!("复制到目录 ({target_count})…"))
                        .on_click(cx.listener(|_state, _, window, cx| {
                            pick_batch_target_dir(photo_domain::BatchOpType::Copy, window, cx);
                        })),
                )
                .child(
                    Button::new("btn-batch-move")
                        .secondary()
                        .small()
                        .w_full()
                        .disabled(!unlocked)
                        .icon(IconName::FolderOpen)
                        .label(format!("移动到目录 ({target_count})…"))
                        .on_click(cx.listener(|_state, _, window, cx| {
                            pick_batch_target_dir(photo_domain::BatchOpType::Move, window, cx);
                        })),
                )
                .child(
                    Button::new("btn-batch-delete")
                        .danger()
                        .small()
                        .w_full()
                        .disabled(!unlocked)
                        .icon(IconName::Trash)
                        .label(format!("移至回收站 ({target_count})…"))
                        .on_click(cx.listener(|state, _, _, cx| {
                            state.try_open_dialog(ActiveDialog::BatchConfirm(
                                photo_domain::BatchOpType::Delete,
                            ));
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("btn-batch-rename")
                        .secondary()
                        .small()
                        .w_full()
                        .disabled(!unlocked)
                        .icon(IconName::FileText)
                        .label(format!("批量重命名 ({target_count})…"))
                        .on_click(cx.listener(|state, _, window, cx| {
                            state.open_rename_dialog(window, cx);
                        })),
                )
                .child(
                    Button::new("btn-batch-export")
                        .secondary()
                        .small()
                        .w_full()
                        .icon(IconName::ExternalLink)
                        .label("导出…")
                        .disabled(state.items.is_empty() || state.is_exporting)
                        .on_click(cx.listener(|state, _, window, cx| {
                            state.open_export_dialog(window, cx);
                        })),
                ),
        )
}

/// 200px 窄左栏专用极简容量格式（如 `248G` / `1.2T` / `512M`），严禁换行。
fn format_compact_capacity(bytes: u64) -> Option<String> {
    if bytes == 0 {
        return None;
    }
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;
    let b = bytes as f64;
    if b >= TB {
        Some(format!("{:.1}T", b / TB))
    } else if b >= GB {
        let g = b / GB;
        if g >= 100.0 {
            Some(format!("{:.0}G", g))
        } else {
            Some(format!("{:.1}G", g))
        }
    } else if b >= MB {
        Some(format!("{:.0}M", b / MB))
    } else {
        Some("<1M".to_string())
    }
}

/// 设备行悬停完整说明（空格与斜杠分隔，零中点 `·`）。
fn format_device_tooltip(drive: &photo_engine::removable::DriveInfo, label: &str) -> String {
    let mut parts = vec![format!("{label} ({})", drive.path)];
    if drive.is_read_only {
        parts.push("只读".to_string());
    }
    if let Some(avail) = drive.available_bytes.and_then(format_compact_capacity) {
        if let Some(total) = drive.total_bytes.and_then(format_compact_capacity) {
            parts.push(format!("可用 {avail} / 共 {total}"));
        } else {
            parts.push(format!("可用 {avail}"));
        }
    }
    parts.join("  ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use photo_engine::removable::DriveInfo;

    #[test]
    fn test_compact_capacity_and_device_tooltip() {
        assert_eq!(format_compact_capacity(0), None);
        assert_eq!(
            format_compact_capacity(248 * 1024 * 1024 * 1024),
            Some("248G".to_string())
        );
        assert_eq!(
            format_compact_capacity(32 * 1024 * 1024 * 1024),
            Some("32.0G".to_string())
        );
        assert_eq!(
            format_compact_capacity(2 * 1024 * 1024 * 1024 * 1024),
            Some("2.0T".to_string())
        );

        let drive = DriveInfo {
            path: "/run/media/user/SONY_CFX_A".to_string(),
            label: Some("SONY_CFX_A".to_string()),
            is_read_only: true,
            available_bytes: Some(248 * 1024 * 1024 * 1024),
            total_bytes: Some(512 * 1024 * 1024 * 1024),
            ..DriveInfo::default()
        };
        let tip = format_device_tooltip(&drive, "SONY_CFX_A");
        assert!(tip.contains("SONY_CFX_A"));
        assert!(tip.contains("只读"));
        assert!(tip.contains("可用 248G / 共 512G"));
        assert!(!tip.contains('·'));
    }
}
