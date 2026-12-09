//! 物种识别管线（批量自动识别 + 预览手动框选识别 + 常驻模型管理 + 统计页查询）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::{App, Entity};
use photo_domain::{BBox, CaptureMeta, ImageFormat, SourceFile};
use photo_engine::folder_db::FolderDb;
use photo_engine::global_db::{GlobalDb, SpeciesRow};

use crate::image::{ImageManager, source_file_of};

use super::super::app_state::{AppState, SharedRecognizer, StatsPhoto, ViewMode};
use super::scan::start_scan;

/// 释放常驻识别器（org_det + BioCLIP + 名录 embedding，约 600MB；docs/todo.md #17）。
pub fn release_recognizer(state_entity: Entity<AppState>, cx: &mut App) {
    let taken = state_entity.update(cx, |state, cx| {
        let taken = state.recognizer.lock().take();
        state.set_status_message(if taken.is_some() {
            "已释放识别器（约 600MB），下次识别会自动重新装配"
        } else {
            "识别器当前未装配，无需释放"
        });
        cx.notify();
        taken
    });
    // 在实体 update 之外真正释放：别让 600MB 的析构发生在持有 AppState 租借的闭包里
    drop(taken);
}

/// 识别器空闲自动卸载（docs/todo.md #17）：每 30s 检查一次是否该释放。
pub fn start_recognizer_idle_watch(state_entity: Entity<AppState>, cx: &mut App) {
    // 环境变量 PHOTO_RECOGNIZER_IDLE_TICK_MS 只给冒烟用（把 30s 压到秒级才能端到端验证）
    let tick_ms = std::env::var("PHOTO_RECOGNIZER_IDLE_TICK_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(30_000);
    let tick = Duration::from_millis(tick_ms);

    cx.spawn(async move |async_cx: &mut gpui_kit::AsyncApp| loop {
        async_cx.background_executor().timer(tick).await;

        let taken = async_cx.update(|cx| {
            state_entity.update(cx, |state, cx| {
                let quick_busy = state
                    .quick_identify_session
                    .as_ref()
                    .is_some_and(|s| s.read(cx).is_recognizing());
                let busy = state.is_recognizing || state.region_recognizing || quick_busy;
                if busy {
                    state.recognizer_last_used = Instant::now();
                }
                let minutes = state.app_config.recognizer_idle_unload_minutes;
                let assembled = state.recognizer.lock().is_some();
                let idle = state.recognizer_last_used.elapsed();
                if !crate::model::recognizer::should_unload_recognizer(
                    minutes, assembled, busy, idle,
                ) {
                    return None;
                }
                let taken = state.recognizer.lock().take();
                state.set_status_message(format!(
                    "识别器已空闲 {minutes} 分钟，自动释放约 600MB（下次识别会自动重新装配）"
                ));
                cx.notify();
                taken
            })
        });
        // 在实体 update 之外真正析构（约 600MB，别压在持有 AppState 租借的闭包里）
        drop(taken);
    })
    .detach();
}

/// 后台识别线程回传给前台的进度事件。
enum RecognizeOutcome {
    /// 单张完成（Err 表示这张系统性失败；业务失败体现在 Recognition.status 里）
    Done {
        idx: usize,
        path: PathBuf,
        filename: String,
        result: Result<photo_domain::Recognition, photo_recognize::RecognizeError>,
    },
    /// 模型/名录库不可用：整批中止
    Fatal(String),
    /// 后台 worker 退出（跑完或被取消，且后台落库事务已刷完）——前台据此收尾并停掉轮询
    Finished,
}

/// 单条待落库的识别记录（相对路径 + 识别结论 + 拍摄时间）。
struct PendingPersist {
    rel_path: String,
    recognition: photo_domain::Recognition,
    date_taken: Option<String>,
}

/// 自动识别 / 重认落库前的重认保护（§5.2）：
/// 若 `folder_db` 中该照片已有旧识别记录，经 `photo_domain::merge_recognition` 保留其中全部
/// 人工主体（`source != Auto || verified`）并剔除与人工主体重叠的新自动框。
fn merge_with_existing_recognition(
    folder_db: Option<&FolderDb>,
    rel_path: &str,
    new_rec: photo_domain::Recognition,
) -> photo_domain::Recognition {
    let old = folder_db.and_then(|db| match db.get_recognition(rel_path) {
        Ok(rec) => rec,
        Err(e) => {
            tracing::warn!("读取旧识别记录失败（跳过重认合并保护） {rel_path}: {e}");
            None
        }
    });
    if old.is_none() {
        return new_rec;
    }
    photo_domain::merge_recognition(old.as_ref(), new_rec)
}

/// 统一的识别结果落库与全局索引同步（批量识别与手动框选共用同一套逻辑）。
fn persist_recognitions(
    folder_db: Option<&FolderDb>,
    global_db: Option<&GlobalDb>,
    dir: &Path,
    entries: &[PendingPersist],
) {
    if entries.is_empty() {
        return;
    }
    if let Some(db) = folder_db {
        let refs: Vec<(&str, &photo_domain::Recognition)> = entries
            .iter()
            .map(|e| (e.rel_path.as_str(), &e.recognition))
            .collect();
        if let Err(e) = db.upsert_recognitions_batch(&refs) {
            tracing::warn!("写入 folder_db 识别结果失败（{} 条）: {e}", refs.len());
        }
    }
    if let Some(gdb) = global_db {
        for entry in entries {
            let (folder_str, file_rel) =
                photo_engine::global_db::canonical_photo_key(dir, &entry.rel_path);
            let rows = SpeciesRow::from_recognition(
                &folder_str,
                &file_rel,
                &entry.recognition,
                entry.date_taken.as_deref(),
            );
            if let Err(e) = gdb.replace_photo_rows(&folder_str, &file_rel, &rows) {
                tracing::warn!("同步 global.db 识别索引失败 {}: {e}", entry.rel_path);
            }
        }
    }
}

/// 复用 `source_file_of` 从 `CaptureMeta` 构造识别用 `Capture`，保留 `file_size` 与真实格式。
fn capture_from_meta(meta: &CaptureMeta) -> photo_domain::Capture {
    let source = source_file_of(meta).unwrap_or_else(|| {
        let path = PathBuf::from(&meta.primary_path);
        let format = path
            .extension()
            .and_then(|e| e.to_str())
            .and_then(ImageFormat::from_extension)
            .unwrap_or(ImageFormat::Jpeg);
        SourceFile {
            path,
            format,
            file_size: meta.file_size,
        }
    });
    photo_domain::Capture {
        base_name: meta.base_name.clone(),
        source_files: vec![source],
        primary_index: 0,
    }
}

/// 批量识别 1-slot 预取解码：优先读已缓存的 2560px 母版字节快解，未命中再走识别专用快速解码。
fn decode_for_prefetch(
    image_manager: &ImageManager,
    source: &SourceFile,
) -> Option<image::DynamicImage> {
    const RECOGNIZE_MAX_SIDE: u32 = 2048;
    if let Some(bytes) = image_manager.cached_master_bytes(source)
        && let Ok(img) =
            photo_engine::thumbnail::decode_bytes_for_recognition(&bytes, RECOGNIZE_MAX_SIDE)
    {
        return Some(img);
    }
    photo_engine::thumbnail::decode_image_for_recognition(
        &source.path,
        &source.format,
        RECOGNIZE_MAX_SIDE,
    )
    .ok()
}

/// 单张识别结果回填内存摘要（**只在前台线程调用**；落库已在后台线程统一完成）。
fn apply_recognition_meta(
    state: &mut AppState,
    idx: usize,
    path: &Path,
    result: &Result<photo_domain::Recognition, photo_recognize::RecognizeError>,
) {
    let Ok(recognition) = result else {
        return;
    };
    let Some(idx) = state
        .items
        .get(idx)
        .filter(|m| Path::new(&m.primary_path) == path)
        .map(|_| idx)
        .or_else(|| {
            state
                .items
                .iter()
                .position(|m| Path::new(&m.primary_path) == path)
        })
    else {
        return;
    };
    if let Some(meta) = state.items.get_mut(idx) {
        meta.enrich_with_recognition(recognition);
    }
}

/// 状态栏/日志里的识别器名（BioCLIP 是唯一后端）
const BACKEND_LABEL: &str = "BioCLIP（全物种）";

/// 确保常驻识别器已装配（**在后台线程调用**；已装配则原地热更新地区掩码）。
pub(crate) fn ensure_recognizer(
    slot: &SharedRecognizer,
    models_dir: &Path,
    catalog_db: &Path,
    region: &str,
) -> Result<(), String> {
    let mut guard = slot.lock();
    if let Some(recognizer) = guard.as_mut() {
        recognizer.set_region(region);
        return Ok(());
    }
    match photo_recognize::Recognizer::with_region(models_dir, catalog_db, region) {
        Ok(recognizer) => {
            tracing::info!(
                "识别器装配完成（常驻缓存）：主后端 {}（{}），专职鸟分 {:?}({:?})，资产版本 {:?}",
                recognizer.classifier_backend(),
                BACKEND_LABEL,
                recognizer.bird_classifier_backend(),
                recognizer.bird_classifier_execution_backend(),
                recognizer.asset_version()
            );
            *guard = Some(recognizer);
            Ok(())
        }
        Err(e) => {
            let msg = format!("初始化识别模型失败（{BACKEND_LABEL}）：{e}");
            tracing::warn!("{msg}");
            Err(msg)
        }
    }
}

// ── 统计页（全局物种统计 → 照片记录） ──

const STATS_PHOTO_LIMIT: usize = 240;

/// 选中统计页左栏某物种：从全局索引查它的照片记录、12 月目击频次与拍摄日期，
/// 并解析各自文件夹的缩略图缓存路径。
pub fn select_stats_species(state: &mut AppState, species: &str) {
    let species_changed = state.stats_selected_species.as_deref() != Some(species);
    let Some(gdb) = state.global_db.clone() else {
        state.stats_selected_species = Some(species.to_string());
        state.stats_photos.clear();
        state.stats_photo_total = 0;
        state.atlas_monthly_counts = [0; 12];
        state.atlas_photo_dates.clear();
        if species_changed {
            state.atlas_selected_hotspot = None;
        }
        return;
    };
    let all = gdb.photos_of_species(species).unwrap_or_default();
    let monthly_counts = gdb.species_monthly_counts(species).unwrap_or([0; 12]);
    let photo_dates: HashMap<String, String> = gdb
        .photos_of_species_with_date(species)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(full_path, date)| date.map(|d| (full_path, d)))
        .collect();

    let alive: Vec<(String, String, PathBuf, u64)> = all
        .into_iter()
        .filter_map(|(folder, rel_path)| {
            let full_path = Path::new(&folder).join(&rel_path);
            let meta = std::fs::metadata(&full_path).ok()?;
            Some((folder, rel_path, full_path, meta.len()))
        })
        .collect();
    let total = alive.len();
    let mut per_folder: HashMap<String, ImageManager> = HashMap::new();
    let photos: Vec<StatsPhoto> = alive
        .into_iter()
        .take(STATS_PHOTO_LIMIT)
        .map(|(folder, rel_path, full_path, file_size)| {
            let thumb_path = crate::image::cached_thumb_path_in_folder_with_size(
                &mut per_folder,
                &folder,
                &rel_path,
                file_size,
            );
            StatsPhoto {
                full_path,
                thumb_path,
                folder,
                rel_path,
            }
        })
        .collect();
    state.stats_selected_species = Some(species.to_string());
    state.stats_photos = photos;
    state.stats_photo_total = total;
    state.atlas_monthly_counts = monthly_counts;
    state.atlas_photo_dates = photo_dates;
    if species_changed {
        state.atlas_selected_hotspot = None;
    }
}

