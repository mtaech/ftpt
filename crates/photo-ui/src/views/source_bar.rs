//! 中部「来源栏」：单行 34px 精密路径控制条（面包屑 / 扫描范围 / RAW 显示 / 保存入口）。

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as SharedIconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    tag::Tag,
};
use gpui_kit::{ClickEvent, Context, IntoElement, SharedString, Window, div, prelude::*, px};

use crate::state::AppState;
use crate::state::engine_ops::{defer_entity_action, schedule_copy_preview_refresh, start_scan};

/// 中部来源栏（单行紧凑路径条）。
pub fn render_source_bar(
    state: &AppState,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let current = state.current_dir.clone();
    let removable = current_on_removable(state);
    let favorited = current
        .as_deref()
        .is_some_and(|dir| state.favorite_dirs.iter().any(|d| d == dir));
    let parent = current
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf);
    let back = back_target(state);
    let refresh_target = current.clone();
    let segments = current
        .as_deref()
        .map(breadcrumb_segments)
        .unwrap_or_default();

    let recursive = state.scan_recursive;
    let skip_raw = state.scan_skip_raw;

    let theme = cx.theme();
    let border = theme.border;
    let radius = theme.radius;

    h_flex()
        .w_full()
        .h(px(34.))
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .gap_2()
        .bg(theme.sidebar)
        .border_b_1()
        .border_color(border)
        .px_3()
        // ── 左：返回 / 上一级 / 刷新 + 面包屑 + 收藏 + 可移动设备标记 ──
        .child(
            h_flex()
                .flex_1()
                .min_w(px(0.))
                .items_center()
                .gap_1()
                .overflow_x_hidden()
                .child(nav_button(
                    "src-nav-back",
                    SharedIconName::ArrowLeft,
                    "返回上一个浏览的位置",
                    back.is_some(),
                    cx,
                    move |_state, _, _, cx| {
                        let Some(target) = back.clone() else {
                            return;
                        };
                        let entity = cx.entity().clone();
                        defer_entity_action(cx, entity, move |entity, cx| {
                            let recursive = entity.read(cx).scan_recursive;
                            start_scan(entity, target, recursive, cx);
                        });
                    },
                ))
                .child(nav_button(
                    "src-nav-up",
                    SharedIconName::ChevronUp,
                    "上一级",
                    parent.is_some(),
                    cx,
                    move |_state, _, _, cx| {
                        let Some(target) = parent.clone() else {
                            return;
                        };
                        let entity = cx.entity().clone();
                        defer_entity_action(cx, entity, move |entity, cx| {
                            let recursive = entity.read(cx).scan_recursive;
                            start_scan(entity, target, recursive, cx);
                        });
                    },
                ))
                .child(nav_button(
                    "src-nav-refresh",
                    SharedIconName::RefreshCw,
                    "刷新当前文件夹",
                    current.is_some(),
                    cx,
                    move |_state, _, _, cx| {
                        let Some(dir) = refresh_target.clone() else {
                            return;
                        };
                        let entity = cx.entity().clone();
                        defer_entity_action(cx, entity, move |entity, cx| {
                            let recursive = entity.read(cx).scan_recursive;
                            start_scan(entity, dir, recursive, cx);
                        });
                    },
                ))
                .child(div().w(px(1.)).h(px(14.)).mx_0p5().bg(border))
                .children(render_breadcrumb(&segments, cx))
                .when_some(current.clone(), |this, dir| {
                    this.child(
                        Button::new("src-favorite-current")
                            .ghost()
                            .xsmall()
                            .icon(if favorited {
                                SharedIconName::StarFill
                            } else {
                                SharedIconName::Star
                            })
                            .tooltip(if favorited { "取消收藏" } else { "加入收藏" })
                            .on_click(cx.listener(move |state, _, _, cx| {
                                state.toggle_favorite_dir(&dir);
                                cx.notify();
                            })),
                    )
                })
                .when(removable, |this| {
                    this.child(
                        Tag::success()
                            .small()
                            .rounded(radius)
                            .child("SD 卡"),
                    )
                }),
        )
        // ── 右：范围分段 + 可移动设备 RAW 分段 + 保存入口 ──
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .child(render_scope_toggles(recursive, current.clone(), cx))
                .when(removable, |this| {
                    this.child(render_raw_toggles(skip_raw, current.clone(), cx))
                })
                .child(
                    Button::new("src-copy-to-computer")
                        .secondary()
                        .small()
                        .icon(SharedIconName::Copy)
                        .label("保存…")
                        .tooltip("切到右侧「保存」面板，选范围与目标后复制到电脑")
                        .on_click(cx.listener(|state, _, window, cx| {
                            let activated = state
                                .dock_area
                                .clone()
                                .map(|area| {
                                    crate::views::dock_panels::activate_panel(
                                        &area,
                                        crate::views::dock_panels::DockPanelKind::Copy,
                                        window,
                                        cx,
                                    )
                                })
                                .unwrap_or(false);
                            let entity = cx.entity().clone();
                            defer_entity_action(cx, entity, move |entity, cx| {
                                schedule_copy_preview_refresh(entity.clone(), false, cx);
                                entity.update(cx, |state, cx| {
                                    let files = state.copy.preview_files;
                                    let msg = if activated {
                                        if files > 0 {
                                            format!("已切到右侧「保存」面板：{files} 个文件待保存")
                                        } else {
                                            "已切到右侧「保存」面板".to_string()
                                        }
                                    } else {
                                        "请在右侧「保存」面板中选择目标".to_string()
                                    };
                                    state.set_status_message(msg);
                                    cx.notify();
                                });
                            });
                        })),
                ),
        )
}

