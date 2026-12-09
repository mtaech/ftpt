//! 预览母版 / 1:1 全分辨率图源加载与参数化调整渲染（ADR 0007）。

use std::path::Path;
use std::sync::Arc;

use gpui_kit::{App, Entity, RenderImage};
use photo_domain::{AdjustParams, CropParams, ImageFormat, SourceFile};

use crate::image::{ImageManager, source_file_of};
use crate::model::adjust::rel_path_of;

use super::super::app_state::AppState;

/// 后台加载预览母版（§7.2）。
///
/// 预览**绝不直接渲染原图**：39MP 原图 RGBA 展开约 157MB，而且渲染层（image crate）不认 RAW。
/// 渲染层先用网格缩略图占位，这里在后台把 2560 母版备好，完成后回主线程替换——
/// 两者按同一显示尺寸排布，所以没有布局跳动。
///
/// manager 由调用方传入而不是读实体：本函数在渲染期被调用，而渲染期实体已被可变借用。
pub fn load_preview_image(
    state_entity: Entity<AppState>,
    manager: ImageManager,
    path: String,
    source: SourceFile,
    want_clip_mask: bool,
    cx: &mut App,
) {
    load_preview_image_with_params(
        state_entity,
        manager,
        path,
        source,
        AdjustParams::default(),
        want_clip_mask,
        cx,
    );
}

/// 后台加载预览母版（支持携带已持久化参数，供幻灯片等直接呈现裁切/调色成品）。
pub fn load_preview_image_with_params(
    state_entity: Entity<AppState>,
    manager: ImageManager,
    path: String,
    source: SourceFile,
    params: AdjustParams,
    want_clip_mask: bool,
    cx: &mut App,
) {
    cx.spawn(async move |async_cx| {
        let result = async_cx
            .background_executor()
            .spawn(async move { manager.build_preview_frame(&source, &params, want_clip_mask) })
            .await;

        let _ = async_cx.update(|cx| {
            let _ = state_entity.update(cx, |state, cx| {
                match result {
                    Ok(frame) => {
                        let toned_active = state.adjust_preview_toned
                            && state.adjust_path.as_deref() == Some(path.as_str());
                        if state.preview_request.as_deref() == Some(path.as_str()) {
                            state.preview_base_histogram = Some(frame.base_histogram);
                            if !toned_active {
                                state.preview_image = Some((path.clone(), frame.image));
                                state.preview_histogram = Some(frame.histogram);
                                state.preview_clip_mask =
                                    frame.clip_mask.map(|m| (path.clone(), m));
                                state.adjust_preview_toned = !params.is_neutral();
                            }
                        }
                    }
                    Err(e) => tracing::warn!("预览母版加载失败 {path}: {e}"),
                }
                cx.notify();
            });
        });
    })
    .detach();
}

/// 后台加载 1:1 全分辨率图源（RAW：AHD 全尺寸解码，落盘在 `full` 缓存变体）。
///
/// 与母版加载同样只在渲染期发起一次：显示尺寸超过母版像素（含 1:1）时，
/// 渲染层先用母版顶上，这里在后台把真原图备好，完成后回主线程替换。
/// 记忆点：全尺寸 RGBA 约 177MB（44MP），所以 ImageManager 只缓存最后一张。
pub fn load_preview_full(
    state_entity: Entity<AppState>,
    manager: ImageManager,
    path: String,
    source: SourceFile,
    cx: &mut App,
) {
    cx.spawn(async move |async_cx| {
        let result = async_cx
            .background_executor()
            .spawn(async move { manager.load_full_image(&source, None) })
            .await;

        let _ = async_cx.update(|cx| {
            let _ = state_entity.update(cx, |state, cx| {
                match result {
                    Ok(img) => {
                        // 只有「当前请求的仍是这张」才替换显示；否则留在内存缓存里（回头再点即秒开）
                        if state.preview_full_request.as_deref() == Some(path.as_str()) {
                            state.preview_full = Some((path.clone(), img));
                            // 槽位里现在是**未调整**图源：清掉「调整帧」标记，渲染层据此区分
                            state.preview_full_toned_params = None;
                        }
                    }
                    Err(e) => tracing::warn!("1:1 全分辨率加载失败 {path}: {e}"),
                }
                cx.notify();
            });
        });
    })
    .detach();
}

