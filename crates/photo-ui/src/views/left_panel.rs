//! 左栏组件：文件树与批量操作（对应 §9.3 与 §10.4）。

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as SharedIconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    v_flex,
};
use gpui_kit::{Context, IntoElement, SharedString, TestSupportExt as _, div, prelude::*, px};

use crate::model::filter::has_active_filters;
use crate::state::engine_ops::{
    defer_entity_action, open_import_from, open_removable_source, pick_batch_target_dir, start_scan,
};
use crate::state::{ActiveDialog, AppState};

/// 目录行的类别：决定行尾挂哪些操作。
/// - `Plain`（子目录）：只有星标（收藏 / 取消收藏）
/// - `Favorite`：星标 = 取消收藏
/// - `Recent`：星标 = 收藏 / 取消收藏，另有 × = 从「最近打开」移除（只动列表，不碰磁盘）
#[derive(Clone, Copy, PartialEq, Eq)]
enum DirRowKind {
    Plain,
    Favorite,
    Recent,
}

/// 目录列表里的一行（子目录 / 收藏 / 最近打开共用）。
///
/// 刻意不用 Button 铺满整行：gpui-component 的 Button 内容默认**居中**，
/// 名字长短不一（"鸟" vs "2026-09-06"）时看起来就像缩进错乱的树。
/// 这里左对齐 + 统一图标槽 + hover 底色 + 当前目录高亮。
///
/// **行尾操作（星标 / ×）必须自己 `cx.stop_propagation()`**：GPUI 的点击在 **bubble 阶段**
/// 逐层向上派发（子元素先收到），只把行尾做成子元素**并不能**挡住父行——父行的 `on_click`
/// 照样会触发。2026-09-25 用户报「最近打开点击删除直接切换到这个目录了」就是这个：
/// 点 × 想只移除记录，结果连父行的「打开这个目录」一起跑了。`stop_propagation()` 是官方
/// 的掐断方式（见 gpui-pre `App::stop_propagation` 与 mouse listener 派发循环）。
fn render_dir_row(
    id: String,
    dir: PathBuf,
    icon: SharedIconName,
    show_parent: bool,
    current: bool,
    kind: DirRowKind,
    favorited: bool,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| dir.to_string_lossy().to_string());
    let parent_name = dir
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let full_path = dir.to_string_lossy().to_string();

    let hover_bg = cx.theme().accent;
    let highlight = cx.theme().selection;
    let foreground = cx.theme().foreground;
    let muted = cx.theme().muted_foreground;
    let accent = cx.theme().primary;
    let radius = cx.theme().radius;

    h_flex()
        .id(SharedString::from(id))
        .w_full()
        .items_center()
        .gap_2()
        .px_2()
        .py_1()
        .rounded(radius)
        .cursor_pointer()
        .aria_label(SharedString::from(full_path.clone()))
        .tooltip({
            let full = full_path.clone();
            move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(full.clone()).build(window, cx)
            }
        })
        .when(current, |this| this.bg(highlight))
        .when(!current, |this| this.hover(move |s| s.bg(hover_bg)))
        .child(
            Icon::new(icon)
                .size(px(14.))
                .text_color(if current { foreground } else { muted }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_xs()
                .when(current, |this| this.font_medium().text_color(foreground))
                .when(!current, |this| this.text_color(foreground))
                .child(name),
        )
        .when(show_parent && !parent_name.is_empty(), |this| {
            this.child(
                div()
                    .flex_shrink_0()
                    .max_w(px(48.))
                    .truncate()
                    .text_xs()
                    .text_color(muted)
                    .child(parent_name),
            )
        })
        // 收藏星标（所有目录行都有）：点一下切换收藏状态并落盘
        .child({
            let dir_for_star = dir.clone();
            let star_label = if favorited { "取消收藏" } else { "加入收藏" };
            div()
                .id(SharedString::from(format!("star-{full_path}")))
                .test_support()
                .flex_shrink_0()
                .p_0p5()
                .rounded(radius)
                .cursor_pointer()
                .aria_label(SharedString::from(star_label))
                .hover(move |s| s.bg(hover_bg))
                .child(
                    Icon::new(if favorited {
                        SharedIconName::StarFill
                    } else {
                        SharedIconName::StarOff
                    })
                    .size(px(13.))
                    .text_color(if favorited { accent } else { muted }),
                )
                .on_click(cx.listener(move |state, _, _, cx| {
                    cx.stop_propagation();
                    state.toggle_favorite_dir(&dir_for_star);
                    cx.notify();
                }))
        })
        // 「最近打开」才有：从列表移除（不动磁盘）
        .when(kind == DirRowKind::Recent, |this| {
            let dir_for_remove = dir.clone();
            this.child(
                div()
                    .id(SharedString::from(format!("recent-remove-{full_path}")))
                    .test_support()
                    .flex_shrink_0()
                    .p_0p5()
                    .rounded(radius)
                    .cursor_pointer()
                    .aria_label("从「最近打开」移除")
                    .hover(move |s| s.bg(hover_bg))
                    .child(
                        Icon::new(SharedIconName::Close)
                            .size(px(12.))
                            .text_color(muted),
                    )
                    .on_click(cx.listener(move |state, _, _, cx| {
                        cx.stop_propagation();
                        state.remove_recent_dir(&dir_for_remove);
                        cx.notify();
                    })),
            )
        })
        .on_click(cx.listener(move |_state, _event, _window, cx| {
            // 点击时 AppState 正被租借，不能同步 update；排到 effect 之后
            let dir = dir.clone();
            let entity = cx.entity().clone();
            defer_entity_action(cx, entity, move |entity, cx| {
                // 与 F5 / 打开目录同一口径：是否递归由配置决定
                let recursive = entity.read(cx).app_config.include_subdirectories;
                start_scan(entity, dir, recursive, cx);
            });
        }))
}