/// 返回按钮的落点：最近浏览里第一个不等于当前目录的位置。
fn back_target(state: &AppState) -> Option<PathBuf> {
    let current = state.current_dir.as_deref()?;
    state
        .recent_dirs
        .iter()
        .find(|d| d.as_path() != current)
        .cloned()
}

/// 当前目录是否位于可移动设备上。
fn current_on_removable(state: &AppState) -> bool {
    if state.scan_removable_device.is_some() {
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

/// 统一的图标按钮（面包屑行用）。
fn nav_button<F>(
    id: &'static str,
    icon: SharedIconName,
    tooltip: &'static str,
    enabled: bool,
    cx: &mut Context<AppState>,
    handler: F,
) -> Button
where
    F: Fn(&mut AppState, &ClickEvent, &mut Window, &mut Context<AppState>) + 'static,
{
    Button::new(id)
        .ghost()
        .xsmall()
        .icon(icon)
        .tooltip(tooltip)
        .disabled(!enabled)
        .on_click(cx.listener(handler))
}

/// 把当前路径切成面包屑：(显示名, 完整路径)，保留最后 4 段。
fn breadcrumb_segments(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    let mut acc = PathBuf::new();
    for comp in dir.components() {
        match comp {
            std::path::Component::RootDir => acc.push(comp.as_os_str()),
            std::path::Component::Normal(name) => {
                acc.push(name);
                out.push((name.to_string_lossy().to_string(), acc.clone()));
            }
            std::path::Component::CurDir => {}
            other => acc.push(other.as_os_str()),
        }
    }
    const KEEP: usize = 4;
    if out.len() > KEEP {
        out.split_off(out.len() - KEEP)
    } else {
        out
    }
}

/// 面包屑节点：祖先段可点，最后一段是当前目录。
fn render_breadcrumb(
    segments: &[(String, PathBuf)],
    cx: &mut Context<AppState>,
) -> Vec<gpui_kit::AnyElement> {
    let theme = cx.theme();
    let hover_bg = theme.accent;
    let muted = theme.muted_foreground;
    let foreground = theme.foreground;
    let radius = theme.radius;
    let mut out: Vec<gpui_kit::AnyElement> = Vec::new();
    let last = segments.len().saturating_sub(1);
    for (i, (name, path)) in segments.iter().enumerate() {
        if i > 0 {
            out.push(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(muted)
                    .child("/")
                    .into_any_element(),
            );
        }
        if i == last {
            out.push(
                div()
                    .min_w(px(0.))
                    .truncate()
                    .text_xs()
                    .font_medium()
                    .text_color(foreground)
                    .child(name.clone())
                    .into_any_element(),
            );
        } else {
            let target = path.clone();
            out.push(
                div()
                    .id(SharedString::from(format!("src-crumb-{i}")))
                    .flex_shrink_0()
                    .px_1()
                    .py_0p5()
                    .rounded(radius)
                    .cursor_pointer()
                    .text_xs()
                    .text_color(muted)
                    .aria_label(SharedString::from(path.to_string_lossy().to_string()))
                    .tooltip({
                        let full = path.to_string_lossy().to_string();
                        move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(full.clone()).build(window, cx)
                        }
                    })
                    .hover(move |s| s.bg(hover_bg).text_color(foreground))
                    .on_click(cx.listener(move |_state, _, _, cx| {
                        let target = target.clone();
                        let entity = cx.entity().clone();
                        defer_entity_action(cx, entity, move |entity, cx| {
                            let recursive = entity.read(cx).scan_recursive;
                            start_scan(entity, target, recursive, cx);
                        });
                    }))
                    .child(name.clone())
                    .into_any_element(),
            );
        }
    }
    out
}

/// 紧凑分段切换小按钮。
fn segment_tab(
    id: &'static str,
    label: &'static str,
    tooltip: &'static str,
    active: bool,
    cx: &Context<AppState>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let popover = theme.popover;
    let border = theme.border;
    div()
        .id(id)
        .px_2()
        .py_0p5()
        .rounded(px(3.))
        .cursor_pointer()
        .text_xs()
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(tooltip).build(window, cx)
        })
        .when(active, |this| {
            this.bg(popover)
                .text_color(fg)
                .font_medium()
                .border_1()
                .border_color(border)
        })
        .when(!active, |this| {
            this.border_1()
                .border_color(gpui_kit::rgba(0x0000_0000))
                .text_color(muted)
                .hover(move |s| s.text_color(fg))
        })
        .child(label)
        .on_click(on_click)
}