/// 统计页右栏点击某张照片：跳到它所在文件夹并选中（跨文件夹时先扫描）。
pub fn open_stats_photo(
    state_entity: Entity<AppState>,
    folder: String,
    rel_path: String,
    cx: &mut App,
) {
    let full = Path::new(&folder).join(&rel_path);
    let same_dir = state_entity
        .read(cx)
        .current_dir
        .as_deref()
        .is_some_and(|d| d == Path::new(&folder));

    if same_dir {
        let rescan = state_entity.update(cx, |state, cx| {
            let mut rescan = None;
            if state.is_scanning {
                state.pending_select_path = Some(full.to_string_lossy().to_string());
                rescan = Some(state.scan_recursive);
            } else if let Some(idx) = state
                .items
                .iter()
                .position(|m| Path::new(&m.primary_path) == full)
            {
                if !state.display_order.contains(&idx) {
                    state.criteria = Default::default();
                    state.recompute_pipeline();
                    state.set_status_message("目标照片被筛选隐藏，已清除筛选");
                }
                if let Some(group) = state
                    .stack_groups
                    .iter_mut()
                    .find(|g| g.members.contains(&idx))
                {
                    group.active = idx;
                }
                state.select_single(idx);
            } else if full.is_file() {
                state.pending_select_path = Some(full.to_string_lossy().to_string());
                rescan = Some(state.scan_recursive);
            } else {
                state.set_status_message(format!("当前目录里找不到该照片：{rel_path}"));
            }
            state.view_mode = ViewMode::Grid;
            cx.notify();
            rescan
        });
        if let Some(recursive) = rescan {
            start_scan(state_entity, PathBuf::from(&folder), recursive, cx);
        }
    } else {
        state_entity.update(cx, |state, cx| {
            state.pending_select_path = Some(full.to_string_lossy().to_string());
            state.view_mode = ViewMode::Grid;
            cx.notify();
        });
        let recursive = state_entity.read(cx).app_config.include_subdirectories;
        start_scan(state_entity, PathBuf::from(&folder), recursive, cx);
    }
}

