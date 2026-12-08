//! 右栏「保存」面板（极简暗房风格，对齐 #4 §4.4）。
//!
//! 容器采用 `rp_shell` 三段式结构（滚区主体 + `sticky_footer` 固定底栏）：
//! - 滚动主体：范围（分段 + 配对 RAW）→ 保存位置（内嵌路径盒 + 选择 + 条件最终位置/校验错）
//!   → 计划摘要（等宽 KV 行）→ 失败清单（仅失败项非空时出现）
//! - 固定底栏：计划态「开始复制」/ 进行中进度条与取消 / 完成态语义汇总与双按钮（三态互斥，
//!   1366×768 首屏恒见，无需滚动）
//!
//! 几个刻意的取舍：
//! - 预览刷新绝不放在 render 里：`refresh_copy_preview` 是对全部候选照片的一次全盘
//!   stat（几千张会冻住 UI）。面板只在 `DockPanel::Copy` 渲染期做一次 O(n) 的整数指纹比较
//!   （`copy_preview_state_fingerprint`，不是 stat），发现范围 / 可见序列变了才把真正的
//!   一次 stat 排到本轮 effect 之后执行。
//! - 禁用态的原因写在按钮上方的单行短文案里：gpui 的 disabled 会屏蔽 hover，
//!   项目已知陷阱——禁用按钮上的 tooltip 永远不会显示。
//! - 失败清单按主文件 stem 聚合：`copy_results` 是「每个计划条目一条」，配对的 RAW
//!   会单独占一条；面板按 stem 归并成一行并在行尾标「+RAW」，同一张照片不会出现两遍。
//! - 数字全部来自引擎：`CopyDraft.preview_conflicts / preview_skipped_same` 与
//!   `copy_results` 的 `CopyOutcome` 三态都由 `refresh_copy_preview` /
//!   `copy_results_from_report` 从 `CopyPlan` / `CopyReport` 落成，面板只负责呈现，不另算一套。

use std::collections::HashMap;
use std::path::Path;

use gpui_kit::assets::IconName as SharedIconName;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    progress::Progress,
    v_flex,
};
use gpui_kit::{
    AnyElement, Context, Div, IntoElement, SharedString, TestSupportExt as _, div, prelude::*, px,
};
use photo_domain::ImageFormat;

use crate::actions::{CancelCopy, StartCopy};
use crate::state::engine_ops::{
    copy_dest_error, copy_outcome_counts, copy_summary, copy_text_to_system_clipboard,
    defer_entity_action, schedule_copy_preview_refresh, set_copy_dest, set_copy_pair_raw,
    set_copy_scope,
};
use crate::state::{AppState, CopyOutcome, CopyScope};
use crate::theme::{BORDER_WIDTH, semantic_colors};
use crate::views::right_panel::components::{
    SegmentedItem, rp_body, rp_inset_box, rp_kv_row, rp_kv_row_with_tooltip, rp_section,
    rp_section_first, rp_section_header, rp_segmented, rp_shell,
};

/// 渲染右栏「保存」面板。
///
/// 滚动位置统一归仓至 `state.copy_scroll`，主动作区固定在 `sticky_footer`，
/// 保证 1366×768 首屏与 240–480px 窄宽下均无溢出、无需滚动即可触达主操作。
pub fn render_copy_panel(state: &AppState, cx: &mut Context<AppState>) -> impl IntoElement + use<> {
    let body = render_body(state, cx);
    let sticky_footer = render_sticky_footer(state, cx);

    rp_shell(
        "copy-panel",
        "copy-scroll",
        &state.copy_scroll,
        None,
        body,
        Some(sticky_footer),
        cx,
    )
}

/// 滚动主体：精简 3 段（范围 / 保存位置 / 计划摘要）+ 条件失败清单段。
fn render_body(state: &AppState, cx: &mut Context<AppState>) -> Div {
    let mut body = rp_body()
        .child(render_scope_section(state, cx))
        .child(render_dest_section(state, cx))
        .child(render_plan_summary_section(state, cx));

    let failures = failure_rows(&state.copy_results);
    if !failures.is_empty() {
        body = body.child(render_failures_section(&failures, cx));
    }

    body
}

