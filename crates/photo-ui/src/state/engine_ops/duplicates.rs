//! 重复/相似照片检测（dHash + 贪心聚类）与多余副本移入回收站。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use gpui_kit::{App, Entity};

use super::super::app_state::AppState;
use super::batch::delete_paths;

/// 重复检测后台任务回传给前台的强类型结果。
enum DuplicatesOutcome {
    Done(Vec<Vec<String>>),
    Cancelled,
    Failed(String),
}

/// 后台跑一次近重复检测：dHash → 贪心聚类 → 前台落内存 + `folder_db.duplicates`。
pub fn start_duplicates(state_entity: Entity<AppState>, cx: &mut App) {
    const TICK_MS: u64 = 200;

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_bg = cancel.clone();

    let prepared = state_entity.update(cx, |state, cx| {
        if state.is_detecting_duplicates {
            return None;
        }
        let Some(dir) = state.current_dir.clone() else {
            state.set_status_message("重复检测失败：当前没有打开的目录");
            cx.notify();
            return None;
        };
        let scope = crate::model::duplicates::duplicate_scope(&state.items);
        if scope.is_empty() {
            state.set_status_message("重复检测：当前目录没有可检测的照片");
            cx.notify();
            return None;
        }
        let threshold = state.dup_threshold;
        let thumb_cache = state.image_manager.thumbnail_cache().cloned();
        state.is_detecting_duplicates = true;
        state.dup_cancel = cancel.clone();
        state.dup_done = 0;
        state.dup_total = scope.len() as u32;
        cx.notify();
        Some((dir, scope, threshold, state.scan_generation, thumb_cache))
    });
    let Some((dir, scope, threshold, generation, thumb_cache)) = prepared else {
        return;
    };

    // 零写卡护栏：优先复用当前 ImageManager 的缓存目录；若未初始化且目录在可移动设备上，
    // 重定向到本地配置目录 `import-thumbs`，绝不在存储卡上建 `.pt/thumbs`。
    let cache = thumb_cache.unwrap_or_else(|| {
        if photo_engine::removable::drive_of_path(&dir).is_some() {
            let fallback = photo_config::config_dir()
                .map(|d| d.join("import-thumbs"))
                .unwrap_or_else(|_| std::env::temp_dir().join("pt-import-thumbs"));
            photo_engine::thumbnail::ThumbnailCache::new(fallback)
        } else {
            photo_engine::thumbnail::ThumbnailCache::new(dir.join(".pt").join("thumbs"))
        }
    });
    let progress = Arc::new(AtomicU32::new(0));
    let progress_bg = progress.clone();
    let (tx, rx) = std::sync::mpsc::channel::<DuplicatesOutcome>();

    cx.spawn(async move |async_cx: &mut gpui_kit::AsyncApp| {
        async_cx
            .background_executor()
            .spawn(async move {
                let hashed = photo_engine::phash::compute_hashes(
                    &cache,
                    &scope,
                    |done| progress_bg.store(done, Ordering::Relaxed),
                    || cancel_bg.load(Ordering::Relaxed),
                );
                let outcome = match hashed {
                    // 取消：不落库（残缺分组比没有更糟），前台只报「已取消」
                    Ok(None) => DuplicatesOutcome::Cancelled,
                    Ok(Some(pairs)) => {
                        DuplicatesOutcome::Done(photo_engine::phash::group_duplicates(pairs, threshold))
                    }
                    Err(e) => DuplicatesOutcome::Failed(e.to_string()),
                };
                let _ = tx.send(outcome);
            })
            .detach();

        loop {
            async_cx
                .background_executor()
                .timer(Duration::from_millis(TICK_MS))
                .await;

            let keep_running = async_cx.update(|cx| {
                state_entity.update(cx, |state, cx| {
                    if !Arc::ptr_eq(&state.dup_cancel, &cancel) {
                        return false;
                    }
                    if state.scan_generation != generation {
                        cancel.store(true, Ordering::Relaxed);
                        state.is_detecting_duplicates = false;
                        cx.notify();
                        return false;
                    }

                    let done = progress.load(Ordering::Relaxed);
                    if done != state.dup_done {
                        state.dup_done = done;
                        cx.notify();
                    }

                    match rx.try_recv() {
                        Ok(DuplicatesOutcome::Done(groups)) => {
                            finish_duplicates(state, &dir, groups, threshold);
                            cx.notify();
                            false
                        }
                        Ok(DuplicatesOutcome::Cancelled) => {
                            state.is_detecting_duplicates = false;
                            state.set_status_message("重复检测已取消");
                            cx.notify();
                            false
                        }
                        Ok(DuplicatesOutcome::Failed(e)) => {
                            state.is_detecting_duplicates = false;
                            state.set_status_message(format!("重复检测失败：{e}"));
                            cx.notify();
                            false
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => true,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            state.is_detecting_duplicates = false;
                            cx.notify();
                            false
                        }
                    }
                })
            });

            if !keep_running {
                break;
            }
        }
    })
    .detach();
}

/// 检测收尾（**只在前台调用**）：目录没变才落内存 + 落库；变了就丢弃（结果属于旧目录）。
fn finish_duplicates(state: &mut AppState, dir: &Path, groups: Vec<Vec<String>>, threshold: u32) {
    state.is_detecting_duplicates = false;
    state.dup_done = state.dup_total;
    if state.current_dir.as_deref() != Some(dir) {
        state.set_status_message("重复检测完成，但目录已切换，结果已丢弃");
        return;
    }
    let computed_at = chrono::Local::now().to_rfc3339();
    persist_duplicates(state, dir, &groups, threshold, &computed_at);
    let (group_count, extra_count) = crate::model::duplicates::summarize(&groups);
    state.dup_groups = groups;
    state.dup_computed_at = Some(computed_at);
    state.set_status_message(if group_count == 0 {
        format!("重复检测完成：没有发现相似照片（阈值 {threshold}）")
    } else {
        format!("重复检测完成：{group_count} 组、{extra_count} 张多余（阈值 {threshold}）")
    });
}

/// 把分组写进 `folder_db.duplicates`（派生缓存；读失败/无库只记日志，不影响内存结果）。
fn persist_duplicates(
    state: &AppState,
    dir: &Path,
    groups: &[Vec<String>],
    threshold: u32,
    computed_at: &str,
) {
    // 零写卡护栏：可移动设备绝不回写源目录数据库
    if photo_engine::removable::drive_of_path(dir).is_some() {
        return;
    }
    let Some(db) = state.folder_db.as_ref() else {
        return;
    };
    let rel_groups = crate::model::duplicates::to_rel_groups(dir, groups);
    if let Err(e) = db.replace_duplicates(&rel_groups, threshold, computed_at) {
        tracing::warn!("重复检测结果落库失败: {e}");
    }
}

/// 把某组「除保留锚点外的照片」移入回收站（复用 `delete_paths`：trash + 重扫）。
pub fn delete_duplicate_extras(state_entity: Entity<AppState>, paths: Vec<PathBuf>, cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    let removed: HashSet<String> = paths
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect();
    state_entity.update(cx, |state, _| {
        for group in state.dup_groups.iter_mut() {
            group.retain(|p| !removed.contains(p));
        }
        state.dup_groups.retain(|g| g.len() >= 2);
        if let Some(dir) = state.current_dir.clone() {
            let threshold = state.dup_threshold;
            let computed_at = state
                .dup_computed_at
                .clone()
                .unwrap_or_else(|| chrono::Local::now().to_rfc3339());
            persist_duplicates(state, &dir, &state.dup_groups, threshold, &computed_at);
        }
    });
    delete_paths(state_entity, paths, cx);
}