/// 预览手动框选识别（漏检补充）：对用户框选的区域跑识别（跳过 YOLO 检测），
/// 结果作为**新主体**追加进该照片已有的 subjects，落 folder_db + 全局索引。
pub fn start_region_recognition(
    state_entity: Entity<AppState>,
    path: PathBuf,
    bbox: BBox,
    cx: &mut App,
) {
    let Some((shared, image_manager, capture, region, generation, region_gen)) =
        state_entity.update(cx, |state, cx| {
            if state.region_recognizing || state.is_scanning {
                if state.is_scanning {
                    state.region_bbox = None;
                }
                return None;
            }
            state.region_recognizing = true;
            state.region_recog_gen = state.region_recog_gen.wrapping_add(1);
            let region_gen = state.region_recog_gen;
            state.recognizer_last_used = Instant::now();
            state.set_status_message("框选识别中…（右键或 Esc 取消）".to_string());
            cx.notify();

            let capture = state
                .items
                .iter()
                .find(|m| Path::new(&m.primary_path) == path)
                .map(capture_from_meta)
                .unwrap_or_else(|| {
                    let format = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .and_then(ImageFormat::from_extension)
                        .unwrap_or(ImageFormat::Jpeg);
                    let file_size = std::fs::metadata(&path).ok().map(|m| m.len());
                    photo_domain::Capture {
                        base_name: path
                            .file_stem()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_string(),
                        source_files: vec![SourceFile {
                            path: path.clone(),
                            format,
                            file_size,
                        }],
                        primary_index: 0,
                    }
                });

            Some((
                state.recognizer.clone(),
                state.image_manager.clone(),
                capture,
                state.app_config.recognition_region.clone(),
                state.scan_generation,
                region_gen,
            ))
        })
    else {
        return;
    };

    let Some(data_root) = super::super::app_state::data_root() else {
        state_entity.update(cx, |state, cx| {
            if state.region_recog_gen == region_gen {
                state.region_recognizing = false;
                state.region_bbox = None;
            }
            state.set_status_message("无法定位模型与名录库数据目录 (PHOTO_DATA_DIR)");
            cx.notify();
        });
        return;
    };
    let models_dir = data_root.join("models");
    let catalog_db = data_root.join("data/bird_catalog.db");

    cx.spawn(async move |async_cx: &mut gpui_kit::AsyncApp| {
        let result: Result<photo_domain::Recognition, String> = async_cx
            .background_executor()
            .spawn(async move {
                ensure_recognizer(&shared, &models_dir, &catalog_db, &region)?;
                let cached_bytes = capture
                    .source_files
                    .get(capture.primary_index)
                    .and_then(|src| image_manager.cached_master_bytes(src));

                let mut guard = shared.lock();
                let Some(recognizer) = guard.as_mut() else {
                    return Err("识别器未就绪".to_string());
                };
                recognizer.set_region(&region);
                let input = match cached_bytes.as_deref() {
                    Some(bytes) => photo_recognize::RecognizeInput::CachedBytes {
                        capture: &capture,
                        bytes,
                    },
                    None => photo_recognize::RecognizeInput::Capture(&capture),
                };
                recognizer
                    .recognize_input(input, photo_recognize::RecognizeMode::Region(bbox), None)
                    .map_err(|e| e.to_string())
            })
            .await;

        let _ = async_cx.update(|cx| {
            state_entity.update(cx, |state, cx| {
                // 用户取消框选、切图或重扫后世代号已推进：丢弃迟到结果，绝不把已取消的框写回
                if !crate::model::region::is_region_result_current(
                    generation,
                    state.scan_generation,
                    region_gen,
                    state.region_recog_gen,
                ) {
                    return;
                }
                state.region_recognizing = false;
                // 识别完成（无论成败）即收起临时橙色框选叠加层，避免孤立框滞留画布；
                // 成功追加的新主体由 `meta.subjects` 真实主体框承接并支持一键删除。
                state.region_bbox = None;
                match result {
                    Err(e) => state.set_status_message(format!("框选识别失败：{e}")),
                    Ok(rec) => apply_region_recognition(state, &path, rec),
                }
                cx.notify();
            });
        });
    })
    .detach();
}