/// ① 范围：短标签分段切换（已选 N / 范围 N）+ 配对 RAW 勾选框（原说明移入 tooltip）。
fn render_scope_section(state: &AppState, cx: &mut Context<AppState>) -> Div {
    let selected_count = state.selected_indices.len();
    let visible_count = state.display_order.len();
    let scope = state.copy.scope;
    let sel_disabled = selected_count == 0;

    let selected_tip: SharedString = if sel_disabled {
        "当前未选中照片，请先在网格中点选或切到「范围」".into()
    } else {
        format!("仅复制当前选中的 {selected_count} 张照片").into()
    };
    let visible_tip: SharedString =
        format!("复制当前筛选与排序范围内的全部 {visible_count} 张照片").into();

    let scope_items = vec![
        SegmentedItem::new(
            "copy-scope-selected",
            format!("已选 {selected_count}"),
            scope == CopyScope::Selected,
        )
        .disabled(sel_disabled)
        .tooltip(selected_tip)
        .on_click(cx.listener(|_state, _, _, cx| {
            let entity = cx.entity().clone();
            defer_entity_action(cx, entity, |entity, cx| {
                entity.update(cx, |state, cx| {
                    set_copy_scope(state, CopyScope::Selected);
                    cx.notify();
                });
                schedule_copy_preview_refresh(entity, false, cx);
            });
        })),
        SegmentedItem::new(
            "copy-scope-visible",
            format!("范围 {visible_count}"),
            scope == CopyScope::VisibleRange,
        )
        .tooltip(visible_tip)
        .on_click(cx.listener(|_state, _, _, cx| {
            let entity = cx.entity().clone();
            defer_entity_action(cx, entity, |entity, cx| {
                entity.update(cx, |state, cx| {
                    set_copy_scope(state, CopyScope::VisibleRange);
                    cx.notify();
                });
                schedule_copy_preview_refresh(entity, false, cx);
            });
        })),
    ];

    let app = cx.entity().clone();
    let pair_raw_checkbox = Checkbox::new("copy-pair-raw")
        .small()
        .text_xs()
        .checked(state.copy.pair_raw)
        .label("同时复制配对 RAW")
        .tooltip("只配同目录同文件名的原片，不跨目录猜")
        .on_change(move |value, _window, cx| {
            let value = *value;
            let app = app.clone();
            // Checkbox 的 on_change 只给 &mut App；defer 到本轮 effect 之后，
            // 让 set_copy_pair_raw 里的全盘 stat 不压在点击重绘里
            cx.defer(move |cx| {
                app.update(cx, |state, cx| {
                    set_copy_pair_raw(state, value);
                    cx.notify();
                });
                schedule_copy_preview_refresh(app, false, cx);
            });
        });

    rp_section_first()
        .gap_2()
        .child(rp_section_header("范围", None, cx))
        .child(rp_segmented(scope_items, cx))
        .child(pair_raw_checkbox)
}

/// ② 保存位置：内嵌路径盒（截断 + tooltip）+ 「选择…」按钮 + 条件最终位置与非法校验错。
fn render_dest_section(state: &AppState, cx: &mut Context<AppState>) -> Div {
    let fg = cx.theme().foreground;
    let muted = cx.theme().muted_foreground;
    let danger = semantic_colors(cx).reject;

    let dest_ref = state
        .copy
        .dest_dir
        .as_deref()
        .filter(|d| !d.as_os_str().is_empty());
    let has_dest = dest_ref.is_some();
    let dest_display = dest_ref
        .map(|d| d.display().to_string())
        .unwrap_or_else(|| "未选择文件夹".to_string());
    let dest_tooltip = dest_ref.map(|d| d.display().to_string());
    let final_location = final_location_path(dest_ref, state.current_dir.as_deref());
    // 仅在已选目录且路径非法（等于当前目录或位于其内部）时在保存位置下方展示语义红字校验错
    let invalid_dest_err = if has_dest {
        copy_dest_error(dest_ref, state.current_dir.as_deref())
    } else {
        None
    };

    let path_box = div().flex_1().min_w(px(0.)).child(
        rp_inset_box(cx).overflow_hidden().px_2().py(px(2.)).child(
            div()
                .id("copy-dest-path")
                .test_support()
                .w_full()
                .min_w(px(0.))
                .truncate()
                .text_xs()
                .text_color(if has_dest { fg } else { muted })
                .when_some(dest_tooltip, |d, full| {
                    d.tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                })
                .child(dest_display),
        ),
    );

    let pick_button = Button::new("copy-pick-dest")
        .xsmall()
        .secondary()
        .flex_shrink_0()
        .icon(SharedIconName::FolderOpen)
        .label("选择…")
        .on_click(cx.listener(|_state, _, window, cx| {
            crate::state::folder_picker::pick_folder_async(
                window,
                cx,
                |entity, _window, cx, path| {
                    entity.update(cx, |state, cx| {
                        set_copy_dest(state, path);
                        cx.notify();
                    });
                    schedule_copy_preview_refresh(entity, false, cx);
                },
            );
        }));

    let mut sec = rp_section(cx)
        .child(rp_section_header("保存位置", None, cx))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_1p5()
                .child(path_box)
                .child(pick_button),
        );

    if let Some(final_path) = final_location {
        sec = sec.child(rp_kv_row_with_tooltip(
            "copy-final-location",
            "最终位置",
            final_path,
            None,
            false,
            cx,
        ));
    }

    if let Some(err) = invalid_dest_err {
        sec = sec.child(div().w_full().text_xs().text_color(danger).child(err));
    }

    sec
}