/// 「仅本层 / 含子目录」紧凑分段切换。
fn render_scope_toggles(
    recursive: bool,
    current: Option<PathBuf>,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let plain_target = current.clone();
    let rec_target = current;
    let theme = cx.theme();
    h_flex()
        .items_center()
        .p(px(2.))
        .gap(px(2.))
        .rounded(theme.radius)
        .bg(theme.tab_bar)
        .border_1()
        .border_color(theme.border)
        .child(segment_tab(
            "src-scope-current-folder",
            "仅本层",
            "只扫描当前文件夹这一层",
            !recursive,
            cx,
            cx.listener(move |state, _, _, cx| {
                if !state.scan_recursive {
                    return;
                }
                let Some(dir) = plain_target.clone() else {
                    return;
                };
                let entity = cx.entity().clone();
                defer_entity_action(cx, entity, move |entity, cx| {
                    start_scan(entity, dir, false, cx);
                });
            }),
        ))
        .child(segment_tab(
            "src-scope-recursive",
            "含子目录",
            "递归扫描当前文件夹下的所有子文件夹",
            recursive,
            cx,
            cx.listener(move |state, _, _, cx| {
                if state.scan_recursive {
                    return;
                }
                let Some(dir) = rec_target.clone() else {
                    return;
                };
                let entity = cx.entity().clone();
                defer_entity_action(cx, entity, move |entity, cx| {
                    start_scan(entity, dir, true, cx);
                });
            }),
        ))
}

/// 「仅 JPEG / 含 RAW」紧凑分段切换（仅可移动设备显示）。
fn render_raw_toggles(
    skip_raw: bool,
    current: Option<PathBuf>,
    cx: &mut Context<AppState>,
) -> impl IntoElement + use<> {
    let jpeg_target = current.clone();
    let show_target = current;
    let theme = cx.theme();
    h_flex()
        .items_center()
        .p(px(2.))
        .gap(px(2.))
        .rounded(theme.radius)
        .bg(theme.tab_bar)
        .border_1()
        .border_color(theme.border)
        .child(segment_tab(
            "src-raw-jpeg-only",
            "仅 JPEG",
            "卡上只显示 JPEG（RAW 解码与缩略图慢，且多是 JPG 的备份）",
            skip_raw,
            cx,
            cx.listener(move |state, _, _, cx| {
                if state.scan_skip_raw {
                    return;
                }
                state.app_config.skip_raw_on_removable = true;
                state.save_config();
                let recursive = state.scan_recursive;
                let Some(dir) = jpeg_target.clone() else {
                    return;
                };
                let entity = cx.entity().clone();
                defer_entity_action(cx, entity, move |entity, cx| {
                    start_scan(entity, dir, recursive, cx);
                });
            }),
        ))
        .child(segment_tab(
            "src-raw-show-paired",
            "含 RAW",
            "把同目录同文件名的 RAW 也一起浏览（不影响复制范围）",
            !skip_raw,
            cx,
            cx.listener(move |state, _, _, cx| {
                if !state.scan_skip_raw {
                    return;
                }
                state.app_config.skip_raw_on_removable = false;
                state.save_config();
                let recursive = state.scan_recursive;
                let Some(dir) = show_target.clone() else {
                    return;
                };
                let entity = cx.entity().clone();
                defer_entity_action(cx, entity, move |entity, cx| {
                    start_scan(entity, dir, recursive, cx);
                });
            }),
        ))
}