/// 把框选识别结果合并进该照片已有识别（**只在前台线程调用**）。
fn apply_region_recognition(
    state: &mut AppState,
    path: &Path,
    region_rec: photo_domain::Recognition,
) {
    let subject = match region_rec.subjects.first() {
        Some(s) if s.taxon.is_some() => s.clone(),
        Some(s) => {
            let msg = s.failure.user_message();
            state.set_status_message(format!(
                "框选识别未得到物种结论{}",
                if msg.is_empty() {
                    String::new()
                } else {
                    format!("（{msg}）")
                }
            ));
            return;
        }
        None => {
            state.set_status_message("框选识别未得到物种结论".to_string());
            return;
        }
    };
    let display = subject
        .taxon
        .as_ref()
        .map(|t| t.display_name())
        .unwrap_or_default();

    let dir = state.current_dir.clone();
    let db = state.folder_db.clone();
    let gdb = state.global_db.clone();
    let (Some(dir), Some(db)) = (dir, db) else {
        state.set_status_message("框选识别完成，但当前没有打开的文件夹数据库".to_string());
        return;
    };
    let Ok(rel) = path.strip_prefix(&dir) else {
        state.set_status_message("框选识别完成，但无法定位文件的相对路径".to_string());
        return;
    };
    let rel_str = rel.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/");

    let merged = match db.get_recognition(&rel_str).ok().flatten() {
        Some(existing) => existing.append_subject(subject),
        None => {
            let mut rec = region_rec;
            for s in &mut rec.subjects {
                s.source = photo_domain::SubjectSource::ManualRegion;
            }
            rec
        }
    };

    let idx = state
        .items
        .iter()
        .position(|m| Path::new(&m.primary_path) == path);
    let date_taken = idx.and_then(|i| state.items.get_mut(i)).and_then(|meta| {
        meta.enrich_with_recognition(&merged);
        meta.date_taken.clone()
    });

    let subject_count = merged.subjects.len();
    let added_subject_idx = merged.subjects.last().map(|s| s.index);
    persist_recognitions(
        Some(&db),
        gdb.as_ref(),
        &dir,
        &[PendingPersist {
            rel_path: rel_str,
            recognition: merged,
            date_taken,
        }],
    );

    // 预览态立即显露并聚焦新加入的主体框（自带画布一键删除 `×` 与右键删除，误框可立即撤销）
    if state.view_mode == ViewMode::Preview
        && state
            .primary_selected_meta()
            .is_some_and(|m| Path::new(&m.primary_path) == path)
    {
        state.show_bbox = true;
        if let Some(new_idx) = added_subject_idx {
            state.selected_subject_index = Some(new_idx);
        }
    }

    state.set_status_message(format!(
        "框选识别：{display}（已作为新主体加入，共 {subject_count} 个主体）"
    ));
}

/// 批量识别作业快照（前台一次性提取，后台线程零锁消费）。
struct RecognizeJob {
    idx: usize,
    path: PathBuf,
    filename: String,
    capture: photo_domain::Capture,
    focus_override: Option<photo_domain::FocusPoint>,
    date_taken: Option<String>,
}