/// ③ 计划摘要：紧凑等宽 KV 行；仅存在冲突或跳过时才条件展示对应行。
fn render_plan_summary_section(state: &AppState, cx: &Context<AppState>) -> Div {
    let warning = semantic_colors(cx).review;
    let muted = cx.theme().muted_foreground;
    let files = state.copy.preview_files;
    let bytes = state.copy.preview_bytes;
    let conflicts = state.copy.preview_conflicts;
    let skipped_same = state.copy.preview_skipped_same;

    let mut sec = rp_section(cx)
        .child(rp_section_header("计划摘要", None, cx))
        .child(rp_kv_row("文件数", format!("{files} 个"), None, true, cx))
        .child(rp_kv_row("预计体积", human_bytes(bytes), None, true, cx));

    if conflicts > 0 {
        sec = sec.child(rp_kv_row(
            "同名另存 _1",
            format!("{conflicts} 个"),
            Some(warning),
            true,
            cx,
        ));
    }

    if skipped_same > 0 {
        sec = sec.child(rp_kv_row(
            "相同跳过",
            format!("{skipped_same} 个"),
            Some(muted),
            true,
            cx,
        ));
    }

    sec
}

/// ④ 失败清单（条件段）：标题 + 语义红标计数 + 按 stem 聚合文件名（`+RAW`）+ 错误详情 tooltip。
fn render_failures_section(rows: &[FailureRow], cx: &Context<AppState>) -> Div {
    let fg = cx.theme().foreground;
    let danger = semantic_colors(cx).reject;
    let radius = cx.theme().radius;
    let mono = cx.theme().mono_font_family.clone();

    let count_badge = div()
        .flex_shrink_0()
        .px_1p5()
        .py(px(1.))
        .rounded(radius)
        .bg(danger.opacity(0.12))
        .border(BORDER_WIDTH)
        .border_color(danger.opacity(0.4))
        .font_family(mono)
        .text_xs()
        .font_medium()
        .text_color(danger)
        .child(format!("{} 项", rows.len()))
        .into_any_element();

    rp_section(cx)
        .child(rp_section_header("复制失败", Some(count_badge), cx))
        .children(rows.iter().enumerate().map(|(i, row)| {
            let label = if row.raw_pair {
                format!("{}+RAW", row.name)
            } else {
                row.name.clone()
            };
            let tip = format!("{label}：{}", row.error);
            h_flex()
                .id(SharedString::from(format!("copy-fail-tip-{i}")))
                .test_support()
                .w_full()
                .items_center()
                .gap_1p5()
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .text_xs()
                        .text_color(fg)
                        .child(label),
                )
                .child(
                    Icon::new(SharedIconName::TriangleAlert)
                        .size(px(12.))
                        .flex_shrink_0()
                        .text_color(danger),
                )
        }))
}

/// 固定底栏动作区：进行中 / 完成态 / 计划态三态互斥。
fn render_sticky_footer(state: &AppState, cx: &mut Context<AppState>) -> AnyElement {
    if state.is_copying {
        return render_progress(state, cx).into_any_element();
    }
    if !state.copy_results.is_empty() {
        return render_done(state, cx).into_any_element();
    }
    render_start(state, cx).into_any_element()
}

