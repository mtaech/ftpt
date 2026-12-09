//! 标记（评分 / 色标 / 旗标）、批量文件操作（复制 / 移动 / 重命名 / 删除）与右键菜单分发。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use gpui_kit::{App, Context, Entity, Window};
use photo_domain::{CaptureMeta, ColorLabel, FilterCriteria, Flag, Rating, XmpMetadata};
use photo_engine::scanner;

use crate::image::source_file_of;

use super::super::app_state::{ActiveDialog, AppState, ViewMode};
use super::clipboard::{copy_image_to_clipboard, copy_text_to_system_clipboard};
use super::recognize::start_recognition;
use super::scan::start_scan;

/// 统一落盘 XMP 标记（评分 / 色标 / 旗标）：先更新内存，再单事务批量写入 `folder_db.xmp_meta`。
fn apply_xmp_mark_with_db(
    items: &mut [CaptureMeta],
    folder_db: Option<&photo_engine::folder_db::FolderDb>,
    indices: &[usize],
    update_meta: impl Fn(&mut CaptureMeta),
    update_xmp: impl FnMut(&mut XmpMetadata),
) {
    let mut paths: Vec<PathBuf> = Vec::with_capacity(indices.len());
    for &idx in indices {
        if let Some(item) = items.get_mut(idx) {
            update_meta(item);
            paths.push(PathBuf::from(&item.primary_path));
        }
    }
    if let Some(db) = folder_db
        && !paths.is_empty()
    {
        let path_refs: Vec<&Path> = paths.iter().map(|p| p.as_path()).collect();
        if let Err(e) = db.update_xmp_batch(&path_refs, update_xmp) {
            tracing::warn!("批量写入 XMP 标记失败（{} 条）: {e}", path_refs.len());
        }
    }
}

/// 统一落盘 XMP 标记并重算派生管线。
fn apply_xmp_mark_indices(
    state: &mut AppState,
    indices: &[usize],
    update_meta: impl Fn(&mut CaptureMeta),
    update_xmp: impl FnMut(&mut XmpMetadata),
) {
    apply_xmp_mark_with_db(
        &mut state.items,
        state.folder_db.as_ref(),
        indices,
        update_meta,
        update_xmp,
    );
    state.recompute_pipeline();
}

/// 乐观修改评分
pub fn set_rating(state: &mut AppState, rating: Rating) {
    let advance = if rating != Rating::None {
        state.auto_advance_target()
    } else {
        None
    };
    let indices = state.mark_indices();
    apply_xmp_mark_indices(
        state,
        &indices,
        |item| item.rating = rating,
        |xmp| xmp.set_rating(rating),
    );
    state.apply_auto_advance(advance);
}

/// 乐观修改色标
pub fn set_color_label(state: &mut AppState, label: ColorLabel) {
    let advance = if label != ColorLabel::None {
        state.auto_advance_target()
    } else {
        None
    };
    let indices = state.mark_indices();
    apply_xmp_mark_indices(
        state,
        &indices,
        |item| item.color_label = label,
        |xmp| xmp.set_color_label(label),
    );
    state.apply_auto_advance(advance);
}

/// 乐观修改旗标
pub fn set_flag(state: &mut AppState, flag: Option<Flag>) {
    let advance = if flag.is_some() {
        state.auto_advance_target()
    } else {
        None
    };
    let indices = state.mark_indices();
    apply_xmp_mark_indices(
        state,
        &indices,
        |item| item.flag = flag,
        |xmp| xmp.set_flag(flag),
    );
    state.apply_auto_advance(advance);
}

/// 对指定路径列表批量设置旗标
pub fn set_flag_for_paths(state: &mut AppState, paths: &[String], flag: Option<Flag>) {
    let path_set: HashSet<&str> = paths.iter().map(|s| s.as_str()).collect();
    let indices: Vec<usize> = state
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| path_set.contains(item.primary_path.as_str()))
        .map(|(i, _)| i)
        .collect();
    apply_xmp_mark_indices(
        state,
        &indices,
        |item| item.flag = flag,
        |xmp| xmp.set_flag(flag),
    );
}