/// 启动物种识别管线（§5.6）
pub fn start_recognition(
    state_entity: Entity<AppState>,
    only_unrecognized: bool,
    force_all: bool,
    cx: &mut App,
) {
    const TICK_MS: u64 = 100;
    const PERSIST_BATCH_SIZE: usize = 8;

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_flag = cancel.clone();

    let Some((
        jobs,
        shared_recognizer,
        image_manager,
        folder_db,
        global_db,
        current_dir,
        region,
        recognize_options,
        generation,
    )) = state_entity.update(cx, |state, cx| {
        if state.is_recognizing || state.is_scanning {
            return None;
        }
        state.is_recognizing = true;
        state.recognizer_last_used = Instant::now();
        state.recognize_cancel = cancel.clone();
        state.recognize_done = 0;
        state.recognize_current.clear();

        let targets: Vec<usize> = if force_all {
            (0..state.items.len()).collect()
        } else if only_unrecognized {
            state
                .items
                .iter()
                .enumerate()
                .filter(|(_, m)| m.recognition_status.is_none())
                .map(|(i, _)| i)
                .collect()
        } else {
            state.mark_indices()
        };

        state.recognize_total = targets.len() as u32;
        cx.notify();

        let detection_source = state.app_config.detection_source;
        let jobs: Vec<RecognizeJob> = targets
            .into_iter()
            .filter_map(|i| {
                let meta = state.items.get(i)?;
                let path = PathBuf::from(&meta.primary_path);
                let filename = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                let focus_override = match detection_source {
                    photo_config::DetectionSource::Focus => meta.focus_point,
                    photo_config::DetectionSource::Yolo => None,
                };
                Some(RecognizeJob {
                    idx: i,
                    path,
                    filename,
                    capture: capture_from_meta(meta),
                    focus_override,
                    date_taken: meta.date_taken.clone(),
                })
            })
            .collect();

        let tile_detection = match state.app_config.tile_detection {
            photo_config::TileDetectionMode::Auto => photo_recognize::TileDetectionMode::Auto,
            photo_config::TileDetectionMode::Always => photo_recognize::TileDetectionMode::Always,
            photo_config::TileDetectionMode::Off => photo_recognize::TileDetectionMode::Off,
        };
        let recognize_options = photo_recognize::RecognizeOptions {
            tile_detection,
            max_subjects: state.app_config.recognition_max_subjects,
            ..photo_recognize::RecognizeOptions::default()
        };

        Some((
            jobs,
            state.recognizer.clone(),
            state.image_manager.clone(),
            state.folder_db.clone(),
            state.global_db.clone(),
            state.current_dir.clone(),
            state.app_config.recognition_region.clone(),
            recognize_options,
            state.scan_generation,
        ))
    })
    else {
        return;
    };

    if jobs.is_empty() {
        state_entity.update(cx, |state, cx| {
            state.is_recognizing = false;
            cx.notify();
        });
        return;
    }

    let Some(data_root) = super::super::app_state::data_root() else {
        state_entity.update(cx, |state, cx| {
            state.is_recognizing = false;
            state.set_status_message("无法定位模型与名录库数据目录 (PHOTO_DATA_DIR)");
            cx.notify();
        });
        return;
    };

    let models_dir = data_root.join("models");
    let catalog_db = data_root.join("data/bird_catalog.db");

    let (tx, rx) = std::sync::mpsc::channel::<RecognizeOutcome>();

    cx.spawn(async move |async_cx: &mut gpui_kit::AsyncApp| {
        async_cx
            .background_executor()
            .spawn(async move {
                if let Err(msg) =
                    ensure_recognizer(&shared_recognizer, &models_dir, &catalog_db, &region)
                {
                    let _ = tx.send(RecognizeOutcome::Fatal(msg));
                    let _ = tx.send(RecognizeOutcome::Finished);
                    return;
                }

                let (pre_tx, pre_rx) =
                    std::sync::mpsc::sync_channel::<(RecognizeJob, Option<image::DynamicImage>)>(1);
                let decode_cancel = cancel_flag.clone();
                let decoder = std::thread::spawn(move || {
                    for job in jobs {
                        if decode_cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let decoded = job
                            .capture
                            .source_files
                            .get(job.capture.primary_index)
                            .and_then(|src| decode_for_prefetch(&image_manager, src));
                        if decode_cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        if pre_tx.send((job, decoded)).is_err() {
                            break;
                        }
                    }
                });

                let mut pending_persist: Vec<PendingPersist> =
                    Vec::with_capacity(PERSIST_BATCH_SIZE);

                while let Ok((job, decoded)) = pre_rx.recv() {
                    if cancel_flag.load(Ordering::Relaxed) {
                        break;
                    }

                    let input = match decoded {
                        Some(image) => photo_recognize::RecognizeInput::Decoded {
                            base_name: &job.capture.base_name,
                            image,
                        },
                        None => photo_recognize::RecognizeInput::Capture(&job.capture),
                    };
                    let mode = photo_recognize::RecognizeMode::Auto {
                        focus_override: job.focus_override,
                    };
                    let result = {
                        let mut guard = shared_recognizer.lock();
                        match guard.as_mut() {
                            Some(recognizer) => {
                                recognizer.set_region(&region);
                                recognizer.recognize_input_with_options(
                                    input,
                                    mode,
                                    recognize_options,
                                    None,
                                )
                            }
                            None => Err(photo_recognize::RecognizeError::ModelLoad(
                                "识别器未就绪".to_string(),
                            )),
                        }
                    };

                    if cancel_flag.load(Ordering::Relaxed) {
                        break;
                    }

                    let rel_str = current_dir.as_deref().and_then(|dir| {
                        job.path
                            .strip_prefix(dir)
                            .ok()
                            .map(|rel| rel.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/"))
                    });
                    let result = match (result, rel_str.as_deref()) {
                        (Ok(new_rec), Some(rel)) => Ok(merge_with_existing_recognition(
                            folder_db.as_ref(),
                            rel,
                            new_rec,
                        )),
                        (other, _) => other,
                    };

                    let persist_entry = match (&result, rel_str) {
                        (Ok(recognition), Some(rel_path)) => Some(PendingPersist {
                            rel_path,
                            recognition: recognition.clone(),
                            date_taken: job.date_taken,
                        }),
                        _ => None,
                    };

                    if tx
                        .send(RecognizeOutcome::Done {
                            idx: job.idx,
                            path: job.path,
                            filename: job.filename,
                            result,
                        })
                        .is_err()
                    {
                        cancel_flag.store(true, Ordering::Relaxed);
                        break;
                    }

                    if let (Some(entry), Some(dir)) = (persist_entry, current_dir.as_deref()) {
                        pending_persist.push(entry);
                        if pending_persist.len() >= PERSIST_BATCH_SIZE {
                            persist_recognitions(
                                folder_db.as_ref(),
                                global_db.as_ref(),
                                dir,
                                &pending_persist,
                            );
                            pending_persist.clear();
                        }
                    }
                }

                drop(pre_rx);
                let _ = decoder.join();

                if !pending_persist.is_empty()
                    && let Some(dir) = current_dir.as_deref()
                {
                    persist_recognitions(
                        folder_db.as_ref(),
                        global_db.as_ref(),
                        dir,
                        &pending_persist,
                    );
                }

                let _ = tx.send(RecognizeOutcome::Finished);
            })
            .detach();

        loop {
            async_cx
                .background_executor()
                .timer(Duration::from_millis(TICK_MS))
                .await;

            let keep_running = async_cx.update(|cx| {
                state_entity.update(cx, |state, cx| {
                    use RecognizeOutcome as Out;

                    if state.scan_generation != generation
                        || !Arc::ptr_eq(&state.recognize_cancel, &cancel)
                    {
                        return false;
                    }
                    let mut applied = 0usize;
                    let mut finished = false;
                    let mut fatal = None;

                    while let Ok(outcome) = rx.try_recv() {
                        match outcome {
                            Out::Done {
                                idx,
                                path,
                                filename,
                                result,
                            } => {
                                apply_recognition_meta(state, idx, &path, &result);
                                state.recognize_done += 1;
                                state.recognize_current = filename;
                                applied += 1;
                            }
                            Out::Fatal(msg) => fatal = Some(msg),
                            Out::Finished => finished = true,
                        }
                    }

                    if let Some(msg) = fatal {
                        state.is_recognizing = false;
                        state.set_status_message(msg);
                        cx.notify();
                        return false;
                    }

                    if finished || !state.is_recognizing {
                        let (done, total) = (state.recognize_done, state.recognize_total);
                        state.is_recognizing = false;
                        state.recompute_pipeline();
                        state.set_status_message(if done < total {
                            format!("识别已取消：完成 {done}/{total}")
                        } else {
                            format!("识别完成：{done} 张")
                        });
                        cx.notify();
                        return false;
                    }

                    if applied > 0 {
                        cx.notify();
                    }
                    true
                })
            });

            if !keep_running {
                break;
            }
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use photo_domain::{CnLevel, RecognitionFailureStage, RecognitionStatus, TaxonMatch};

    fn recognition(taxon: Option<TaxonMatch>) -> photo_domain::Recognition {
        photo_domain::Recognition {
            status: RecognitionStatus::Confirmed,
            taxon,
            class_index: Some(7),
            confidence: Some(88.5),
            bbox: None,
            candidates: Vec::new(),
            failure_stage: RecognitionFailureStage::None,
            recognized_at: "2026-01-01T00:00:00Z".to_string(),
            subjects: Vec::new(),
        }
    }

    fn empty_meta() -> CaptureMeta {
        let capture = photo_domain::Capture {
            base_name: "IMG_0001".to_string(),
            source_files: Vec::new(),
            primary_index: 0,
        };
        CaptureMeta::from_capture(&capture, 0)
    }

    fn temp_dbs(tag: &str) -> (PathBuf, FolderDb, GlobalDb) {
        let base = std::env::temp_dir().join(format!("ftpt-index-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let photo_dir = base.join("photos");
        std::fs::create_dir_all(&photo_dir).expect("建照片目录");
        let db = FolderDb::open_in_dir(&photo_dir).expect("开 folder_db");
        let gdb = GlobalDb::open(&base.join("data")).expect("开 global_db");
        (photo_dir, db, gdb)
    }

    fn crow() -> photo_domain::Recognition {
        recognition(Some(TaxonMatch {
            taxon_id: Some(42),
            cn_name: "大嘴乌鸦".to_string(),
            latin_name: "Corvus macrorhynchos".to_string(),
            cn_level: CnLevel::Species,
            ranks: vec![],
        }))
    }

    #[test]
    fn test_persist_recognitions_replaces_global_db_rows_without_zombies() {
        let (photo_dir, db, gdb) = temp_dbs("persist_replace");
        let make_subject = |index: u32, cn: &str, latin: &str| photo_domain::SubjectRecognition {
            index,
            bbox: BBox::new(0.1, 0.1, 0.5, 0.5),
            taxon: Some(TaxonMatch {
                taxon_id: Some(index as i64 + 1),
                cn_name: cn.to_string(),
                latin_name: latin.to_string(),
                cn_level: CnLevel::Species,
                ranks: vec![],
            }),
            class_index: Some(index),
            confidence: Some(85.0),
            candidates: vec![],
            failure: RecognitionFailureStage::None,
            source: photo_domain::SubjectSource::Auto,
            verified: false,
        };

        let mut three = crow();
        three.subjects = vec![
            make_subject(0, "大嘴乌鸦", "Corvus macrorhynchos"),
            make_subject(1, "白头鹎", "Pycnonotus sinensis"),
            make_subject(2, "麻雀", "Passer montanus"),
        ];
        persist_recognitions(
            Some(&db),
            Some(&gdb),
            &photo_dir,
            &[PendingPersist {
                rel_path: "multi.jpg".to_string(),
                recognition: three,
                date_taken: Some("2025:04:01 08:00:00".to_string()),
            }],
        );
        assert_eq!(gdb.species_stats().expect("统计").len(), 3);
        assert_eq!(
            db.get_recognition("multi.jpg")
                .expect("读 folder_db")
                .expect("有记录")
                .subjects
                .len(),
            3
        );

        let mut one = crow();
        one.subjects = vec![make_subject(0, "大嘴乌鸦", "Corvus macrorhynchos")];
        persist_recognitions(
            Some(&db),
            Some(&gdb),
            &photo_dir,
            &[PendingPersist {
                rel_path: "multi.jpg".to_string(),
                recognition: one,
                date_taken: Some("2025:04:01 08:00:00".to_string()),
            }],
        );
        let stats = gdb.species_stats().expect("统计");
        assert_eq!(stats.len(), 1, "旧主体僵尸行应被清除");
        assert_eq!(stats[0].species_name, "大嘴乌鸦");

        let mut unrec = recognition(None);
        unrec.status = RecognitionStatus::Unrecognized;
        persist_recognitions(
            Some(&db),
            Some(&gdb),
            &photo_dir,
            &[PendingPersist {
                rel_path: "multi.jpg".to_string(),
                recognition: unrec,
                date_taken: None,
            }],
        );
        assert!(
            gdb.species_stats().expect("统计").is_empty(),
            "变为未识别后 global.db 行应清空"
        );
    }

    #[test]
    fn test_capture_from_meta_preserves_file_size_and_format() {
        let mut meta = empty_meta();
        meta.primary_path = "/tmp/photos/bird.NEF".to_string();
        meta.file_size = Some(42_000_000);
        let cap = capture_from_meta(&meta);
        assert_eq!(cap.base_name, "IMG_0001");
        assert_eq!(cap.source_files.len(), 1);
        assert_eq!(cap.source_files[0].file_size, Some(42_000_000));
        assert_eq!(cap.source_files[0].format, ImageFormat::Raw("NEF".to_string()));
    }

    #[test]
    fn test_domain_enrich_with_recognition_replaces_ui_patch() {
        let mut meta = empty_meta();
        let mut r = recognition(None);
        r.status = RecognitionStatus::Confirmed;
        r.confidence = None;
        r.subjects = vec![photo_domain::SubjectRecognition {
            index: 0,
            bbox: BBox::new(0.1, 0.1, 0.5, 0.5),
            taxon: Some(TaxonMatch {
                taxon_id: None,
                cn_name: String::new(),
                latin_name: "Padda oryzivora".to_string(),
                cn_level: CnLevel::Missing,
                ranks: vec![],
            }),
            class_index: Some(7),
            confidence: Some(68.3),
            candidates: vec![photo_domain::TaxonCandidate {
                class_index: 9,
                confidence: 60.0,
                taxon: None,
            }],
            failure: RecognitionFailureStage::None,
            source: photo_domain::SubjectSource::Auto,
            verified: false,
        }];
        meta.enrich_with_recognition(&r);
        assert_eq!(meta.taxon_name.as_deref(), Some("Padda oryzivora"));
        assert_eq!(meta.taxon_confidence, Some(68.3));
        let gap = meta.taxon_gap.expect("回退主体有候选 → 应有间隔");
        assert!((gap - 8.3).abs() < 0.01, "间隔应约为 8.3，实际 {gap}");
        assert_eq!(meta.recognition_status, Some(RecognitionStatus::Confirmed));
    }

    #[test]
    fn test_merge_with_existing_recognition_protects_manual_subjects_on_rerecognize() {
        let (photo_dir, db, gdb) = temp_dbs("merge_protect");
        let manual_box = BBox::new(0.10, 0.10, 0.40, 0.40);
        let other_box = BBox::new(0.60, 0.60, 0.90, 0.90);

        let mut old = crow();
        old.subjects = vec![photo_domain::SubjectRecognition {
            index: 0,
            bbox: manual_box,
            taxon: Some(TaxonMatch {
                taxon_id: Some(10),
                cn_name: "手定白鹭".to_string(),
                latin_name: "Egretta garzetta".to_string(),
                cn_level: CnLevel::Species,
                ranks: vec![],
            }),
            class_index: None,
            confidence: None,
            candidates: vec![],
            failure: RecognitionFailureStage::None,
            source: photo_domain::SubjectSource::Manual,
            verified: true,
        }];
        persist_recognitions(
            Some(&db),
            Some(&gdb),
            &photo_dir,
            &[PendingPersist {
                rel_path: "flock.jpg".to_string(),
                recognition: old,
                date_taken: Some("2026:10:24 08:00:00".to_string()),
            }],
        );

        let mut new_rec = crow();
        new_rec.subjects = vec![
            photo_domain::SubjectRecognition {
                index: 0,
                bbox: BBox::new(0.11, 0.11, 0.41, 0.41),
                taxon: Some(TaxonMatch {
                    taxon_id: Some(99),
                    cn_name: "误认物种".to_string(),
                    latin_name: "Wrong sp".to_string(),
                    cn_level: CnLevel::Species,
                    ranks: vec![],
                }),
                class_index: Some(99),
                confidence: Some(90.0),
                candidates: vec![],
                failure: RecognitionFailureStage::None,
                source: photo_domain::SubjectSource::Auto,
                verified: false,
            },
            photo_domain::SubjectRecognition {
                index: 1,
                bbox: other_box,
                taxon: Some(TaxonMatch {
                    taxon_id: Some(20),
                    cn_name: "苍鹭".to_string(),
                    latin_name: "Ardea cinerea".to_string(),
                    cn_level: CnLevel::Species,
                    ranks: vec![],
                }),
                class_index: Some(20),
                confidence: Some(82.0),
                candidates: vec![],
                failure: RecognitionFailureStage::None,
                source: photo_domain::SubjectSource::Auto,
                verified: false,
            },
        ];

        let merged = merge_with_existing_recognition(Some(&db), "flock.jpg", new_rec);
        persist_recognitions(
            Some(&db),
            Some(&gdb),
            &photo_dir,
            &[PendingPersist {
                rel_path: "flock.jpg".to_string(),
                recognition: merged,
                date_taken: Some("2026:10:24 08:00:00".to_string()),
            }],
        );

        let saved = db.get_recognition("flock.jpg").unwrap().expect("应存在");
        assert_eq!(saved.subjects.len(), 2);
        assert_eq!(saved.subjects[0].taxon.as_ref().unwrap().cn_name, "手定白鹭");
        assert_eq!(saved.subjects[0].source, photo_domain::SubjectSource::Manual);
        assert!(saved.subjects[0].verified);
        assert_eq!(saved.subjects[1].taxon.as_ref().unwrap().cn_name, "苍鹭");
        assert_eq!(saved.subjects[1].source, photo_domain::SubjectSource::Auto);

        let names: Vec<String> = gdb
            .species_stats()
            .unwrap()
            .into_iter()
            .map(|s| s.species_name)
            .collect();
        assert!(names.contains(&"手定白鹭".to_string()));
        assert!(names.contains(&"苍鹭".to_string()));
        assert!(!names.contains(&"误认物种".to_string()));
    }

    #[test]
    fn test_select_stats_species_populates_atlas_monthly_counts_and_photo_dates() {
        let (photo_dir, _db, gdb) = temp_dbs("atlas_select");
        let p1 = photo_dir.join("a.jpg");
        let p2 = photo_dir.join("b.jpg");
        std::fs::write(&p1, b"jpg1").expect("写测试文件");
        std::fs::write(&p2, b"jpg2").expect("写测试文件");
        let folder = photo_dir.to_string_lossy().to_string();

        gdb.replace_folder(
            &folder,
            &[
                SpeciesRow {
                    folder: folder.clone(),
                    rel_path: "a.jpg".to_string(),
                    subject_index: 0,
                    species_name: "普通翠鸟".to_string(),
                    confidence: Some(95.0),
                    status: "confirmed".to_string(),
                    date_taken: Some("2025:11:04 07:30:00".to_string()),
                    updated_at: "2026-01-01T00:00:00Z".to_string(),
                },
                SpeciesRow {
                    folder: folder.clone(),
                    rel_path: "b.jpg".to_string(),
                    subject_index: 0,
                    species_name: "普通翠鸟".to_string(),
                    confidence: Some(92.0),
                    status: "confirmed".to_string(),
                    date_taken: Some("2026-04-12T08:00:00".to_string()),
                    updated_at: "2026-01-01T00:00:00Z".to_string(),
                },
            ],
        )
        .unwrap();

        let mut state = AppState::new();
        state.global_db = Some(gdb);
        state.atlas_selected_hotspot = Some("/old/dir".to_string());

        select_stats_species(&mut state, "普通翠鸟");
        assert_eq!(state.stats_selected_species.as_deref(), Some("普通翠鸟"));
        assert_eq!(state.stats_photo_total, 2);
        assert_eq!(state.atlas_monthly_counts, [0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, 0]);
        assert_eq!(
            state.atlas_photo_dates.get(&p1.to_string_lossy().into_owned()).map(String::as_str),
            Some("2025-11-04")
        );
        assert_eq!(
            state.atlas_photo_dates.get(&p2.to_string_lossy().into_owned()).map(String::as_str),
            Some("2026-04-12")
        );
        assert_eq!(state.atlas_selected_hotspot, None);

        // 无 global_db 时干净清空
        state.global_db = None;
        select_stats_species(&mut state, "普通翠鸟");
        assert_eq!(state.atlas_monthly_counts, [0; 12]);
        assert!(state.atlas_photo_dates.is_empty());
        assert!(state.stats_photos.is_empty());
    }
}