/// 计划态：按钮禁用时上方仅显示一行短原因 + 全宽 `small().primary()`「开始复制」。
fn render_start(state: &AppState, cx: &mut Context<AppState>) -> impl IntoElement + use<> {
    let muted = cx.theme().muted_foreground;
    let disabled_reason = start_disabled_reason(
        state.copy.dest_dir.as_deref(),
        state.current_dir.as_deref(),
        state.copy.scope,
        state.selected_indices.len(),
        state.copy.preview_files,
    );
    let disabled = disabled_reason.is_some();

    v_flex()
        .w_full()
        .gap_1p5()
        .when_some(disabled_reason, |this, reason| {
            this.child(
                div()
                    .w_full()
                    .min_w(px(0.))
                    .truncate()
                    .text_xs()
                    .text_color(muted)
                    .child(reason),
            )
        })
        .child(
            Button::new("copy-start")
                .small()
                .primary()
                .w_full()
                .icon(SharedIconName::Copy)
                .label("开始复制")
                .disabled(disabled)
                .on_click(cx.listener(|_state, _, window, cx| {
                    // 与快捷键 Ctrl+Shift+S 同一条动作路径
                    window.dispatch_action(Box::new(StartCopy), cx);
                })),
        )
}

/// 进行中：进度条 + 单行截断当前文件名 + 等宽 `done/total` + 全宽 `small().secondary()`「取消复制」。
fn render_progress(state: &AppState, cx: &mut Context<AppState>) -> impl IntoElement + use<> {
    let fg = cx.theme().foreground;
    let muted = cx.theme().muted_foreground;
    let mono = cx.theme().mono_font_family.clone();

    let total = state.copy_total.max(1);
    let pct = (state.copy_done as f32 / total as f32 * 100.0).clamp(0.0, 100.0);
    let current = if state.copy_current.is_empty() {
        "准备中…".to_string()
    } else {
        state.copy_current.clone()
    };

    v_flex()
        .w_full()
        .gap_1p5()
        // 计划还没算完（total=0）时用不定量动画，避免假进度
        .child(
            Progress::new("copy-progress")
                .loading(state.copy_total == 0)
                .value(pct),
        )
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .text_xs()
                        .text_color(fg)
                        .child(current),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .font_family(mono)
                        .text_xs()
                        .text_color(muted)
                        .child(format!("{}/{}", state.copy_done, state.copy_total)),
                ),
        )
        .child(
            Button::new("copy-cancel")
                .small()
                .secondary()
                .w_full()
                .icon(SharedIconName::Close)
                .label("取消复制")
                .on_click(cx.listener(|_state, _, window, cx| {
                    window.dispatch_action(Box::new(CancelCopy), cx);
                })),
        )
}