/// 左栏「来源」导航（方案 C 左侧）。
///
/// 自上而下：打开入口 → 设备 → 当前目录卡片 → 收藏 → 文件夹 → 最近 → 近重复入口。
/// 目录行的点击口径沿用旧版：是否递归由 AppConfig.include_subdirectories（打开新目录时的
/// 默认值）决定，start_scan 会把实际用的模式记进 state.scan_recursive。
pub fn render_file_tree_tab(
    state: &AppState,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    // 设备列表由 app 启动时统一刷新一次（AppState::build 里 defer 调
    // engine_ops::refresh_removable_drives）；这里不再用进程内 Once 兜底。
    let current = state.current_dir.clone();
    // 设备行与「文件夹」区都可能展示当前目录：挂载点就是当前目录时只画设备行，
    // 否则同一个路径会在左栏出现两遍（硬性要求：当前目录行不要重复出现）。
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

    v_flex()
        .w_full()
        .flex_1()
        .gap_2p5()
        // 打开文件夹：来源导航唯一的入口
        .child(
            Button::new("btn-left-open-folder")
                .small()
                .w_full()
                .icon(IconName::FolderOpen)
                .label("打开…")
                .on_click(|_, window, cx| {
                    window.dispatch_action(Box::new(crate::actions::OpenDirectory), cx);
                }),
        )
        // ── 设备 ──
        .child(
            crate::theme::section(cx)
                .gap_1()
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(nav_section_title(cx, "设备"))
                        .child(
                            Button::new("btn-refresh-devices")
                                .ghost()
                                .xsmall()
                                .icon(SharedIconName::RefreshCw)
                                .tooltip("刷新可移动设备")
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(
                                        Box::new(crate::actions::RefreshRemovableDrives),
                                        cx,
                                    );
                                }),
                        ),
                )
                .when(state.removable_drives.is_empty(), |this| {
                    this.child(nav_hint(cx, "无设备"))
                })
                .children(state.removable_drives.iter().map(|drive| {
                    let is_current = current.as_deref() == Some(Path::new(&drive.path));
                    render_device_row(drive, is_current, cx)
                })),
        )
        // ── 收藏 ──
        .child(
            crate::theme::section(cx)
                .gap_1()
                .child(nav_section_title(cx, "收藏"))
                .when(favs.is_empty(), |this| {
                    this.child(nav_hint(cx, "暂无收藏"))
                })
                .children(favs.into_iter().map(|dir| {
                    let current_row = current.as_deref() == Some(dir.as_path());
                    render_dir_row(
                        format!("fav-{}", dir.to_string_lossy()),
                        dir,
                        SharedIconName::Star,
                        true,
                        current_row,
                        DirRowKind::Favorite,
                        true,
                        cx,
                    )
                })),
        )
        // ── 文件夹：当前目录 + 子目录 ──
        .child(
            crate::theme::section(cx)
                .gap_1()
                .child(nav_section_title(cx, "文件夹"))
                .when_some(current.clone(), |this, dir| {
                    if current_is_device {
                        this
                    } else {
                        let favorited = state.favorite_dirs.contains(&dir);
                        this.child(render_dir_row(
                            format!("current-dir-{}", dir.to_string_lossy()),
                            dir,
                            SharedIconName::FolderOpen,
                            false,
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
                        SharedIconName::Folder,
                        false,
                        current_row,
                        DirRowKind::Plain,
                        favorited,
                        cx,
                    )
                })),
        )
        // ── 最近 ──
        .child(
            crate::theme::section(cx)
                .gap_1()
                .child(nav_section_title(cx, "最近"))
                .when(recents.is_empty(), |this| {
                    this.child(nav_hint(cx, "无记录"))
                })
                .children(recents.into_iter().map(|dir| {
                    let current_row = current.as_deref() == Some(dir.as_path());
                    let favorited = state.favorite_dirs.contains(&dir);
                    render_dir_row(
                        format!("recent-{}", dir.to_string_lossy()),
                        dir,
                        SharedIconName::Clock,
                        true,
                        current_row,
                        DirRowKind::Recent,
                        favorited,
                        cx,
                    )
                })),
        )
        // 底部重复照片检测入口
        .child(div().flex_1())
        .child(
            Button::new("btn-find-duplicates")
                .ghost()
                .small()
                .w_full()
                .icon(IconName::Copy)
                .label("查找近重复照片...")
                .on_click(cx.listener(|state, _, _, cx| {
                    // 走统一入口：先把上次落盘的结果读回来，再开窗
                    state.open_duplicates_dialog(cx);
                })),
        )
}

