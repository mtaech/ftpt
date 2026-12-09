//! 群鸟多主体校核台引擎桥（§6.3、§6.4、§6.5）。
//!
//! 单拆模块避免与 `engine_ops.rs` 耦合，封装全部校核写盘、撤销联动、名录搜索与后台裁片加载：
//! - `pick_subject_candidate`：点选 Top-5 / 按 1–5 键改判 → `Picked` + `verified = true`
//! - `set_subject_manual_taxon`：名录搜索手定物种 → `Manual` + `verified = true`
//! - `confirm_subject`：置 `verified = true` 并自动跳下一只待复核主体
//! - `delete_subject`：删除误检主体（压入 `UndoOp::Recognition`，`Ctrl+Z` 可撤销）
//! - `refresh_recognition_after_undo`：`Undo` 执行 `UndoOp::Recognition` 后即时刷新 `CaptureMeta` 与 `global_db`
//! - `schedule_catalog_search` / `run_catalog_search_now` / `search_catalog_sync`：名录模糊搜索（防空 + 去抖）
//! - `request_subject_crop` / `request_cluster_crops`：复用 2560 母版后台加载主裁片与聚合裁片墙

use std::path::Path;
use std::time::Duration;

use gpui_kit::{Context, WeakEntity};
use photo_domain::{Recognition, TaxonMatch};
use photo_engine::global_db::SpeciesRow;
use photo_engine::undo::{UndoOp, UndoOutcome};
use photo_recognize::CatalogDb;

use crate::image::{CLUSTER_CROP_MAX_EDGE, SUBJECT_CROP_MAX_EDGE, source_file_of};
use crate::model::adjust::rel_path_of;
use crate::model::subject_review::{aggregate_subjects_by_species, next_review_subject};

use super::app_state::{AppState, data_root};

/// 读取当前主选中照片的 `(item_idx, rel_path, 完整 Recognition)`。
fn load_current_recognition(state: &AppState) -> Result<(usize, String, Recognition), String> {
    let item_idx = state
        .primary_selected_index()
        .ok_or_else(|| "未选中照片".to_string())?;
    let meta = state
        .items
        .get(item_idx)
        .ok_or_else(|| "选中照片不存在".to_string())?;
    let dir = state
        .current_dir
        .as_ref()
        .ok_or_else(|| "未打开目录".to_string())?;
    let rel_path = rel_path_of(dir, Path::new(&meta.primary_path))
        .ok_or_else(|| "无法计算照片相对路径".to_string())?;
    let db = state
        .folder_db
        .as_ref()
        .ok_or_else(|| "文件夹数据库未就绪".to_string())?;
    let rec = db
        .get_recognition(&rel_path)
        .map_err(|e| format!("读取识别记录失败: {e}"))?
        .ok_or_else(|| "当前照片尚无识别记录".to_string())?;
    Ok((item_idx, rel_path, rec))
}

/// 统一落盘与同步：`folder_db` → `global_db` → 内存 `CaptureMeta` → `OpJournal` → 派生管线。
fn commit_recognition_edit(
    state: &mut AppState,
    item_idx: usize,
    rel_path: &str,
    before: Recognition,
    after: Recognition,
) -> Result<(), String> {
    let db = state
        .folder_db
        .as_ref()
        .ok_or_else(|| "文件夹数据库未就绪".to_string())?;
    db.upsert_recognition(rel_path, &after)
        .map_err(|e| format!("写入识别记录失败: {e}"))?;

    // 同步全局物种索引（统计页 / eBird 自动跟随；始终按直接父目录归属，避免递归重复计数）
    if let (Some(global_db), Some(dir)) = (state.global_db.as_ref(), state.current_dir.as_ref()) {
        let (folder_str, file_rel) = photo_engine::global_db::canonical_photo_key(dir, rel_path);
        let date_taken = state
            .items
            .get(item_idx)
            .and_then(|m| m.date_taken.as_deref());
        let rows = SpeciesRow::from_recognition(&folder_str, &file_rel, &after, date_taken);
        if let Err(e) = global_db.replace_photo_rows(&folder_str, &file_rel, &rows) {
            tracing::warn!("[校核] 更新全局物种索引失败: {e}");
        }
    }

    if let Some(meta) = state.items.get_mut(item_idx) {
        meta.enrich_with_recognition(&after);
    }

    state.op_journal.record(vec![UndoOp::Recognition {
        rel_path: rel_path.to_string(),
        before: Some(before),
        after: Some(after),
    }]);

    let next_candidate_pos = state
        .display_order
        .iter()
        .position(|&idx| idx == item_idx);

    // 刷新筛选与排序管线；若当前图因刚确认完而离开待复核队列，自动衔接队列中下一张，避免落入空画布
    state.recompute_pipeline();
    if state.selected_indices.is_empty() && !state.display_order.is_empty() {
        let fallback_pos = next_candidate_pos
            .map(|p| p.min(state.display_order.len() - 1))
            .unwrap_or(0);
        let next_item = state.display_order[fallback_pos];
        state.select_single(next_item);
    }
    Ok(())
}