/// 完成态：按结果严格区分语义色（全成功=`success`+Check，取消或有失败=`warning`+TriangleAlert），
/// 下接截断目标路径（tooltip 全文）与单行双按钮「继续筛选」/「复制路径」。
fn render_done(state: &AppState, cx: &mut Context<AppState>) -> impl IntoElement + use<> {
    // copied / skipped / failed 三态由 copy_results_from_report 从引擎报告落成，
    // cancelled 来自 CopyReport.cancelled——四个数都是真的，不再把跳过混进成功。
    let (copied, skipped, failed) = copy_outcome_counts(&state.copy_results);
    let summary = copy_summary(copied, skipped, failed, state.copy_cancelled);
    let is_warning = done_is_warning(failed, state.copy_cancelled);
    let sem = semantic_colors(cx);
    let status_color = if is_warning {
        sem.review
    } else {
        sem.verified
    };
    let status_icon = if is_warning {
        SharedIconName::TriangleAlert
    } else {
        SharedIconName::Check
    };
    let muted = cx.theme().muted_foreground;

    let dest_text = state
        .copy
        .dest_dir
        .as_deref()
        .filter(|d| !d.as_os_str().is_empty())
        .map(|d| d.display().to_string())
        .unwrap_or_else(|| "未设置目标文件夹".to_string());
    let dest_tooltip = dest_text.clone();
    let clipboard_text = dest_text.clone();

    v_flex()
        .w_full()
        .gap_1p5()
        .child(
            h_flex()
                .w_full()
                .items_start()
                .gap_1p5()
                .child(
                    Icon::new(status_icon)
                        .size(px(14.))
                        .mt(px(1.))
                        .flex_shrink_0()
                        .text_color(status_color),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_xs()
                        .font_semibold()
                        .text_color(status_color)
                        .child(summary),
                ),
        )
        .child(
            div()
                .id("copy-done-dest")
                .test_support()
                .w_full()
                .min_w(px(0.))
                .truncate()
                .text_xs()
                .text_color(muted)
                .tooltip(move |window, cx| Tooltip::new(dest_tooltip.clone()).build(window, cx))
                .child(dest_text),
        )
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_1p5()
                .child(
                    Button::new("copy-continue")
                        .small()
                        .secondary()
                        .flex_1()
                        .min_w(px(0.))
                        .icon(SharedIconName::ArrowLeft)
                        .label("继续筛选")
                        .on_click(cx.listener(|state, _, _, cx| {
                            // 回到计划态：清掉逐文件结果，并强制异步刷新一次预览（目标目录内容已变化）
                            state.copy_results.clear();
                            let entity = cx.entity().clone();
                            defer_entity_action(cx, entity, |entity, cx| {
                                schedule_copy_preview_refresh(entity, true, cx);
                            });
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("copy-path")
                        .small()
                        .ghost()
                        .flex_1()
                        .min_w(px(0.))
                        .icon(SharedIconName::Copy)
                        .label("复制路径")
                        .on_click(cx.listener(move |state, _, _, cx| {
                            let text = clipboard_text.clone();
                            match copy_text_to_system_clipboard(&text) {
                                Ok(()) => state.set_status_message(format!("已复制路径：{text}")),
                                Err(e) => state.set_status_message(format!("复制路径失败：{e}")),
                            }
                            cx.notify();
                        })),
                ),
        )
}

/// 仅当目标目录已选择且非空时，计算「目标 / 当前目录名」最终位置展示文本。
fn final_location_path(dest: Option<&Path>, current_dir: Option<&Path>) -> Option<String> {
    let dest = dest.filter(|d| !d.as_os_str().is_empty())?;
    let dir_name = current_dir
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "当前文件夹".to_string());
    Some(dest.join(dir_name).display().to_string())
}

/// 计算「开始复制」禁用时的单行短原因（与 `start_copy` 保持同一判据）。
fn start_disabled_reason(
    dest: Option<&Path>,
    current_dir: Option<&Path>,
    scope: CopyScope,
    selected_count: usize,
    preview_files: usize,
) -> Option<String> {
    let Some(dest_path) = dest.filter(|d| !d.as_os_str().is_empty()) else {
        return Some("请先选择目标文件夹".to_string());
    };
    if let Some(err) = copy_dest_error(Some(dest_path), current_dir) {
        if let Some(cur) = current_dir {
            if dest_path == cur {
                return Some("目标不能是当前文件夹".to_string());
            }
            if dest_path.starts_with(cur) {
                return Some("目标不能在当前目录内".to_string());
            }
        }
        return Some(err);
    }
    if current_dir.is_none() {
        return Some("请先打开文件夹".to_string());
    }
    if preview_files == 0 {
        return Some(if scope == CopyScope::Selected && selected_count == 0 {
            "当前未选中照片".to_string()
        } else {
            "当前范围无照片".to_string()
        });
    }
    None
}

/// 完成态是否按警示语义呈现（取消或存在失败项 → `warning`；全成功且未取消 → `success`）。
fn done_is_warning(failed: usize, cancelled: bool) -> bool {
    cancelled || failed > 0
}

/// 失败行（已按主文件 stem 聚合）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct FailureRow {
    /// 展示名：优先非 RAW 的文件名
    name: String,
    /// 同 stem 有多个条目（配对的 RAW 也在结果里）→ 标注「+RAW」
    raw_pair: bool,
    /// 该 stem 的错误文案（优先非 RAW 条目的）
    error: String,
}