// ── 调整参数（ADR 0007）：读取 / 落盘 / 预览渲染 ──

/// 读取某张图持久化的调整参数。
///
/// 无 folder_db、路径不在当前目录下、无记录三种情况都返回中性参数
/// （与「从未识别」同构：无行 = 无调整）。
pub fn load_adjustments(state: &AppState, path: &str) -> AdjustParams {
    let (Some(db), Some(dir)) = (&state.folder_db, &state.current_dir) else {
        return AdjustParams::default();
    };
    let Some(rel) = rel_path_of(dir, Path::new(path)) else {
        return AdjustParams::default();
    };
    match db.get_adjustments(&rel) {
        Ok(Some(params)) => params,
        Ok(None) => AdjustParams::default(),
        Err(e) => {
            tracing::warn!("读取调整参数失败 {rel}: {e}");
            AdjustParams::default()
        }
    }
}

/// 写入某张图的调整参数。全零参数也写（显式记录「已复位」，读取侧与无行同义）。
pub fn persist_adjustments(state: &AppState, path: &str, params: &AdjustParams) {
    let (Some(db), Some(dir)) = (&state.folder_db, &state.current_dir) else {
        return;
    };
    let Some(rel) = rel_path_of(dir, Path::new(path)) else {
        return;
    };
    if let Err(e) = db.put_adjustments(&rel, params) {
        tracing::warn!("保存调整参数失败 {rel}: {e}");
    }
}

/// 批量写调整参数（全量覆盖）：单事务批量读旧值并 upsert `folder_db` + 即时更新内存徽标，产出撤销记录。
pub fn apply_adjustments_batch(
    state: &mut AppState,
    targets: &[usize],
    params: AdjustParams,
) -> Vec<photo_engine::undo::UndoOp> {
    let (Some(db), Some(dir)) = (state.folder_db.as_ref(), state.current_dir.as_ref()) else {
        return Vec::new();
    };
    let resolved: Vec<(usize, String)> = targets
        .iter()
        .filter_map(|&idx| {
            let meta = state.items.get(idx)?;
            let rel = rel_path_of(dir, Path::new(&meta.primary_path))?;
            Some((idx, rel))
        })
        .collect();
    if resolved.is_empty() {
        return Vec::new();
    }
    let rel_refs: Vec<&str> = resolved.iter().map(|(_, rel)| rel.as_str()).collect();
    let history = match db.put_adjustments_batch(&rel_refs, &params) {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!("批量写入调整参数失败（{} 条）: {e}", rel_refs.len());
            return Vec::new();
        }
    };

    let adjusted = !params.is_neutral();
    let cropped = !params.crop.is_identity();
    let crop_hash = if cropped { params.crop.cache_hash() } else { 0 };
    let mut ops = Vec::new();
    for ((idx, _), (rel_path, before)) in resolved.into_iter().zip(history) {
        if let Some(meta) = state.items.get_mut(idx) {
            meta.has_adjustments = adjusted;
            meta.has_crop = cropped;
            meta.crop_hash = crop_hash;
        }
        if before != params {
            ops.push(photo_engine::undo::UndoOp::Adjust {
                rel_path,
                before,
                after: params,
            });
        }
    }
    ops
}