/// 改判为 Top-5 候选中第 `candidate_idx` 项（0 基，对应键位 `1`..`5`）。
/// 写入 `Picked` + `verified = true`，同步落库、全局索引、内存与撤销日志。
pub fn pick_subject_candidate(
    state: &mut AppState,
    subject_index: u32,
    candidate_idx: usize,
    cx: &mut Context<AppState>,
) -> bool {
    let (item_idx, rel_path, mut rec) = match load_current_recognition(state) {
        Ok(v) => v,
        Err(msg) => {
            state.set_status_message(msg);
            cx.notify();
            return false;
        }
    };
    let before = rec.clone();
    if !rec.pick_subject_candidate(subject_index, candidate_idx) {
        state.set_status_message("该候选不可用或主体不存在");
        cx.notify();
        return false;
    }
    let picked_name = rec
        .subjects
        .iter()
        .find(|s| s.index == subject_index)
        .and_then(|s| s.taxon.as_ref())
        .map(|t| t.display_name())
        .unwrap_or_default();

    if let Err(msg) = commit_recognition_edit(state, item_idx, &rel_path, before, rec) {
        state.set_status_message(msg);
        cx.notify();
        return false;
    }

    state.subject_delete_confirm = None;
    state.close_catalog_search();
    state.set_status_message(format!(
        "主体 #{} 已改判为 {}",
        subject_index + 1,
        picked_name
    ));
    cx.notify();
    true
}

/// 名录搜索手定物种：写入 `Manual` + `verified = true`，同步落库、全局索引、内存与撤销日志。
pub fn set_subject_manual_taxon(
    state: &mut AppState,
    subject_index: u32,
    taxon: TaxonMatch,
    cx: &mut Context<AppState>,
) -> bool {
    let (item_idx, rel_path, mut rec) = match load_current_recognition(state) {
        Ok(v) => v,
        Err(msg) => {
            state.set_status_message(msg);
            cx.notify();
            return false;
        }
    };
    let before = rec.clone();
    let display = taxon.display_name();
    if !rec.set_subject_manual_taxon(subject_index, taxon) {
        state.set_status_message("指定物种失败：主体不存在");
        cx.notify();
        return false;
    }

    if let Err(msg) = commit_recognition_edit(state, item_idx, &rel_path, before, rec) {
        state.set_status_message(msg);
        cx.notify();
        return false;
    }

    state.subject_delete_confirm = None;
    state.close_catalog_search();
    state.set_status_message(format!(
        "主体 #{} 已指定为 {}",
        subject_index + 1,
        display
    ));
    cx.notify();
    true
}

/// 确认当前主体（置 `verified = true`），落库并自动跳至本张下一只待复核主体。
pub fn confirm_subject(
    state: &mut AppState,
    subject_index: u32,
    cx: &mut Context<AppState>,
) -> bool {
    let (item_idx, rel_path, mut rec) = match load_current_recognition(state) {
        Ok(v) => v,
        Err(msg) => {
            state.set_status_message(msg);
            cx.notify();
            return false;
        }
    };
    let before = rec.clone();
    if !rec.set_subject_verified(subject_index, true) {
        state.set_status_message("确认失败：主体不存在");
        cx.notify();
        return false;
    }

    if let Err(msg) = commit_recognition_edit(state, item_idx, &rel_path, before, rec) {
        state.set_status_message(msg);
        cx.notify();
        return false;
    }

    state.subject_delete_confirm = None;
    let threshold = state.app_config.recognition_review_threshold;
    let gap_threshold = state.app_config.recognition_review_gap_threshold;
    let next_idx = state.primary_selected_meta().and_then(|meta| {
        next_review_subject(&meta.subjects, Some(subject_index), threshold, gap_threshold)
    });

    if let Some(next_idx) = next_idx {
        state.select_subject(next_idx, cx);
        state.set_status_message(format!(
            "已确认主体 #{}，跳转主体 #{}",
            subject_index + 1,
            next_idx + 1
        ));
    } else {
        state.set_status_message(format!("已确认主体 #{}", subject_index + 1));
    }
    cx.notify();
    true
}