/// 把「每个计划条目一条」的结果聚合成「每张主照片一行」。
///
/// 为什么必须聚合：`copy_results` 里配对的 RAW 是独立条目，直接列会出现
/// `DSC_4281.JPG` 与 `DSC_4281.NEF` 两行，用户看到的是同一张照片的报错被算了两遍。
/// 同名不同扩展（JPG + RAW）本就该是一条。展示名优先取非 RAW 的那条。
fn failure_rows(results: &[(String, CopyOutcome)]) -> Vec<FailureRow> {
    let mut rows: Vec<FailureRow> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for (relative, outcome) in results {
        let CopyOutcome::Failed(error) = outcome else {
            continue;
        };
        let path = Path::new(relative);
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| relative.clone());
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| relative.clone());
        let is_raw = path
            .extension()
            .map(|e| ImageFormat::is_raw_extension(&e.to_string_lossy()))
            .unwrap_or(false);
        match index.get(&stem) {
            Some(&i) => {
                let row = &mut rows[i];
                // 同 stem 又出现一条 → 这是配对里的另一半，标「+RAW」
                row.raw_pair = true;
                if !is_raw {
                    row.name = name;
                    row.error = error.clone();
                }
            }
            None => {
                index.insert(stem, rows.len());
                rows.push(FailureRow {
                    name,
                    raw_pair: false,
                    error: error.clone(),
                });
            }
        }
    }
    rows
}