/// 批量套用 7 项色调（保留目标图各自原有的裁切参数，决策 A4）。
pub fn apply_tone_batch(
    state: &mut AppState,
    targets: &[usize],
    tone_source: &AdjustParams,
) -> Vec<photo_engine::undo::UndoOp> {
    let (Some(db), Some(dir)) = (state.folder_db.as_ref(), state.current_dir.as_ref()) else {
        return Vec::new();
    };
    let resolved: Vec<(usize, String)> = targets
        .iter()
        .filter_map(|&idx| {
            let meta = state.items.get(idx)?;
            let rel = rel_path_of(dir, Path::new(&meta.primary_path))?;
            Some((idx, rel))
        })
        .collect();
    if resolved.is_empty() {
        return Vec::new();
    }
    let rel_refs: Vec<&str> = resolved.iter().map(|(_, rel)| rel.as_str()).collect();
    let history =
        match db.merge_adjustments_batch(&rel_refs, |_, before| before.with_tone_from(tone_source))
        {
            Ok(h) => h,
            Err(e) => {
                tracing::warn!("批量套用色调参数失败（{} 条）: {e}", rel_refs.len());
                return Vec::new();
            }
        };

    let mut ops = Vec::new();
    for ((idx, _), (rel_path, before, after)) in resolved.into_iter().zip(history) {
        if let Some(meta) = state.items.get_mut(idx) {
            meta.has_adjustments = !after.is_neutral();
            meta.has_crop = !after.crop.is_identity();
            meta.crop_hash = if meta.has_crop { after.crop.cache_hash() } else { 0 };
        }
        if before != after {
            ops.push(photo_engine::undo::UndoOp::Adjust {
                rel_path,
                before,
                after,
            });
        }
    }
    ops
}

/// 批量套用裁切参数（保留目标图各自原有的 7 项色调，决策 A4），按目标画幅施加无黑边约束并
/// 返回受影响 `(idx, constrained_crop)` 以便刷新焦点态与网格缩略图。
pub fn apply_crop_batch(
    state: &mut AppState,
    targets: &[usize],
    crop: CropParams,
) -> (Vec<photo_engine::undo::UndoOp>, Vec<(usize, CropParams)>) {
    let (Some(db), Some(dir)) = (state.folder_db.as_ref(), state.current_dir.as_ref()) else {
        return (Vec::new(), Vec::new());
    };
    let sanitized_crop = crop.sanitized();
    let resolved: Vec<(usize, String, CropParams)> = targets
        .iter()
        .filter_map(|&idx| {
            let meta = state.items.get(idx)?;
            let rel = rel_path_of(dir, Path::new(&meta.primary_path))?;
            let target_crop = if sanitized_crop.angle.abs() > 1e-4 {
                let ow = meta.image_width.unwrap_or(4000).max(1);
                let oh = meta.image_height.unwrap_or(3000).max(1);
                photo_engine::crop::constrain_crop_to_image(&sanitized_crop, ow, oh)
            } else {
                sanitized_crop
            };
            Some((idx, rel, target_crop))
        })
        .collect();
    if resolved.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let rel_refs: Vec<&str> = resolved.iter().map(|(_, rel, _)| rel.as_str()).collect();
    let history = match db.merge_adjustments_batch(&rel_refs, |i, before| {
        before.with_crop(resolved[i].2)
    }) {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!("批量套用裁切参数失败（{} 条）: {e}", rel_refs.len());
            return (Vec::new(), Vec::new());
        }
    };

    let mut ops = Vec::new();
    let mut changed = Vec::new();
    for ((idx, _, _), (rel_path, before, after)) in resolved.into_iter().zip(history) {
        if let Some(meta) = state.items.get_mut(idx) {
            meta.has_adjustments = !after.is_neutral();
            meta.has_crop = !after.crop.is_identity();
            meta.crop_hash = if meta.has_crop { after.crop.cache_hash() } else { 0 };
            if meta.crop_hash == 0 {
                state.cropped_thumbs.remove(&meta.primary_path);
            }
        }
        if before != after {
            changed.push((idx, after.crop));
            ops.push(photo_engine::undo::UndoOp::Adjust {
                rel_path,
                before,
                after,
            });
        }
    }
    (ops, changed)
}