/// 删除误检主体：重排剩余主体序号、落库、压入 `UndoOp::Recognition`（`Ctrl+Z` 可恢复）。
pub fn delete_subject(
    state: &mut AppState,
    subject_index: u32,
    cx: &mut Context<AppState>,
) -> bool {
    let (item_idx, rel_path, mut rec) = match load_current_recognition(state) {
        Ok(v) => v,
        Err(msg) => {
            state.set_status_message(msg);
            cx.notify();
            return false;
        }
    };
    let before = rec.clone();
    if !rec.remove_subject(subject_index) {
        state.set_status_message("删除失败：主体不存在");
        cx.notify();
        return false;
    }

    if let Err(msg) = commit_recognition_edit(state, item_idx, &rel_path, before, rec) {
        state.set_status_message(msg);
        cx.notify();
        return false;
    }

    // 主体序号重排后旧裁片与聚合缓存作废
    state.subject_delete_confirm = None;
    state.subject_crop_image = None;
    state.subject_crop_request = None;
    state.subject_cluster_crops.clear();
    state.subject_cluster_crop_request = None;
    state.close_catalog_search();

    let next_selected = state.primary_selected_meta().and_then(|meta| {
        meta.subjects
            .iter()
            .find(|s| s.index == subject_index)
            .or_else(|| meta.subjects.last())
            .map(|s| s.index)
    });
    state.selected_subject_index = next_selected;
    if next_selected.is_none() {
        state.subject_cluster_species = None;
    } else {
        request_subject_crop(state, cx);
    }

    state.set_status_message("已删除主体（Ctrl+Z 可撤销）");
    cx.notify();
    true
}

/// `Undo` 执行 `UndoOp::Recognition` 后即时刷新内存 `CaptureMeta` 与 `global_db`。
/// 返回处理的识别撤销条数（调用方据此判断无需整目录重扫）。
pub fn refresh_recognition_after_undo(
    state: &mut AppState,
    outcomes: &[UndoOutcome],
    cx: &mut Context<AppState>,
) -> usize {
    let Some(dir) = state.current_dir.clone() else {
        return 0;
    };
    let mut refreshed = 0usize;
    let mut last_undone_item: Option<usize> = None;

    for outcome in outcomes {
        if outcome.result.is_err() {
            continue;
        }
        let UndoOp::Recognition {
            rel_path, before, ..
        } = &outcome.op
        else {
            continue;
        };

        let norm_target = rel_path.replace('\\', "/");
        let item_idx = state.items.iter().position(|m| {
            rel_path_of(&dir, Path::new(&m.primary_path))
                .is_some_and(|rp| rp.replace('\\', "/") == norm_target)
        });

        let date_taken = item_idx
            .and_then(|i| state.items.get(i))
            .and_then(|m| m.date_taken.clone());

        match before {
            Some(rec) => {
                if let Some(idx) = item_idx
                    && let Some(meta) = state.items.get_mut(idx)
                {
                    meta.enrich_with_recognition(rec);
                }
                if let Some(global_db) = state.global_db.as_ref() {
                    let (canon_folder, file_rel) =
                        photo_engine::global_db::canonical_photo_key(&dir, &norm_target);
                    let rows = SpeciesRow::from_recognition(
                        &canon_folder,
                        &file_rel,
                        rec,
                        date_taken.as_deref(),
                    );
                    if let Err(e) = global_db.replace_photo_rows(&canon_folder, &file_rel, &rows) {
                        tracing::warn!("[校核撤销] 更新全局物种索引失败: {e}");
                    }
                }
            }
            None => {
                if let Some(idx) = item_idx
                    && let Some(meta) = state.items.get_mut(idx)
                {
                    meta.taxon_name = None;
                    meta.taxon_confidence = None;
                    meta.taxon_gap = None;
                    meta.recognition_status = None;
                    meta.taxon_bbox = None;
                    meta.subjects.clear();
                    meta.failure_stage = None;
                    meta.candidates.clear();
                }
                if let Some(global_db) = state.global_db.as_ref() {
                    let (canon_folder, file_rel) =
                        photo_engine::global_db::canonical_photo_key(&dir, &norm_target);
                    if let Err(e) = global_db.replace_photo_rows(&canon_folder, &file_rel, &[]) {
                        tracing::warn!("[校核撤销] 清空全局物种索引失败: {e}");
                    }
                }
            }
        }
        if let Some(idx) = item_idx {
            last_undone_item = Some(idx);
        }
        refreshed += 1;
    }

    if refreshed > 0 {
        state.subject_delete_confirm = None;
        state.subject_crop_image = None;
        state.subject_crop_request = None;
        state.subject_cluster_crops.clear();
        state.subject_cluster_crop_request = None;
        state.recompute_pipeline();

        if state.primary_selected_index().is_none()
            && let Some(idx) = last_undone_item
            && state.display_order.contains(&idx)
        {
            state.select_single(idx);
        }

        // 若恢复后当前选中的主体号已越界或为 None，回落到有效主体并刷新裁片
        let valid_selected = state.primary_selected_meta().and_then(|meta| {
            state
                .selected_subject_index
                .filter(|&idx| meta.subjects.iter().any(|s| s.index == idx))
                .or_else(|| meta.subjects.first().map(|s| s.index))
        });
        state.selected_subject_index = valid_selected;
        if valid_selected.is_some() {
            request_subject_crop(state, cx);
        }
    }

    refreshed
}