/// 字节数 → 人类可读（KB / MB / GB，1024 进制）。
fn human_bytes(bytes: u64) -> String {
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

/// 冲突 / 跳过摘要（纯函数，保留原有单测覆盖）。
#[cfg(test)]
fn plan_conflict_summary(conflicts: usize, skipped_same: usize) -> Option<String> {
    match (conflicts, skipped_same) {
        (0, 0) => None,
        (c, 0) => Some(format!("其中 {c} 个同名但内容不同，将另存为 _1")),
        (0, s) => Some(format!("其中 {s} 个内容相同，会跳过")),
        (c, s) => Some(format!(
            "其中 {c} 个同名但内容不同，将另存为 _1；{s} 个内容相同，会跳过"
        )),
    }
}

#[cfg(test)]
fn copy_preview_fingerprint_from(
    scan_generation: u64,
    scope: CopyScope,
    pair_raw: bool,
    display_order: &[usize],
) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = FNV_OFFSET;
    let mut mix = |v: u64| {
        hash ^= v;
        hash = hash.wrapping_mul(FNV_PRIME);
    };
    mix(scan_generation);
    mix(match scope {
        CopyScope::Selected => 1,
        CopyScope::VisibleRange => 2,
    });
    mix(u64::from(pair_raw));
    mix(display_order.len() as u64);
    for &i in display_order {
        mix(i as u64);
    }
    hash
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        CopyOutcome, CopyScope, copy_preview_fingerprint_from, done_is_warning, failure_rows,
        final_location_path, human_bytes, plan_conflict_summary, start_disabled_reason,
    };

    #[test]
    fn test_human_bytes_units() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(2048), "2 KB");
        assert_eq!(human_bytes(3 * 1024 * 1024), "3.0 MB");
        assert_eq!(human_bytes(2 * 1024 * 1024 * 1024), "2.00 GB");
    }

    #[test]
    fn test_failure_rows_merge_raw_pair_into_one_row() {
        let results = vec![
            (
                "DCIM/100CANON/DSC_1.JPG".to_string(),
                CopyOutcome::Failed("磁盘已满".to_string()),
            ),
            (
                "DCIM/100CANON/DSC_1.NEF".to_string(),
                CopyOutcome::Failed("RAW 读取失败".to_string()),
            ),
            (
                "DCIM/100CANON/DSC_2.JPG".to_string(),
                CopyOutcome::Copied("/dest/DCIM/100CANON/DSC_2.JPG".to_string()),
            ),
            (
                "DCIM/100CANON/DSC_3.JPG".to_string(),
                CopyOutcome::Skipped("/dest/DCIM/100CANON/DSC_3.JPG".to_string()),
            ),
        ];
        let rows = failure_rows(&results);
        assert_eq!(rows.len(), 1, "同一张照片的主文件与配对 RAW 应聚合成一行");
        assert_eq!(rows[0].name, "DSC_1.JPG");
        assert!(rows[0].raw_pair, "同 stem 配对出现应标 +RAW");
        assert_eq!(rows[0].error, "磁盘已满", "优先取主文件（非 RAW）的错误");
    }

    #[test]
    fn test_copy_preview_fingerprint_tracks_scope_and_visible_order() {
        let base = copy_preview_fingerprint_from(1, CopyScope::VisibleRange, false, &[0, 1, 2]);
        // 可见序列变了 → 指纹变（筛选 / 排序变化的判据）
        let reordered =
            copy_preview_fingerprint_from(1, CopyScope::VisibleRange, false, &[2, 1, 0]);
        assert_ne!(base, reordered);
        // 数量一样但内容不同也要能区分
        let swapped = copy_preview_fingerprint_from(1, CopyScope::VisibleRange, false, &[0, 1, 3]);
        assert_ne!(base, swapped);
        // 范围 / 配对口径 / 扫描世代各自变化都要换指纹
        assert_ne!(
            base,
            copy_preview_fingerprint_from(1, CopyScope::Selected, false, &[0, 1, 2])
        );
        assert_ne!(
            base,
            copy_preview_fingerprint_from(1, CopyScope::VisibleRange, true, &[0, 1, 2])
        );
        assert_ne!(
            base,
            copy_preview_fingerprint_from(2, CopyScope::VisibleRange, false, &[0, 1, 2])
        );
        // 同一输入必须稳定（否则渲染期会反复触发刷新）
        assert_eq!(
            base,
            copy_preview_fingerprint_from(1, CopyScope::VisibleRange, false, &[0, 1, 2])
        );
    }

    /// 计划摘要里的冲突行：三种组合都要说人话，全 0 时不显示这一行。
    #[test]
    fn test_plan_conflict_summary_speaks_only_when_present() {
        assert_eq!(plan_conflict_summary(0, 0), None, "无冲突无跳过 → 不显示");
        assert_eq!(
            plan_conflict_summary(2, 0).as_deref(),
            Some("其中 2 个同名但内容不同，将另存为 _1")
        );
        assert_eq!(
            plan_conflict_summary(0, 3).as_deref(),
            Some("其中 3 个内容相同，会跳过")
        );
        assert_eq!(
            plan_conflict_summary(2, 3).as_deref(),
            Some("其中 2 个同名但内容不同，将另存为 _1；3 个内容相同，会跳过")
        );
    }

    #[test]
    fn test_final_location_path_only_when_dest_selected() {
        let cur = Path::new("/photos/2026-spring");
        let dest = Path::new("/backup");
        assert_eq!(final_location_path(None, Some(cur)), None);
        assert_eq!(final_location_path(Some(Path::new("")), Some(cur)), None);
        assert_eq!(
            final_location_path(Some(dest), Some(cur)).as_deref(),
            Some("/backup/2026-spring")
        );
        assert_eq!(
            final_location_path(Some(dest), None).as_deref(),
            Some("/backup/当前文件夹")
        );
    }

    #[test]
    fn test_start_disabled_reason_concise_and_accurate() {
        let cur = Path::new("/photos/trip");
        let nested = Path::new("/photos/trip/keep");
        let dest = Path::new("/backup");

        assert_eq!(
            start_disabled_reason(None, Some(cur), CopyScope::VisibleRange, 0, 5).as_deref(),
            Some("请先选择目标文件夹")
        );
        assert_eq!(
            start_disabled_reason(Some(cur), Some(cur), CopyScope::VisibleRange, 0, 5).as_deref(),
            Some("目标不能是当前文件夹")
        );
        assert_eq!(
            start_disabled_reason(Some(nested), Some(cur), CopyScope::VisibleRange, 0, 5)
                .as_deref(),
            Some("目标不能在当前目录内")
        );
        assert_eq!(
            start_disabled_reason(Some(dest), None, CopyScope::VisibleRange, 0, 5).as_deref(),
            Some("请先打开文件夹")
        );
        assert_eq!(
            start_disabled_reason(Some(dest), Some(cur), CopyScope::Selected, 0, 0).as_deref(),
            Some("当前未选中照片")
        );
        assert_eq!(
            start_disabled_reason(Some(dest), Some(cur), CopyScope::VisibleRange, 0, 0).as_deref(),
            Some("当前范围无照片")
        );
        assert_eq!(
            start_disabled_reason(Some(dest), Some(cur), CopyScope::VisibleRange, 0, 3),
            None
        );
    }

    #[test]
    fn test_done_is_warning_when_cancelled_or_failed() {
        assert!(!done_is_warning(0, false), "全成功且未取消应走 success");
        assert!(done_is_warning(1, false), "存在失败项应走 warning");
        assert!(done_is_warning(0, true), "已取消应走 warning");
        assert!(done_is_warning(2, true), "取消且含失败应走 warning");
    }
}