/// 后台渲染「带调整参数」的预览母版，完成后回主线程替换 `preview_image`。
pub fn render_adjust_preview(
    state_entity: Entity<AppState>,
    manager: ImageManager,
    path: String,
    source: SourceFile,
    params: AdjustParams,
    want_clip_mask: bool,
    seq: u64,
    cx: &mut App,
) {
    // RAW + 有调整 + 16-bit 母版还没就绪 → 先起一个升级任务（首帧不等它，见下）。
    if !params.is_neutral()
        && matches!(source.format, ImageFormat::Raw(_))
        && !manager.has_raw16_master(&source)
    {
        let up_manager = manager.clone();
        let up_source = source.clone();
        let up_path = path.clone();
        let up_state = state_entity.clone();
        cx.spawn(async move |async_cx| {
            let ready = async_cx
                .background_executor()
                .spawn(async move { up_manager.ensure_raw16_master(&up_source) })
                .await
                .is_ok();
            if !ready {
                return;
            }
            let _ = async_cx.update(|cx| {
                let _ = up_state.update(cx, |state, cx| {
                    // 用户还停在这张图、还带着调整 → 重出一次（这次命中 16-bit 母版）
                    if state.adjust_path.as_deref() == Some(up_path.as_str())
                        && !state.adjust.is_neutral()
                    {
                        state.refresh_adjust_preview(cx);
                    }
                });
            });
        })
        .detach();
    }

    cx.spawn(async move |async_cx| {
        let result = async_cx
            .background_executor()
            .spawn(async move { manager.build_preview_frame(&source, &params, want_clip_mask) })
            .await;

        let _ = async_cx.update(|cx| {
            let _ = state_entity.update(cx, |state, cx| {
                if state.adjust_render_seq != seq
                    || state.adjust_path.as_deref() != Some(path.as_str())
                {
                    return;
                }
                match result {
                    Ok(frame) => {
                        // 直方图 / 剪切掩码与显示图同帧写回：三者必须来自同一次烘焙。
                        state.preview_base_histogram = Some(frame.base_histogram);
                        state.preview_histogram = Some(frame.histogram);
                        state.preview_clip_mask = frame.clip_mask.map(|m| (path.clone(), m));
                        state.preview_image = Some((path.clone(), frame.image));
                        state.adjust_preview_toned = !params.is_neutral();
                        state.adjust_preview_16bit = frame.used_raw16;
                    }
                    Err(e) => tracing::warn!("调整预览渲染失败: {e}"),
                }
                cx.notify();
            });
        });
    })
    .detach();
}

/// 后台渲染**全分辨率调整帧**（1:1 / 高倍放大）：全尺寸解码 → tone → JPEG。
pub fn render_adjust_full(
    state_entity: Entity<AppState>,
    manager: ImageManager,
    path: String,
    source: SourceFile,
    params: AdjustParams,
    seq: u64,
    cx: &mut App,
) {
    cx.spawn(async move |async_cx| {
        let started = std::time::Instant::now();
        let result = async_cx
            .background_executor()
            .spawn(async move { manager.render_adjusted_full(&source, &params) })
            .await;

        let _ = async_cx.update(|cx| {
            let _ = state_entity.update(cx, |state, cx| {
                if state.adjust_full_render_seq != seq {
                    return;
                }
                state.preview_full_toned_request = None;
                match result {
                    Ok(img) => {
                        state.preview_full = Some((path.clone(), img));
                        state.preview_full_toned_params = Some((path.clone(), params));
                        tracing::debug!("1:1 调整全分辨率就绪 {path} ({:?})", started.elapsed());
                    }
                    Err(e) => tracing::warn!("1:1 调整全分辨率失败: {e}"),
                }
                cx.notify();
            });
        });
    })
    .detach();
}

