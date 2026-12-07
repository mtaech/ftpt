//! 预览母版 / 1:1 全分辨率图源加载与参数化调整渲染（ADR 0007）。

use std::path::Path;

use gpui_kit::{App, Entity};
use photo_domain::{AdjustParams, ImageFormat, SourceFile};

use crate::image::ImageManager;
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
    cx.spawn(async move |async_cx| {
        let result = async_cx
            .background_executor()
            .spawn(async move {
                manager.build_preview_frame(&source, &AdjustParams::default(), want_clip_mask)
            })
            .await;

        let _ = async_cx.update(|cx| {
            let _ = state_entity.update(cx, |state, cx| {
                match result {
                    Ok(frame) => {
                        // 只有「当前请求的仍是这张」才写回；否则留在内存缓存里（回头再点即秒开）
                        // 且这张已有烘焙好的调整预览时不能用未调整母版/中性直方图覆盖
                        // （调整帧与母版帧可能并发完成）
                        let toned_active = state.adjust_preview_toned
                            && state.adjust_path.as_deref() == Some(path.as_str());
                        if state.preview_request.as_deref() == Some(path.as_str()) {
                            // 基线直方图任何时候都能写：它按定义就是原图口径
                            state.preview_base_histogram = Some(frame.base_histogram);
                            if !toned_active {
                                state.preview_image = Some((path.clone(), frame.image));
                                state.preview_histogram = Some(frame.histogram);
                                state.preview_clip_mask =
                                    frame.clip_mask.map(|m| (path.clone(), m));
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

/// 批量写调整参数：单事务批量读旧值并 upsert `folder_db` + 即时更新内存徽标，并产出撤销记录。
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
    let mut ops = Vec::new();
    for ((idx, _), (rel_path, before)) in resolved.into_iter().zip(history) {
        if let Some(meta) = state.items.get_mut(idx) {
            meta.has_adjustments = adjusted;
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