/// 来源导航的分区标题（设备 / 收藏 / 文件夹 / 最近）。
fn nav_section_title(cx: &Context<AppState>, text: &str) -> impl IntoElement + use<> {
    div()
        .px_2()
        .py_0p5()
        .text_xs()
        .font_medium()
        .text_color(cx.theme().muted_foreground)
        .child(text.to_string())
}

/// 分区为空时的灰色说明：保留整块，不让「设备 / 收藏 / 最近」凭空消失。
fn nav_hint(cx: &Context<AppState>, text: &str) -> impl IntoElement + use<> {
    div()
        .px_2()
        .py_1()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text.to_string())
}

/// 可移动设备行：卷标（缺失时用路径）+「已连接」状态点；点击作为扫描来源打开。
///
/// 与目录行同一套点击纪律：行本身是一个可点 div，行内不再套可点子元素（也就没有冒泡问题）。
fn render_device_row(
    drive: &photo_engine::removable::DriveInfo,
    current: bool,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let label = drive
        .label
        .clone()
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| drive.path.clone());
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

    let hover_bg = cx.theme().accent;
    let highlight = cx.theme().selection;
    let foreground = cx.theme().foreground;
    let muted = cx.theme().muted_foreground;
    let success = cx.theme().success;
    let radius = cx.theme().radius;

    h_flex()
        .id(SharedString::from(format!("device-{full_path}")))
        .w_full()
        .items_center()
        .gap_1p5()
        .px_2()
        .py_1()
        .rounded(radius)
        .cursor_pointer()
        .aria_label(SharedString::from(full_path.clone()))
        .tooltip({
            let full = full_path.clone();
            move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(full.clone()).build(window, cx)
            }
        })
        .when(current, |this| this.bg(highlight))
        .when(!current, |this| this.hover(move |s| s.bg(hover_bg)))
        .child(
            Icon::new(SharedIconName::HardDrive)
                .size(px(14.))
                .text_color(if current { foreground } else { muted }),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .text_xs()
                .when(current, |t| t.font_medium().text_color(foreground))
                .when(!current, |t| t.text_color(foreground))
                .child(label),
        )
        // 「已连接」状态点
        .child(div().flex_shrink_0().w(px(6.)).h(px(6.)).rounded_full().bg(success))
        // 行尾「导入」快捷入口：stop_propagation 避免触发父行浏览
        .child(
            div()
                .id(SharedString::from(format!("device-import-{full_path}")))
                .test_support()
                .flex_shrink_0()
                .px_1p5()
                .py_0p5()
                .rounded(radius)
                .cursor_pointer()
                .text_xs()
                .text_color(muted)
                .aria_label(SharedString::from(import_tip.clone()))
                .tooltip({
                    let tip = import_tip;
                    move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                    }
                })
                .hover(move |s| s.bg(hover_bg).text_color(foreground))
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
    // 无筛选时默认锁住批量操作（防误操作全目录）；用户在下面「显式确认」后解锁（§13 逃生门）
    let unlocked = has_filter || state.batch_ignore_filter;
    let total_count = state.items.len();
    let target_count = state.display_order.len();

    v_flex()
        .w_full()
        .flex_1()
        .gap_3()
        // 筛选驱动提示
        .when(!has_filter, |this| {
            this.child(
                v_flex()
                    .p_3()
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().muted.opacity(0.5))
                    .border_1()
                    .border_color(cx.theme().border)
                    .gap_1p5()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(IconName::TriangleAlert)
                                    .size(px(14.))
                                    .text_color(cx.theme().warning),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(cx.theme().warning)
                                    .child("安全限制：需激活筛选"),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(
                                "批量操作仅作用于当前筛选结果。无筛选时按钮禁用以防误操作全目录。",
                            ),
                    )
                    .child(
                        Button::new("btn-batch-unlock")
                            .danger()
                            .small()
                            .w_full()
                            .label(format!("我确认，对全目录 {total_count} 项执行"))
                            .on_click(cx.listener(|state, _, _, cx| {
                                state.batch_ignore_filter = true;
                                cx.notify();
                            })),
                    ),
            )
        })
        // 已显式确认：把「没有筛选保护」这件事一直摆在脸上，并留一键收回
        .when(!has_filter && state.batch_ignore_filter, |this| {
            this.child(
                v_flex()
                    .p_3()
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().danger.opacity(0.12))
                    .border_1()
                    .border_color(cx.theme().danger.opacity(0.5))
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .text_color(cx.theme().danger)
                            .child(format!("已解除筛选保护：将对全目录 {total_count} 项执行")),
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
                crate::theme::section(cx)
                    .text_xs()
                    .text_color(cx.theme().primary)
                    .child(format!("将对当前筛选出的 {target_count} 项执行操作")),
            )
        })
        // 最近一次批量操作结果（常驻：状态栏那条会被随后的「扫描完成…」顶掉）
        .when_some(state.batch_result.clone(), |this, msg| {
            this.child(
                crate::theme::section(cx)
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(msg),
            )
        })
        // 批量操作按钮卡片
        .child(
            crate::theme::section(cx)
                .gap_2()
                .child(
                    Button::new("btn-batch-copy")
                        .secondary()
                        .w_full()
                        .disabled(!unlocked)
                        .icon(IconName::Copy)
                        .label(format!("复制到目录 ({target_count} 项)..."))
                        .on_click(cx.listener(|_state, _, window, cx| {
                            // 先选目录再确认：确认框里显示的必须是真正要写进去的目录
                            pick_batch_target_dir(
                                photo_domain::BatchOpType::Copy,
                                window,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new("btn-batch-move")
                        .secondary()
                        .w_full()
                        .disabled(!unlocked)
                        .icon(IconName::FolderOpen)
                        .label(format!("移动到目录 ({target_count} 项)..."))
                        .on_click(cx.listener(|_state, _, window, cx| {
                            pick_batch_target_dir(
                                photo_domain::BatchOpType::Move,
                                window,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new("btn-batch-delete")
                        .danger()
                        .w_full()
                        .disabled(!unlocked)
                        .icon(IconName::Delete)
                        .label(format!("移至回收站 ({target_count} 项)..."))
                        .on_click(cx.listener(|state, _, _, cx| {
                            state.try_open_dialog(ActiveDialog::BatchConfirm(
                                photo_domain::BatchOpType::Delete,
                            ));
                            cx.notify();
                        })),
                )
                // 批量重命名：同样作用于当前筛选/可见顺序
                .child(
                    Button::new("btn-batch-rename")
                        .secondary()
                        .w_full()
                        .disabled(!unlocked)
                        .icon(IconName::FileText)
                        .label(format!("批量重命名 ({target_count} 项)..."))
                        .on_click(cx.listener(|state, _, window, cx| {
                            state.open_rename_dialog(window, cx);
                        })),
                )
                // 导出不依赖「必须存在激活筛选」：未选 = 当前筛选结果全部
                .child(
                    Button::new("btn-batch-export")
                        .secondary()
                        .w_full()
                        .icon(IconName::ExternalLink)
                        .label("导出...")
                        .disabled(state.items.is_empty() || state.is_exporting)
                        .on_click(cx.listener(|state, _, window, cx| {
                            state.open_export_dialog(window, cx);
                        })),
                ),
        )
}