/// 后台备一份**未调整母版**（before/after 按住看原图用）。
pub fn load_preview_base_image(
    state_entity: Entity<AppState>,
    manager: ImageManager,
    path: String,
    source: SourceFile,
    cx: &mut App,
) {
    cx.spawn(async move |async_cx| {
        let result = async_cx
            .background_executor()
            .spawn(async move {
                manager.build_preview_frame(&source, &AdjustParams::default(), false)
            })
            .await;

        let _ = async_cx.update(|cx| {
            let _ = state_entity.update(cx, |state, cx| {
                match result {
                    Ok(frame) => {
                        // 仍停在同一次调整会话上才写回（切图后丢弃）
                        if state.adjust_path.as_deref() == Some(path.as_str()) {
                            state.preview_base_image = Some((path, frame.image));
                        }
                    }
                    Err(e) => tracing::warn!("未调整母版加载失败: {e}"),
                }
                cx.notify();
            });
        });
    })
    .detach();
}

/// 后台渲染裁切编辑态「旋转/翻转/调色后完整原图 BGRA RenderImage」，支持单在途合并与显式纹理释放。
pub fn render_crop_canvas(
    state_entity: Entity<AppState>,
    manager: ImageManager,
    path: String,
    source: SourceFile,
    params: AdjustParams,
    max_edge: u32,
    seq: u64,
    cx: &mut App,
) {
    let bg_manager = manager.clone();
    cx.spawn(async move |async_cx| {
        let result = async_cx
            .background_executor()
            .spawn(async move { bg_manager.build_crop_canvas_render_image(&source, &params, max_edge) })
            .await;

        let _ = async_cx.update(|cx| {
            let (drop_img, next_req): (
                Option<Arc<RenderImage>>,
                Option<(String, SourceFile, AdjustParams, u32, u64)>,
            ) = state_entity.update(cx, |state, cx| {
                state.crop_canvas_in_flight = false;
                let still_valid = state.crop_mode
                    && state.crop_canvas_seq == seq
                    && state.adjust_path.as_deref() == Some(path.as_str());
                let to_drop = match result {
                    Ok(img) if still_valid => {
                        let old = state.crop_canvas_image.take().map(|(_, o)| o);
                        state.crop_canvas_image = Some((path, img));
                        old
                    }
                    Ok(img) => Some(img),
                    Err(e) => {
                        tracing::warn!("裁切画布渲染失败 {path}: {e}");
                        None
                    }
                };
                let next = if state.crop_mode {
                    state.crop_canvas_pending.take().map(|(np, ns, nprm, nedge)| {
                        state.crop_canvas_seq = state.crop_canvas_seq.wrapping_add(1);
                        state.crop_canvas_in_flight = true;
                        (np, ns, nprm, nedge, state.crop_canvas_seq)
                    })
                } else {
                    state.crop_canvas_pending = None;
                    None
                };
                cx.notify();
                (to_drop, next)
            });

            if let Some(old) = drop_img {
                cx.drop_image(old, None);
            }
            if let Some((np, ns, nprm, nedge, nseq)) = next_req {
                render_crop_canvas(state_entity, manager, np, ns, nprm, nedge, nseq, cx);
            }
        });
    })
    .detach();
}