/// 归一化关键词列表：去首尾空白、去空串、保序去重。
pub fn normalize_keywords(keywords: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(keywords.len());
    let mut seen: HashSet<String> = HashSet::new();
    for raw in keywords {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

/// 将关键词写入内存 `CaptureMeta` 与 `FolderDb`（纯数据路径，供单测直接校验）。
fn apply_keywords_with_db(
    items: &mut [CaptureMeta],
    folder_db: Option<&photo_engine::folder_db::FolderDb>,
    indices: &[usize],
    mut transform: impl FnMut(&[String]) -> Vec<String>,
) -> usize {
    let mut updated = 0usize;
    for &idx in indices {
        let Some(item) = items.get_mut(idx) else {
            continue;
        };
        let next = normalize_keywords(&transform(&item.keywords));
        if item.keywords == next {
            continue;
        }
        item.keywords = next.clone();
        if let Some(db) = folder_db
            && let Err(e) = db.set_keywords(&item.primary_path, &next)
        {
            tracing::warn!("写入关键词失败 {}: {e}", item.primary_path);
        }
        updated += 1;
    }
    updated
}

/// 乐观全量替换选中照片（或当前主选照片）的关键词并落盘 `FolderDb::set_keywords`。
pub fn set_keywords(state: &mut AppState, keywords: Vec<String>) {
    let normalized = normalize_keywords(&keywords);
    let indices = state.mark_indices();
    if indices.is_empty() {
        return;
    }
    let updated = apply_keywords_with_db(
        &mut state.items,
        state.folder_db.as_ref(),
        &indices,
        |_| normalized.clone(),
    );
    if updated > 0 {
        state.recompute_pipeline();
        if updated > 1 {
            state.set_status_message(format!("已为 {updated} 张照片更新关键词"));
        } else {
            state.set_status_message("已更新关键词");
        }
    }
}

impl AppState {
    /// 全量替换当前标记目标的关键词并持久化至 `folder_db`。
    pub fn set_keywords(&mut self, keywords: Vec<String>) {
        set_keywords(self, keywords);
    }

    /// 向当前标记目标追加一个或多个关键词（支持逗号/顿号分隔；多选时保留各自原有关键词）。
    pub fn add_keyword(&mut self, raw: &str) -> bool {
        let to_add: Vec<String> = raw
            .split([',', '，', '、'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if to_add.is_empty() {
            return false;
        }
        let indices = self.mark_indices();
        if indices.is_empty() {
            return false;
        }
        let updated = apply_keywords_with_db(
            &mut self.items,
            self.folder_db.as_ref(),
            &indices,
            |cur| {
                let mut next = cur.to_vec();
                for kw in &to_add {
                    if !next.iter().any(|existing| existing == kw) {
                        next.push(kw.clone());
                    }
                }
                next
            },
        );
        if updated > 0 {
            self.recompute_pipeline();
            let summary = to_add.join(" / ");
            if updated > 1 {
                self.set_status_message(format!("已为 {updated} 张照片添加关键词：{summary}"));
            } else {
                self.set_status_message(format!("已添加关键词：{summary}"));
            }
            true
        } else {
            false
        }
    }

    /// 从当前标记目标移除指定关键词并持久化至 `folder_db`。
    pub fn remove_keyword(&mut self, keyword: &str) -> bool {
        let target = keyword.trim();
        if target.is_empty() {
            return false;
        }
        let indices = self.mark_indices();
        if indices.is_empty() {
            return false;
        }
        let updated = apply_keywords_with_db(
            &mut self.items,
            self.folder_db.as_ref(),
            &indices,
            |cur| cur.iter().filter(|k| k.as_str() != target).cloned().collect(),
        );
        if updated > 0 {
            self.recompute_pipeline();
            if updated > 1 {
                self.set_status_message(format!("已从 {updated} 张照片移除关键词：{target}"));
            } else {
                self.set_status_message(format!("已移除关键词：{target}"));
            }
            true
        } else {
            false
        }
    }
}

// ── 批量操作（复制 / 移动 / 重命名 / 删除）──

/// 批量操作的作用域快照（当前目录 + 递归开关 + 卡上跳过 RAW 开关 + 可见顺序里的主文件路径）。
fn batch_scope(state: &AppState) -> Option<(PathBuf, bool, bool, HashSet<String>)> {
    let dir = state.current_dir.clone()?;
    let paths: HashSet<String> = state
        .display_order
        .iter()
        .filter_map(|&i| state.items.get(i))
        .map(|m| m.primary_path.clone())
        .collect();
    if paths.is_empty() {
        return None;
    }
    Some((dir, state.scan_recursive, state.scan_skip_raw, paths))
}

/// 批量复制 / 移动到目标目录 / 删除到回收站（左栏批量面板 + 确认弹窗）。
///
/// 逐文件撤销记录写进 op_journal（Ctrl+Z 的依据）；状态栏报真实成功/失败计数，
/// 失败原因落日志；最后重扫让列表反映磁盘现状。
pub fn start_batch_op(
    state_entity: Entity<AppState>,
    op_type: photo_domain::BatchOpType,
    target_dir: Option<PathBuf>,
    cx: &mut App,
) {
    let (verb, undo_hint) = match op_type {
        photo_domain::BatchOpType::Copy => ("复制", "Ctrl+Z 可撤销"),
        photo_domain::BatchOpType::Move => ("移动", "Ctrl+Z 可撤销"),
        photo_domain::BatchOpType::Delete => ("删除到回收站", "Ctrl+Z 可从回收站恢复"),
    };

    let Some((dir, recursive, skip_raw, paths)) = state_entity.update(cx, |state, cx| {
        if state.is_scanning {
            let msg = "正在扫描，暂不执行批量操作".to_string();
            state.batch_result = Some(msg.clone());
            state.set_status_message(msg);
            cx.notify();
            return None;
        }
        let scope = batch_scope(state);
        if scope.is_none() {
            let msg = "批量操作失败：当前没有可操作的照片".to_string();
            state.batch_result = Some(msg.clone());
            state.set_status_message(msg);
            cx.notify();
        }
        scope
    }) else {
        return;
    };

    let entity = state_entity.clone();
    let rescan_dir = dir.clone();
    cx.spawn(async move |async_cx: &mut gpui_kit::AsyncApp| {
        let result = async_cx
            .background_executor()
            .spawn(async move {
                // 与视图同口径的扫描选项：卡上视图本就不含 RAW，批量操作也不必扫它们
                let filter = FilterCriteria::default();
                let options = scanner::ScanOptions { skip_raw };
                let captures = if recursive {
                    scanner::scan_directory_recursive_with(&dir, &filter, None, options)
                } else {
                    scanner::scan_directory_with(&dir, &filter, None, options)
                };
                let captures = match captures {
                    Ok(c) => c,
                    Err(e) => return Err(e),
                };
                let indices = photo_engine::batch_ops::select_by_paths(&captures, &paths);
                if indices.is_empty() {
                    return Ok(None);
                }
                Ok(Some(photo_engine::batch_ops::execute_journaled(
                    &captures,
                    &indices,
                    op_type,
                    target_dir.as_deref(),
                    |_, _| {},
                )))
            })
            .await;

        let _ = async_cx.update(|cx| {
            let done = entity.update(cx, |state, cx| {
                match result {
                    Ok(Some(outcome)) => {
                        if !outcome.undo_ops.is_empty() {
                            state.op_journal.record(outcome.undo_ops);
                        }
                        let failures: Vec<String> = outcome
                            .results
                            .iter()
                            .filter_map(|r| r.as_ref().err().cloned())
                            .collect();
                        for f in failures.iter().take(3) {
                            tracing::warn!("批量{verb}失败: {f}");
                        }
                        if outcome.fail_count == 0 {
                            let mut msg =
                                format!("批量{verb}完成：{} 项（{undo_hint}）", outcome.ok_count);
                            if outcome.not_undoable > 0 {
                                msg.push_str(&format!(
                                    "；其中 {} 项无法从回收站恢复，请到系统回收站手动处理",
                                    outcome.not_undoable
                                ));
                            }
                            state.batch_result = Some(msg.clone());
                            state.set_status_message(msg);
                        } else {
                            let msg = format!(
                                "批量{verb}：成功 {} 项、失败 {} 项（{}）",
                                outcome.ok_count,
                                outcome.fail_count,
                                failures.first().cloned().unwrap_or_default()
                            );
                            state.batch_result = Some(msg.clone());
                            state.set_status_message(msg);
                        }
                    }
                    Ok(None) => state.set_status_message(format!(
                        "批量{verb}失败：当前可见的照片已不在磁盘上，请重扫后再试"
                    )),
                    Err(e) => state.set_status_message(format!("批量{verb}失败：{e}")),
                }
                cx.notify();
                true
            });
            if done {
                start_scan(entity.clone(), rescan_dir, recursive, cx);
            }
        });
    })
    .detach();
}

/// 批量重命名（模板模式；命名模板渲染 + 逐文件撤销记录）。
pub fn start_batch_rename(state_entity: Entity<AppState>, template: String, cx: &mut App) {
    let template = template.trim().to_string();
    let Some((dir, recursive, skip_raw, jobs)) = state_entity.update(cx, |state, cx| {
        if state.is_scanning {
            let msg = "正在扫描，暂不执行批量重命名".to_string();
            state.batch_result = Some(msg.clone());
            state.set_status_message(msg);
            cx.notify();
            return None;
        }
        if template.is_empty() {
            let msg = "重命名失败：模板为空（请填 {name}_{seq} 这类模板）".to_string();
            state.batch_result = Some(msg.clone());
            state.set_status_message(msg);
            cx.notify();
            return None;
        }
        let dir = state.current_dir.clone()?;
        let jobs: HashMap<String, photo_engine::template::NameTemplateContext> = state
            .display_order
            .iter()
            .filter_map(|&i| state.items.get(i))
            .map(|m| {
                (
                    m.primary_path.clone(),
                    photo_engine::template::NameTemplateContext {
                        name: m.base_name.clone(),
                        species: m.taxon_name.clone(),
                        date: m.date_taken.clone(),
                        camera: m.camera_model.clone(),
                        seq: 0,
                    },
                )
            })
            .collect();
        if jobs.is_empty() {
            let msg = "重命名失败：当前没有可操作的照片".to_string();
            state.batch_result = Some(msg.clone());
            state.set_status_message(msg);
            cx.notify();
            return None;
        }
        Some((dir, state.scan_recursive, state.scan_skip_raw, jobs))
    }) else {
        return;
    };

    let entity = state_entity.clone();
    let rescan_dir = dir.clone();
    cx.spawn(async move |async_cx: &mut gpui_kit::AsyncApp| {
        let result = async_cx
            .background_executor()
            .spawn(async move {
                // 与视图同口径的扫描选项（同上）
                let filter = FilterCriteria::default();
                let options = scanner::ScanOptions { skip_raw };
                let captures = if recursive {
                    scanner::scan_directory_recursive_with(&dir, &filter, None, options)
                } else {
                    scanner::scan_directory_with(&dir, &filter, None, options)
                };
                let captures = match captures {
                    Ok(c) => c,
                    Err(e) => return Err(e),
                };
                let path_set: HashSet<String> = jobs.keys().cloned().collect();
                let indices = photo_engine::batch_ops::select_by_paths(&captures, &path_set);
                if indices.is_empty() {
                    return Ok(None);
                }
                let caps: Vec<&photo_domain::Capture> =
                    indices.iter().filter_map(|&i| captures.get(i)).collect();
                let outcome = photo_engine::ops::rename_captures_templated_journaled(
                    &caps,
                    &template,
                    1,
                    |cap: &photo_domain::Capture| {
                        let key = cap
                            .source_files
                            .get(cap.primary_index)
                            .map(|f| f.path.to_string_lossy().to_string())
                            .unwrap_or_default();
                        jobs.get(&key).cloned().unwrap_or_else(|| {
                            photo_engine::template::NameTemplateContext {
                                name: cap.base_name.clone(),
                                ..Default::default()
                            }
                        })
                    },
                );
                Ok(Some(outcome))
            })
            .await;

        let _ = async_cx.update(|cx| {
            let done = entity.update(cx, |state, cx| {
                match result {
                    Ok(Some(outcome)) => {
                        if !outcome.undo_ops.is_empty() {
                            state.op_journal.record(outcome.undo_ops);
                        }
                        let msg = if outcome.fail_count == 0 {
                            format!(
                                "批量重命名完成：{} 个文件（Ctrl+Z 可撤销）",
                                outcome.ok_count
                            )
                        } else {
                            let first = outcome
                                .results
                                .iter()
                                .find_map(|(_, r)| r.as_ref().err().map(|e| e.to_string()))
                                .unwrap_or_default();
                            tracing::warn!("批量重命名失败 {first}");
                            format!(
                                "批量重命名：成功 {} 个文件、失败 {} 个（{first}）",
                                outcome.ok_count, outcome.fail_count
                            )
                        };
                        state.batch_result = Some(msg.clone());
                        state.set_status_message(msg);
                    }
                    Ok(None) => state.set_status_message(
                        "重命名失败：当前可见的照片已不在磁盘上，请重扫后再试",
                    ),
                    Err(e) => state.set_status_message(format!("重命名失败：{e}")),
                }
                cx.notify();
                true
            });
            if done {
                start_scan(entity.clone(), rescan_dir, recursive, cx);
            }
        });
    })
    .detach();
}

/// 右键菜单项的执行入口（菜单点击与回车都走这里，§13.4）。
///
/// 先把右键命中的照片**选中**——后面每个动作（旗标/评分/识别/复制）都作用在选中集上，
/// 与键盘快捷键共用同一套语义，不另造一条路径。
pub fn apply_context_menu_action(
    state_entity: Entity<AppState>,
    action: crate::model::context_menu::ContextMenuAction,
    target: String,
    cx: &mut App,
) {
    use crate::model::context_menu::ContextMenuAction as A;

    let found = state_entity.update(cx, |state, cx| {
        let idx = state.items.iter().position(|m| m.primary_path == target);
        if let Some(idx) = idx {
            state.focus_selection_on(idx);
        }
        cx.notify();
        idx.is_some()
    });
    if !found {
        state_entity.update(cx, |state, cx| {
            state.set_status_message("该照片已不在当前目录（可能刚被移动或删除）");
            cx.notify();
        });
        return;
    }

    match action {
        A::OpenPreview => {
            state_entity.update(cx, |state, cx| {
                state.view_mode = ViewMode::Preview;
                cx.notify();
            });
        }
        A::CopyImage => {
            let (manager, source, params) = state_entity.update(cx, |state, _| {
                state.flush_adjustments();
                let source = state
                    .items
                    .iter()
                    .find(|m| m.primary_path == target)
                    .and_then(source_file_of);
                let params = if state.adjust_path.as_deref() == Some(target.as_str()) {
                    let mut p = state.adjust;
                    if state.crop_mode {
                        p.crop = state.crop_draft;
                    }
                    p
                } else {
                    super::preview::load_adjustments(state, &target)
                };
                (state.image_manager.clone(), source, params)
            });
            match source {
                Some(source) => {
                    copy_image_to_clipboard(state_entity.clone(), manager, source, params, cx)
                }
                None => state_entity.update(cx, |state, cx| {
                    state.set_status_message("复制失败：这张照片没有可解码的源文件");
                    cx.notify();
                }),
            }
        }
        A::CopyPath => {
            let paths = state_entity.update(cx, |state, _| state.context_menu_paths(&target));
            let text = paths.join("\n");
            let result = copy_text_to_system_clipboard(&text);
            state_entity.update(cx, |state, cx| {
                match result {
                    Ok(()) if paths.len() > 1 => state
                        .set_status_message(format!("已复制 {} 个路径到剪贴板", paths.len())),
                    Ok(()) => state.set_status_message(format!("已复制路径到剪贴板：{text}")),
                    Err(e) => state.set_status_message(format!("复制路径失败：{e}")),
                }
                cx.notify();
            });
        }
        A::OpenFolder => {
            let parent = Path::new(&target).parent().map(|p| p.to_path_buf());
            match parent {
                Some(dir) => {
                    let result = open::that(&dir);
                    state_entity.update(cx, |state, cx| {
                        if let Err(e) = result {
                            state.set_status_message(format!("打开文件夹失败：{e}"));
                        }
                        cx.notify();
                    });
                }
                None => state_entity.update(cx, |state, cx| {
                    state.set_status_message("打开文件夹失败：拿不到父目录");
                    cx.notify();
                }),
            }
        }
        A::SetPick => state_entity.update(cx, |state, cx| {
            set_flag(state, Some(Flag::Pick));
            state.set_status_message("已标识为 Pick");
            cx.notify();
        }),
        A::SetReject => state_entity.update(cx, |state, cx| {
            set_flag(state, Some(Flag::Reject));
            state.set_status_message("已标为 Reject");
            cx.notify();
        }),
        A::ClearFlag => state_entity.update(cx, |state, cx| {
            set_flag(state, None);
            state.set_status_message("已清除旗标");
            cx.notify();
        }),
        A::RateFive => state_entity.update(cx, |state, cx| {
            set_rating(state, Rating::Five);
            state.set_status_message("已评 5 星");
            cx.notify();
        }),
        A::Recognize => start_recognition(state_entity, false, false, cx),
        A::MoveToTrash => {
            state_entity.update(cx, |state, cx| {
                if state.try_open_dialog(ActiveDialog::DeleteConfirm) {
                    cx.notify();
                }
            });
        }
        A::DeleteSubject(subj_idx) => {
            state_entity.update(cx, |state, cx| {
                crate::state::review_ops::delete_subject(state, subj_idx, cx);
            });
        }
    }
}

/// 选批量移动/复制的目标目录（系统目录对话框；取消则维持原状）。
pub fn pick_batch_target_dir(
    op_type: photo_domain::BatchOpType,
    window: &mut Window,
    cx: &mut Context<AppState>,
) {
    super::super::folder_picker::pick_folder_async(window, cx, move |entity, _window, cx, path| {
        entity.update(cx, |state, cx| {
            if state.try_open_dialog(ActiveDialog::BatchConfirm(op_type)) {
                state.batch_target_dir = Some(path.clone());
                cx.notify();
            }
        });
    });
}

/// 删除指定路径列表到回收站（重复检测弹窗的「其余移入回收站」、Delete 键确认后）。
pub fn delete_paths(state_entity: Entity<AppState>, paths: Vec<PathBuf>, cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    let (current_dir, recursive) = {
        let state = state_entity.read(cx);
        (state.current_dir.clone(), state.scan_recursive)
    };

    let rescan_dir = current_dir.clone();
    cx.spawn(async move |async_cx| {
        let (ok, undo_ops, failures, not_undoable) = async_cx
            .background_executor()
            .spawn(async move {
                let mut ok = 0usize;
                let mut undo_ops = Vec::new();
                let mut failures = Vec::new();
                let mut not_undoable = 0usize;
                for p in &paths {
                    match photo_engine::ops::delete_file_to_trash(p) {
                        Ok(Some(item)) => {
                            ok += 1;
                            undo_ops.push(photo_engine::undo::UndoOp::Trash {
                                original: p.clone(),
                                item,
                            });
                        }
                        Ok(None) => {
                            ok += 1;
                            not_undoable += 1;
                        }
                        Err(e) => failures.push(format!(
                            "{}: {e}",
                            p.file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_else(|| p.display().to_string())
                        )),
                    }
                }
                (ok, undo_ops, failures, not_undoable)
            })
            .await;

        let _ = async_cx.update(|cx| {
            let _ = state_entity.update(cx, |state, cx| {
                if !undo_ops.is_empty() {
                    state.op_journal.record(undo_ops);
                }
                for f in failures.iter().take(3) {
                    tracing::warn!("删除到回收站失败: {f}");
                }
                let msg = if failures.is_empty() {
                    let mut m = format!("已删除 {ok} 项到回收站（Ctrl+Z 可恢复）");
                    if not_undoable > 0 {
                        m.push_str(&format!(
                            "；其中 {not_undoable} 项无法从回收站恢复，请到系统回收站手动处理"
                        ));
                    }
                    m
                } else {
                    format!(
                        "删除到回收站：成功 {ok} 项、失败 {} 项（{}）",
                        failures.len(),
                        failures.first().cloned().unwrap_or_default()
                    )
                };
                state.batch_result = Some(msg.clone());
                state.set_status_message(msg);
                cx.notify();
            });
        });
        // 重扫必须在上面的 update 之外启动：start_scan 自己会 update 同一个实体
        if let Some(dir) = rescan_dir {
            let _ = async_cx.update(|cx| {
                start_scan(state_entity.clone(), dir, recursive, cx);
            });
        }
    })
    .detach();
}

/// 删除选中项到回收站（§5.2）
pub fn delete_selected_to_trash(state_entity: Entity<AppState>, cx: &mut App) {
    let paths: Vec<PathBuf> = state_entity.update(cx, |state, _| {
        let indices = state.mark_indices();
        indices
            .iter()
            .filter_map(|&i| state.items.get(i).map(|m| PathBuf::from(&m.primary_path)))
            .collect()
    });

    delete_paths(state_entity, paths, cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use photo_domain::{Capture, ImageFormat, SourceFile};
    use photo_engine::folder_db::FolderDb;

    fn make_items(dir: &Path, names: &[&str]) -> Vec<CaptureMeta> {
        names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let p = dir.join(name);
                let cap = Capture {
                    base_name: name.trim_end_matches(".jpg").to_string(),
                    source_files: vec![SourceFile {
                        path: p,
                        format: ImageFormat::Jpeg,
                        file_size: Some(10),
                    }],
                    primary_index: 0,
                };
                CaptureMeta::from_capture(&cap, i)
            })
            .collect()
    }

    #[test]
    fn test_batch_xmp_marks_persist_and_preserve_other_fields() {
        let base = std::env::temp_dir().join(format!("ftpt-batch-xmp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let db = FolderDb::open_in_dir(&base).expect("开 folder_db");
        let mut items = make_items(&base, &["a.jpg", "b.jpg", "c.jpg"]);

        apply_xmp_mark_with_db(
            &mut items,
            Some(&db),
            &[0, 1],
            |item| item.rating = Rating::Five,
            |xmp| xmp.set_rating(Rating::Five),
        );
        apply_xmp_mark_with_db(
            &mut items,
            Some(&db),
            &[0, 1],
            |item| item.color_label = ColorLabel::Blue,
            |xmp| xmp.set_color_label(ColorLabel::Blue),
        );
        apply_xmp_mark_with_db(
            &mut items,
            Some(&db),
            &[0, 1],
            |item| item.flag = Some(Flag::Pick),
            |xmp| xmp.set_flag(Some(Flag::Pick)),
        );
        apply_xmp_mark_with_db(
            &mut items,
            Some(&db),
            &[1],
            |item| item.flag = Some(Flag::Reject),
            |xmp| xmp.set_flag(Some(Flag::Reject)),
        );

        assert_eq!(items[0].rating, Rating::Five);
        assert_eq!(items[0].color_label, ColorLabel::Blue);
        assert_eq!(items[0].flag, Some(Flag::Pick));
        assert_eq!(items[1].rating, Rating::Five);
        assert_eq!(items[1].color_label, ColorLabel::Blue);
        assert_eq!(items[1].flag, Some(Flag::Reject));
        assert_eq!(items[2].rating, Rating::None);

        let xmp0 = db.get_xmp(&base.join("a.jpg")).unwrap().unwrap();
        assert_eq!(xmp0.rating(), Rating::Five);
        assert_eq!(xmp0.color_label(), ColorLabel::Blue);
        assert_eq!(xmp0.flag(), Some(Flag::Pick));

        let xmp1 = db.get_xmp(&base.join("b.jpg")).unwrap().unwrap();
        assert_eq!(xmp1.rating(), Rating::Five);
        assert_eq!(xmp1.color_label(), ColorLabel::Blue);
        assert_eq!(xmp1.flag(), Some(Flag::Reject));
        assert!(db.get_xmp(&base.join("c.jpg")).unwrap().is_none());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_keywords_persist_normalize_and_preserve_per_item() {
        let base = std::env::temp_dir().join(format!("ftpt-batch-kw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let db = FolderDb::open_in_dir(&base).expect("开 folder_db");
        let mut items = make_items(&base, &["a.jpg", "b.jpg"]);

        let updated = apply_keywords_with_db(&mut items, Some(&db), &[0, 1], |_| {
            vec![
                " 飞版 ".to_string(),
                "".to_string(),
                "水倒影".to_string(),
                "飞版".to_string(),
            ]
        });
        assert_eq!(updated, 2);
        assert_eq!(items[0].keywords, vec!["飞版", "水倒影"]);
        assert_eq!(items[1].keywords, vec!["飞版", "水倒影"]);

        // 单独给 b.jpg 追加「觅食」，不动 a.jpg
        let added = apply_keywords_with_db(&mut items, Some(&db), &[1], |cur| {
            let mut next = cur.to_vec();
            next.push("觅食".to_string());
            next
        });
        assert_eq!(added, 1);
        assert_eq!(items[0].keywords, vec!["飞版", "水倒影"]);
        assert_eq!(items[1].keywords, vec!["飞版", "水倒影", "觅食"]);

        // 单独从 a.jpg 移除「水倒影」
        let removed = apply_keywords_with_db(&mut items, Some(&db), &[0], |cur| {
            cur.iter().filter(|k| k.as_str() != "水倒影").cloned().collect()
        });
        assert_eq!(removed, 1);
        assert_eq!(items[0].keywords, vec!["飞版"]);

        // 读回 FolderDb 验证持久化一致
        let persisted = db.all_keywords().expect("读 keywords 表");
        assert_eq!(
            persisted.get(&items[0].primary_path).map(Vec::as_slice),
            Some(&["飞版".to_string()][..])
        );
        let b_kws = persisted.get(&items[1].primary_path).unwrap();
        assert_eq!(b_kws.len(), 3);
        assert!(b_kws.contains(&"飞版".to_string()));
        assert!(b_kws.contains(&"水倒影".to_string()));
        assert!(b_kws.contains(&"觅食".to_string()));

        let _ = std::fs::remove_dir_all(&base);
    }
}