/// 同步执行名录库模糊查询（`CatalogDb::search`，无库/空串返回空）。
pub fn search_catalog_sync(query: &str, limit: usize) -> Vec<TaxonMatch> {
    let trimmed = query.trim();
    if trimmed.is_empty() || limit == 0 {
        return Vec::new();
    }
    let Some(db_path) = data_root().map(|r| r.join("data").join("bird_catalog.db")) else {
        tracing::warn!("[名录搜索] 未找到数据目录，跳过查询");
        return Vec::new();
    };
    match CatalogDb::open(&db_path) {
        Ok(db) => db.search(trimmed, limit),
        Err(e) => {
            tracing::warn!("[名录搜索] 打开名录库失败 {}: {e}", db_path.display());
            Vec::new()
        }
    }
}

/// 立即执行名录搜索并刷新 `AppState.catalog_search_results`（同步快路径，毫秒级 SQLite）。
pub fn run_catalog_search_now(state: &mut AppState, query: &str, cx: &mut Context<AppState>) {
    state.catalog_search_query = query.to_string();
    state.catalog_search_seq = state.catalog_search_seq.wrapping_add(1);
    if query.trim().is_empty() {
        state.catalog_search_results.clear();
    } else {
        state.catalog_search_results = search_catalog_sync(query, 30);
    }
    cx.notify();
}

/// 防空 + 120ms 去抖名录搜索（输入框 `InputEvent::Change` 调用）。
pub fn schedule_catalog_search(state: &mut AppState, query: String, cx: &mut Context<AppState>) {
    state.catalog_search_query = query.clone();
    state.catalog_search_seq = state.catalog_search_seq.wrapping_add(1);
    let seq = state.catalog_search_seq;

    if query.trim().is_empty() {
        state.catalog_search_results.clear();
        cx.notify();
        return;
    }

    let entity = cx.entity();
    cx.spawn(
        async move |_weak: WeakEntity<AppState>, async_cx: &mut gpui_kit::AsyncApp| {
            async_cx
                .background_executor()
                .timer(Duration::from_millis(120))
                .await;
            let q_for_bg = query.clone();
            let results = async_cx
                .background_executor()
                .spawn(async move { search_catalog_sync(&q_for_bg, 30) })
                .await;
            let _ = async_cx.update(|cx| {
                entity.update(cx, |state, cx| {
                    if state.catalog_search_seq == seq && state.catalog_search_open {
                        state.catalog_search_results = results;
                        cx.notify();
                    }
                });
            });
        },
    )
    .detach();
}