/// 后台生成单张照片的裁切缩略图并回写 `state.cropped_thumbs`（带 `(path, crop_hash)` 去重）。
///
/// 直接在传入的 `state: &mut AppState` 上登记在途标记并读取 `image_manager`，
/// 避免在 `AppState` 更新回调内部同步重入 `entity.update` 触发 double-lease panic。
pub fn refresh_cropped_thumb(
    state: &mut AppState,
    path: String,
    source: SourceFile,
    crop: CropParams,
    cx: &mut gpui_kit::Context<AppState>,
) {
    let crop_hash = crop.cache_hash();
    if crop_hash == 0 {
        state.cropped_thumbs.remove(&path);
        cx.notify();
        return;
    }

    if state
        .cropped_thumbs
        .get(&path)
        .is_some_and(|(h, _, _)| *h == crop_hash)
    {
        return;
    }
    if !state
        .cropped_thumbs_in_flight
        .insert((path.clone(), crop_hash))
    {
        return;
    }

    let manager = state.image_manager.clone();
    let state_entity = cx.entity();
    cx.spawn(async move |_weak, async_cx: &mut gpui_kit::AsyncApp| {
        let result = async_cx
            .background_executor()
            .spawn(async move { manager.ensure_cropped_thumb(&source, &crop, None) })
            .await;
        let _ = async_cx.update(|cx| {
            let _ = state_entity.update(cx, |state, cx| {
                state
                    .cropped_thumbs_in_flight
                    .remove(&(path.clone(), crop_hash));
                match result {
                    Ok((thumb_path, dims)) => {
                        let still_matches = state
                            .items
                            .iter()
                            .any(|m| m.primary_path == path && m.crop_hash == crop_hash);
                        if still_matches {
                            state
                                .cropped_thumbs
                                .insert(path, (crop_hash, thumb_path, dims));
                            cx.notify();
                        }
                    }
                    Err(e) => tracing::warn!("生成裁切缩略图失败 {path}: {e}"),
                }
            });
        });
    })
    .detach();
}

/// 扫描完成后后台批量水合当前目录所有已裁切照片的网格/胶片条缩略图。
pub fn hydrate_cropped_thumbs(state_entity: Entity<AppState>, generation: u64, cx: &mut App) {
    let job_data = state_entity.update(cx, |state, _| {
        if state.scan_generation != generation {
            return None;
        }
        let dir = state.current_dir.clone()?;
        let db = state.folder_db.clone()?;
        let manager = state.image_manager.clone();
        let targets: Vec<(String, SourceFile, u64)> = state
            .items
            .iter()
            .filter(|m| m.has_crop && m.crop_hash != 0)
            .filter_map(|m| {
                if state
                    .cropped_thumbs
                    .get(&m.primary_path)
                    .is_some_and(|(h, _, _)| *h == m.crop_hash)
                {
                    return None;
                }
                Some((m.primary_path.clone(), source_file_of(m)?, m.crop_hash))
            })
            .collect();
        if targets.is_empty() {
            return None;
        }
        Some((dir, db, manager, targets, state.scan_cancel.clone()))
    });

    let Some((dir, db, manager, targets, cancel)) = job_data else {
        return;
    };

    cx.spawn(async move |async_cx| {
        let ready = async_cx
            .background_executor()
            .spawn(async move {
                let Ok(rows) = db.all_adjustments() else {
                    return Vec::new();
                };
                let mut out = Vec::new();
                for (path, source, expected_hash) in targets {
                    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                    let Some(rel) = rel_path_of(&dir, Path::new(&path)) else {
                        continue;
                    };
                    let Some(params) = rows.get(&rel) else {
                        continue;
                    };
                    if params.crop.cache_hash() != expected_hash {
                        continue;
                    }
                    if let Ok((thumb_path, dims)) =
                        manager.ensure_cropped_thumb(&source, &params.crop, Some(&cancel))
                    {
                        out.push((path, expected_hash, thumb_path, dims));
                    }
                }
                out
            })
            .await;

        if ready.is_empty() {
            return;
        }
        let _ = async_cx.update(|cx| {
            let _ = state_entity.update(cx, |state, cx| {
                if state.scan_generation != generation {
                    return;
                }
                for (path, hash, thumb_path, dims) in ready {
                    if state
                        .items
                        .iter()
                        .any(|m| m.primary_path == path && m.crop_hash == hash)
                    {
                        state.cropped_thumbs.insert(path, (hash, thumb_path, dims));
                    }
                }
                cx.notify();
            });
        });
    })
    .detach();
}