/// 后台加载当前选中主体的放大裁片（复用 2560 母版，带去重）。
pub fn request_subject_crop(state: &mut AppState, cx: &mut Context<AppState>) {
    let Some(meta) = state.primary_selected_meta() else {
        return;
    };
    let Some(subject_index) = state.selected_subject_index else {
        return;
    };
    let Some(subj) = meta.subjects.iter().find(|s| s.index == subject_index) else {
        return;
    };
    let path = meta.primary_path.clone();
    let key = (path.clone(), subject_index);

    if state
        .subject_crop_image
        .as_ref()
        .is_some_and(|(p, idx, _)| p == &path && *idx == subject_index)
    {
        return;
    }
    if state.subject_crop_request.as_ref() == Some(&key) {
        return;
    }
    let Some(source) = source_file_of(meta) else {
        return;
    };
    let bbox = subj.bbox;
    let manager = state.image_manager.clone();
    state.subject_crop_request = Some(key);

    let entity = cx.entity();
    cx.spawn(
        async move |_weak: WeakEntity<AppState>, async_cx: &mut gpui_kit::AsyncApp| {
            let loaded = async_cx
                .background_executor()
                .spawn(async move { manager.load_subject_crop(&source, bbox, SUBJECT_CROP_MAX_EDGE) })
                .await;
            let _ = async_cx.update(|cx| {
                entity.update(cx, |state, cx| {
                    let still_same = state
                        .primary_selected_meta()
                        .is_some_and(|m| m.primary_path == path)
                        && state.selected_subject_index == Some(subject_index);
                    if !still_same {
                        return;
                    }
                    match loaded {
                        Ok(crop) => {
                            state.subject_crop_image = Some((path, subject_index, crop));
                        }
                        Err(e) => {
                            tracing::debug!("[校核裁片] 加载失败 {path} #{subject_index}: {e}");
                        }
                    }
                    cx.notify();
                });
            });
        },
    )
    .detach();
}

/// 后台批量加载单张同种聚合核对墙的缩略裁片（复用同一解码母版，零重解原图）。
pub fn request_cluster_crops(state: &mut AppState, species: &str, cx: &mut Context<AppState>) {
    let Some(meta) = state.primary_selected_meta() else {
        return;
    };
    let path = meta.primary_path.clone();
    let req_key = (path.clone(), species.to_string());
    if state.subject_cluster_crop_request.as_ref() == Some(&req_key) {
        return;
    }
    let clusters = aggregate_subjects_by_species(&meta.subjects);
    let Some(cluster) = clusters.into_iter().find(|c| c.display_name == species) else {
        return;
    };
    let targets: Vec<(u32, photo_domain::BBox)> = cluster
        .subject_indices
        .into_iter()
        .filter(|idx| !state.subject_cluster_crops.contains_key(idx))
        .filter_map(|idx| {
            meta.subjects
                .iter()
                .find(|s| s.index == idx)
                .map(|s| (idx, s.bbox))
        })
        .collect();
    if targets.is_empty() {
        return;
    }
    let Some(source) = source_file_of(meta) else {
        return;
    };
    let manager = state.image_manager.clone();
    let species_owned = species.to_string();
    state.subject_cluster_crop_request = Some(req_key);

    let entity = cx.entity();
    cx.spawn(
        async move |_weak: WeakEntity<AppState>, async_cx: &mut gpui_kit::AsyncApp| {
            let crops = async_cx
                .background_executor()
                .spawn(async move {
                    let mut out = Vec::with_capacity(targets.len());
                    for (idx, bbox) in targets {
                        if let Ok(crop) =
                            manager.load_subject_crop(&source, bbox, CLUSTER_CROP_MAX_EDGE)
                        {
                            out.push((idx, crop));
                        }
                    }
                    out
                })
                .await;
            let _ = async_cx.update(|cx| {
                entity.update(cx, |state, cx| {
                    let still_same = state
                        .primary_selected_meta()
                        .is_some_and(|m| m.primary_path == path)
                        && state.subject_cluster_species.as_deref()
                            == Some(species_owned.as_str());
                    if !still_same {
                        return;
                    }
                    for (idx, crop) in crops {
                        state.subject_cluster_crops.insert(idx, crop);
                    }
                    cx.notify();
                });
            });
        },
    )
    .detach();
}
