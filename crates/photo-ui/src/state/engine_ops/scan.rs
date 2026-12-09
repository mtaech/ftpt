//! 目录扫描、缩略图管线与后台 EXIF 增量补提取。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use gpui_kit::{App, Entity};
use photo_domain::{CaptureMeta, FilterCriteria, ImageFormat, SourceFile};
use photo_engine::folder_db::{ExifCacheRow, FileEntry, FolderDb};
use photo_engine::global_db::{GlobalDb, SpeciesRow};
use photo_engine::scanner;

use crate::image::{THUMB_SIZE_GRID, source_file_of};
use crate::model::adjust::rel_path_of;

use super::super::app_state::AppState;
use super::copy::schedule_copy_preview_refresh;
use super::recognize::select_stats_species;

/// 启动目录扫描任务
pub fn start_scan(state_entity: Entity<AppState>, dir: PathBuf, recursive: bool, cx: &mut App) {
    let (
        generation,
        cancel_token,
        global_db,
        previous_dir,
        saved_position,
        recursive,
        is_removable,
        skip_raw,
        pending,
        caches_to_clear,
    ) = state_entity.update(cx, |state, cx| {
        // 换目录前先把上一张未落盘的调整参数写回：flush 用的是旧的 current_dir + folder_db，
        // 一旦 current_dir 先改了，相对路径就会算到新目录上（写错库或干脆写不进去）。
        // 跳转只属于本次目标目录/世代；改开别的目录必须取消旧跳转，而不是压掉新目录记忆。
        let pending = state.pending_select_path.take().filter(|path| {
            Path::new(path).strip_prefix(&dir).is_ok_and(|relative| {
                !relative.as_os_str().is_empty()
                    && relative
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_)))
            })
        });
        if pending.is_none() {
            state.remember_current_browse_position();
        }
        state.flush_browse_position();
        let previous_dir = state.current_dir.clone();
        let opening_new =
            previous_dir.as_deref() != Some(dir.as_path()) || state.scan_generation == 0;
        let saved_position = if state.app_config.remember_browse_position && pending.is_none() {
            state
                .app_config
                .browse_positions
                .iter()
                .find(|p| p.directory == dir.to_string_lossy() && p.is_valid())
                .cloned()
        } else {
            None
        };
        let recursive = if opening_new {
            saved_position
                .as_ref()
                .map(|p| p.recursive)
                .unwrap_or(recursive)
        } else {
            recursive
        };
        // 显式统计跳转到嵌套照片时必须扫到该路径，不能被单层默认范围挡住。
        let pending_nested = pending.as_ref().is_some_and(|path| {
            Path::new(path)
                .strip_prefix(&dir)
                .is_ok_and(|rel| rel.components().count() > 1)
        });
        let recursive = recursive || pending_nested;
        if opening_new && let Some(saved) = &saved_position {
            state.view_mode = match saved.view {
                photo_config::BrowseView::Grid => super::super::app_state::ViewMode::Grid,
                photo_config::BrowseView::Preview => super::super::app_state::ViewMode::Preview,
            };
        }
        state.flush_adjustments();
        state.adjust_path = None;
        state.adjust = Default::default();
        state.adjust_preview_toned = false;
        state.preview_histogram = None;
        state.preview_base_histogram = None;
        state.preview_clip_mask = None;
        state.preview_base_image = None;
        state.before_after_held = false;
        state.adjust_preview_16bit = false;
        state.preview_full_toned_params = None;
        state.preview_full_toned_request = None;
        state.adjust_full_settled = true;
        state.scan_generation = state.scan_generation.wrapping_add(1);
        state.scan_cancel.store(true, Ordering::Relaxed);
        let new_cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        state.scan_cancel = new_cancel.clone();
        // 扫描会替换列表及数据库；旧识别与重复检测不再拥有任何前台槽位。
        state.recognize_cancel.store(true, Ordering::Relaxed);
        state.is_recognizing = false;
        state.clear_region_box();
        state.recognize_done = 0;
        state.recognize_total = 0;
        state.recognize_current.clear();
        state.dup_cancel.store(true, Ordering::Relaxed);
        state.is_detecting_duplicates = false;
        state.dup_done = 0;
        state.dup_total = 0;
        state.thumb_done = 0;
        state.thumb_total = 0;
        state.thumb_scheduler = None;
        state.last_thumb_viewport_key.set((0, 0, 0, 0));
        let caches_to_clear = if previous_dir.as_deref() != Some(dir.as_path()) {
            (
                state.thumb_image_cache.clone(),
                state.preview_original_cache.clone(),
            )
        } else {
            (None, None)
        };
        state.is_scanning = true;
        // 记住这次扫描的递归模式：后续「重扫当前视图」（F5 / 删除 / 撤销 / 批量操作）
        // 都用它，而不是读配置——否则显式递归打开的视图（配置未勾）会在一次删除后被
        // 退回单层，子目录里的照片全部消失。
        state.scan_recursive = recursive;
        // 可移动设备（SD 卡 / CF / CFexpress / 读卡器）上默认跳过 RAW：卡上 RAW 解码与
        // 缩略图慢，且多只是 JPG 的备份（用户口径「卡上默认跳过 raw，只预览 jpg」）。
        // 设备判定在 app 层（scanner 只认选项）；记录进状态供状态栏解释与后续重扫复用。
        let removable = photo_engine::removable::drive_of_path(&dir);
        let is_removable = removable.is_some();
        let skip_raw = state.app_config.skip_raw_on_removable && is_removable;
        state.scan_skip_raw = skip_raw;
        state.scan_removable_device = if skip_raw {
            removable.and_then(|d| d.label.or(Some(d.path)))
        } else {
            None
        };
        state.scan_stage = Some("正在扫描文件...".to_string());
        state.scan_done = 0;
        state.scan_total = 0;
        // 「打开的是不是另一个目录」用于下面那条自愈判据（重扫当前视图不算）
        state.current_dir = Some(dir.clone());
        cx.notify();
        (
            state.scan_generation,
            new_cancel,
            state.global_db.clone(),
            previous_dir,
            saved_position,
            recursive,
            is_removable,
            skip_raw,
            pending,
            caches_to_clear,
        )
    });

    // 切到不同目录时释放旧目录的 GPU/解码缓存（在 state_entity.update 外调用，避免实体重入）
    if let Some(cache) = caches_to_clear.0 {
        cache.update(cx, |c, cx| c.clear(None, cx));
    }
    if let Some(cache) = caches_to_clear.1 {
        cache.update(cx, |c, cx| c.clear(None, cx));
    }

    let entity_clone = state_entity.clone();
    let dir_clone = dir.clone();

    cx.spawn(async move |async_cx| {
        let result = async_cx
            .background_executor()
            .spawn(async move {
                do_background_scan(
                    &dir_clone,
                    recursive,
                    is_removable,
                    skip_raw,
                    &cancel_token,
                    global_db,
                )
                .await
            })
            .await;

        // 「打开了一个顶层没有照片的目录」→ 自愈标志（下面 update 之后再重扫一次，
        // 不能在 update 里再调 start_scan：那会重入 update 直接 panic）
        let mut escalate = false;
        let mut scan_ok = false;
        let _ = async_cx.update(|cx| {
            state_entity.update(cx, |state, cx| {
                if state.scan_generation != generation {
                    return; // 旧代际扫描结果丢弃（§8.3 一致性机制）
                }
                state.is_scanning = false;
                state.scan_stage = None;

                match result {
                    Ok((metas, db)) => {
                        scan_ok = true;
                        state.items = metas;
                        state.browse_loaded_generation = Some(generation);
                        state.folder_db = db;
                        // 焦点图若已不在列表里（源文件被外部删除）：预览/调整槽位一起清掉，
                        // 别让面板继续挂着那张已经不存在的图
                        state.prune_preview_if_absent();
                        // 统计页右栏若正开着某物种，重建它的照片列表（失踪的行随之消失）
                        if let Some(species) = state.stats_selected_species.clone() {
                            select_stats_species(state, &species);
                        }
                        // 集中式缩略图缓存（`<config_dir>/thumbs`）：照片目录仅保留轻量 `.pt/data.db`，
                        // 可再生缩略图与大体积 RAW 母版集中落盘并由后台 LRU 上限管控，绝不污染照片目录或存储卡。
                        let thumb_cache_dir = photo_config::thumb_cache_dir().ok();
                        state.image_manager.set_cache_dir(thumb_cache_dir.clone());
                        if let Some(cache_dir) = thumb_cache_dir {
                            maybe_prune_central_thumb_cache_async(cache_dir);
                        }

                        // 记录到最近打开，**并写回配置**。
                        let dir_text = dir.to_string_lossy().to_string();
                        let mut persist = false;
                        if state.recent_dirs.first() != Some(&dir) {
                            state.recent_dirs.retain(|d| d != &dir);
                            state.recent_dirs.insert(0, dir.clone());
                            state.recent_dirs.truncate(20);
                            state.app_config.recent_directories = state
                                .recent_dirs
                                .iter()
                                .map(|p| p.to_string_lossy().to_string())
                                .collect();
                            persist = true;
                        }
                        if state.app_config.last_directory.as_deref() != Some(dir_text.as_str()) {
                            state.app_config.last_directory = Some(dir_text);
                            persist = true;
                        }
                        if persist {
                            state.save_config();
                        }

                        // 重算子目录
                        state.subdirs = list_subdirectories(&dir);

                        state.recompute_pipeline();
                        // 0 字节残骸（复制/传输中断）只说一次：否则用户只看到灰格子 +
                        // 日志里一条条「缩略图生成失败」，不知道发生了什么
                        let empty = state
                            .items
                            .iter()
                            .filter(|m| m.is_empty_source())
                            .count();
                        let base = if empty > 0 {
                            format!(
                                "扫描完成，共 {} 张照片（其中 {empty} 张源文件为 0 字节，可能是复制中断；筛选栏「只看空文件」可定位）",
                                state.items.len()
                            )
                        } else {
                            format!("扫描完成，共 {} 张照片", state.items.len())
                        };
                        // 卡上跳过了 RAW 就必须说一句：否则用户以为卡里的 RAW 丢了
                        // （设置里可关，见「文件扫描 → 可移动设备上跳过 RAW」）
                        state.set_status_message(if state.scan_skip_raw {
                            let device = state
                                .scan_removable_device
                                .clone()
                                .unwrap_or_else(|| "可移动设备".to_string());
                            format!("{base}；{device} 上已默认跳过 RAW（设置 → 文件扫描 可关闭）")
                        } else {
                            base
                        });

                        // 统计跳转优先；其余按保存的路径恢复，失踪/被过滤时回退有效可见首项。
                        // 禁用时清除记录并取消尚未执行的照片选中恢复；已开始的扫描范围不回滚。
                        let saved_path = if state.app_config.remember_browse_position {
                            saved_position
                                .as_ref()
                                .map(|p| dir.join(&p.relative_path).to_string_lossy().to_string())
                        } else {
                            None
                        };
                        let explicit = pending.as_ref().and_then(|path| {
                            state
                                .items
                                .iter()
                                .position(|meta| Path::new(&meta.primary_path) == Path::new(path))
                        });
                        if explicit.is_some_and(|index| !state.display_order.contains(&index)) {
                            // 显式定位不能被旧筛选挡住，也不能在稍后的 EXIF 重算时再次被剔除。
                            state.criteria = Default::default();
                            state.recompute_pipeline();
                            state.set_status_message("目标照片被筛选隐藏，已清除筛选");
                        }
                        let target = explicit.or_else(|| {
                            crate::model::culling::restore_visible_index(
                                &state.display_order,
                                &state.items,
                                saved_path.as_deref(),
                            )
                        });
                        if let Some(index) = target {
                            // 保存的是具体格式成员；网格堆叠激活成员也跟随它，避免 RAW 恢复成 JPEG。
                            if let Some(group) =
                                state.stack_groups.iter_mut().find(|g| g.members.contains(&index))
                            {
                                group.active = index;
                            }
                            state.select_single(index);
                        } else {
                            state.deselect_all();
                        }
                        // 标记「保存到电脑」预览过期：实际计算放后台异步执行，绝不阻塞主线程首屏绘出。
                        state.copy.preview_fingerprint = None;

                        // 顶层一张照片都没有 + 这次是**打开另一个目录**（不是重扫当前视图）
                        // → 自动改成包含子目录再扫一次。
                        escalate = !recursive
                            && state.items.is_empty()
                            && previous_dir.as_deref() != Some(dir.as_path());
                    }
                    Err(e) => {
                        // 扫描失败别留悬挂的跳转目标，否则下次扫描完成后会莫名选中
                        state.pending_select_path = None;
                        state.set_status_message(format!("扫描失败: {e}"));
                    }
                }
                cx.notify();
            });
        });

        // 顶层没有照片的目录：改成包含子目录再扫一次（不能在上一段 update 里调
        // start_scan——那会重入 update 直接 panic），触发新一代扫描后直接退出不再调度旧世代管线。
        if escalate {
            let _ = async_cx.update(|cx| {
                state_entity.update(cx, |state, cx| {
                    if let Some(path) = pending.clone() {
                        state.pending_select_path = Some(path);
                    }
                    state.set_status_message("顶层没有照片，已改为包含子目录重新扫描…");
                    cx.notify();
                });
                start_scan(state_entity.clone(), dir.clone(), true, cx);
            });
            return;
        }

        if !scan_ok {
            return;
        }

        // 后台异步刷新「保存到电脑」预览（带指纹去重，不阻塞首屏网格绘出）
        let _ = async_cx.update(|cx| {
            schedule_copy_preview_refresh(entity_clone.clone(), false, cx);
        });

        // 启动后台缩略图生成管线（§7.1）：先补图，再提 EXIF
        let _ = async_cx.update(|cx| {
            start_thumb_pipeline(entity_clone.clone(), generation, cx);
            super::preview::hydrate_cropped_thumbs(entity_clone.clone(), generation, cx);
        });

        // 启动后台 EXIF 增量提取任务
        let _ = async_cx.update(|cx| {
            start_background_enrich(entity_clone, generation, cx);
        });
    })
    .detach();
}

/// 缩略图后台生成管线（§7.1）。
///
/// 扫描完成后调用：把当前可见列表交给 `ThumbnailScheduler`（后台一次 `read_dir` 水合
/// `ThumbReadyIndex` + 视口优先高/低双队列并发生成），主线程 0 次 `stat()`；
/// 泵循环在视口高优/刚水合时 25ms 快速刷新，后台低优补齐时降至 250ms。
///
/// 取消沿用 `scan_cancel`：新一次扫描开始即中止旧管线（§8.3 生成号 + 取消令牌）。
/// 视频等非图片格式跳过——不生成缩略图，预览走「用默认软件打开」。
pub fn start_thumb_pipeline(state_entity: Entity<AppState>, generation: u64, cx: &mut App) {
    const FAST_TICK_MS: u64 = 25;
    const SLOW_TICK_MS: u64 = 250;

    let Some((scheduler, cancel)) = state_entity.update(cx, |state, _cx| {
        // 旧扫描的收尾仍可能到达这里；必须在读新目录、改计数和启动 worker 之前拒绝。
        if state.scan_generation != generation {
            return None;
        }
        let cache = state.image_manager.thumbnail_cache()?.clone();
        let ready_index = state.image_manager.ready_index()?;
        let cancel = state.scan_cancel.clone();

        let mut jobs: Vec<SourceFile> = Vec::with_capacity(state.display_order.len());
        for &idx in &state.display_order {
            let Some(meta) = state.items.get(idx) else {
                continue;
            };
            let Some(source) = source_file_of(meta) else {
                continue;
            };
            if source.format.is_other() {
                continue; // 视频等：不生成缩略图
            }
            jobs.push(source);
        }

        if jobs.is_empty() {
            state.thumb_scheduler = None;
            state.thumb_done = 0;
            state.thumb_total = 0;
            return None;
        }

        let is_removable = state.scan_skip_raw
            || state.scan_removable_device.is_some()
            || state
                .current_dir
                .as_deref()
                .is_some_and(|d| photo_engine::removable::drive_of_path(d).is_some());
        let scheduler = photo_engine::thumbnail_scheduler::ThumbnailScheduler::start(
            cache,
            ready_index,
            jobs,
            cancel.clone(),
            photo_engine::thumbnail_scheduler::ThumbScheduleConfig {
                thumb_size: THUMB_SIZE_GRID,
                workers: photo_engine::thumbnail_scheduler::recommended_workers(is_removable),
                read_dimensions: false,
            },
        );
        state.thumb_scheduler = Some(scheduler.clone());
        state.last_thumb_viewport_key.set((0, 0, 0, 0));
        state.thumb_done = 0;
        state.thumb_total = 0;
        Some((scheduler, cancel))
    }) else {
        return;
    };

    cx.spawn(async move |async_cx| {
        let mut next_tick_ms = FAST_TICK_MS;
        let mut hydrated = false;

        // ── 自适应轮询进度：水合/高优视口任务 25ms，纯低优后台补齐 250ms ──
        let final_snap = loop {
            async_cx
                .background_executor()
                .timer(Duration::from_millis(next_tick_ms))
                .await;

            let (snap, _completions) = scheduler.take_progress();
            if snap.index_hydrated {
                hydrated = true;
            }
            let cancelled = cancel.load(Ordering::Relaxed);

            let keep_running = async_cx.update(|cx| {
                let mut keep = false;
                let _ = state_entity.update(cx, |state, cx| {
                    if state.scan_generation != generation {
                        return; // 旧代际：让位给新管线
                    }
                    let changed = state.thumb_done != snap.done || state.thumb_total != snap.total;
                    state.thumb_done = snap.done;
                    state.thumb_total = snap.total;
                    if snap.high_dirty || snap.index_hydrated || changed {
                        cx.notify();
                    }
                    keep = !snap.finished
                        && !cancelled
                        && !state.scan_cancel.load(Ordering::Relaxed);
                });
                keep
            });

            next_tick_ms = if !hydrated || snap.high_dirty || snap.index_hydrated {
                FAST_TICK_MS
            } else {
                SLOW_TICK_MS
            };

            if !keep_running {
                break snap;
            }
        };

        // ── 收尾：清进度（同代际才清，避免清掉新一代的计数）+ 汇总无法生成的文件 ──
        let _ = async_cx.update(|cx| {
            let _ = state_entity.update(cx, |state, cx| {
                if state.scan_generation == generation {
                    state.thumb_done = 0;
                    state.thumb_total = 0;
                    state.thumb_scheduler = None;
                    // 取消导致的提前收尾不算「文件有问题」
                    if final_snap.failed > 0 && !state.scan_cancel.load(Ordering::Relaxed) {
                        let samples = final_snap.failed_samples.join("、");
                        tracing::warn!(
                            "缩略图管线：{}/{} 张读取失败（空文件或损坏），已跳过：{samples}",
                            final_snap.failed,
                            final_snap.total
                        );
                        state.set_status_message(format!(
                            "{} 张无法生成缩略图（空文件或损坏），已跳过（0 字节的可用筛选栏「只看空文件」定位）",
                            final_snap.failed
                        ));
                    }
                    cx.notify();
                }
            });
        });
    })
    .detach();
}

/// 后台节流修剪集中式缩略图缓存（默认上限 2 GiB / 30 天，每 10 分钟最多执行一次），绝不阻塞 UI。
fn maybe_prune_central_thumb_cache_async(cache_dir: PathBuf) {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    const PRUNE_INTERVAL_SECS: u64 = 600;
    static LAST_PRUNE_EPOCH: AtomicU64 = AtomicU64::new(0);

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let prev = LAST_PRUNE_EPOCH.load(Ordering::Relaxed);
    if now.saturating_sub(prev) < PRUNE_INTERVAL_SECS {
        return;
    }
    if LAST_PRUNE_EPOCH
        .compare_exchange(prev, now, Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        return;
    }

    std::thread::spawn(move || {
        match photo_engine::thumbnail::prune_cache_dir(
            &cache_dir,
            photo_engine::thumbnail::DEFAULT_THUMB_CACHE_MAX_BYTES,
            photo_engine::thumbnail::DEFAULT_THUMB_CACHE_MAX_AGE_DAYS,
        ) {
            Ok(stats) if stats.removed_files > 0 => {
                tracing::info!(
                    "集中缩略图缓存自动修剪：清理 {} 个过期/超限文件，释放 {:.1} MB",
                    stats.removed_files,
                    stats.freed_bytes as f64 / (1024.0 * 1024.0)
                );
            }
            Ok(_) => {}
            Err(e) => {
                tracing::debug!("集中缩略图缓存修剪跳过: {e}");
            }
        }
    });
}

/// 后台扫描核心。
///
/// `skip_raw`：可移动设备（SD 卡 / CF / CFexpress / 读卡器）上默认 true——
/// 卡上 RAW 的 EXIF / 缩略图 / 全尺寸解码都慢，且多只是主格式 JPG 的备份；
/// 在收集阶段就剔除，后面的流水线（folder_db、缩略图、识别）都不会碰它们。
async fn do_background_scan(
    dir: &Path,
    recursive: bool,
    is_removable: bool,
    skip_raw: bool,
    cancel: &std::sync::atomic::AtomicBool,
    global_db: Option<GlobalDb>,
) -> Result<(Vec<CaptureMeta>, Option<FolderDb>), String> {
    // 零写卡硬约束：可移动介质绝不创建 `.pt/data.db` 或 WAL，仅当源卡已有库时以只读方式打开。
    // 开启直接父目录路由：子目录照片读写各自直接父目录的 `.pt/data.db`，消除递归与单开子目录的数据分裂。
    let folder_db = if is_removable {
        FolderDb::open_readonly_in_dir(dir)
            .ok()
            .flatten()
            .map(FolderDb::with_subdir_routing)
    } else {
        FolderDb::open_in_dir(dir)
            .ok()
            .map(FolderDb::with_subdir_routing)
    };

    if cancel.load(Ordering::Relaxed) {
        return Err("已取消".to_string());
    }

    let options = scanner::ScanOptions { skip_raw };
    let captures = if recursive {
        scanner::scan_directory_recursive_with(dir, &FilterCriteria::default(), None, options)
    } else {
        scanner::scan_directory_with(dir, &FilterCriteria::default(), None, options)
    }
    .map_err(|e| e.to_string())?;

    let mut entries: Vec<FileEntry> = Vec::new();
    let mut fingerprints: HashMap<String, (u64, i64)> = HashMap::new();

    for f in captures.iter().flat_map(|c| c.source_files.iter()) {
        let Ok(rel) = f.path.strip_prefix(dir) else {
            continue;
        };
        let Some(m) = std::fs::metadata(&f.path).ok() else {
            continue;
        };
        let mtime_ns = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as i64)
            .unwrap_or(0);
        fingerprints.insert(f.path.to_string_lossy().to_string(), (m.len(), mtime_ns));
        entries.push(FileEntry {
            full_path: f.path.clone(),
            rel_path: rel.to_string_lossy().replace('\\', "/"),
            file_size: m.len(),
            mtime_ns,
            format: f.format.clone(),
        });
    }

    // 按直接父目录收集本次扫描涉及的子目录列表与条目（递归模式下每个子目录由自身 `.pt/data.db` 权威托管）
    let mut sub_entries_by_dir: HashMap<PathBuf, Vec<FileEntry>> = HashMap::new();
    let mut root_entries: Vec<FileEntry> = Vec::new();
    for entry in &entries {
        let parent = entry.full_path.parent().unwrap_or(dir);
        if parent == dir {
            root_entries.push(FileEntry {
                full_path: entry.full_path.clone(),
                rel_path: entry.rel_path.clone(),
                file_size: entry.file_size,
                mtime_ns: entry.mtime_ns,
                format: entry.format.clone(),
            });
        } else if let Some(file_name) = entry.full_path.file_name() {
            sub_entries_by_dir
                .entry(parent.to_path_buf())
                .or_default()
                .push(FileEntry {
                    full_path: entry.full_path.clone(),
                    rel_path: file_name.to_string_lossy().to_string(),
                    file_size: entry.file_size,
                    mtime_ns: entry.mtime_ns,
                    format: entry.format.clone(),
                });
        }
    }

    if !is_removable
        && let Some(db) = &folder_db
    {
        let _ = db.sync_with_scan(&root_entries, &|_, _| {});
        for (sub_dir, sub_entries) in &sub_entries_by_dir {
            if let Some(sub_db) = db.open_routed_dir(sub_dir) {
                let _ = sub_db.sync_with_scan(sub_entries, &|_, _| {});
            }
        }
    }

    // 先读父库（兼容历史版本写在父库的子目录记录），再以各子目录库按直接父目录覆盖（子库权威优先）
    let mut xmp_rows = folder_db
        .as_ref()
        .and_then(|db| db.all_xmp_meta().ok())
        .unwrap_or_default();
    let mut keyword_rows = folder_db
        .as_ref()
        .and_then(|db| db.all_keywords().ok())
        .unwrap_or_default();
    let mut exif_rows: HashMap<String, ExifCacheRow> = folder_db
        .as_ref()
        .and_then(|db| db.all_exif().ok())
        .unwrap_or_default();

    if let Some(db) = &folder_db {
        for sub_dir in sub_entries_by_dir.keys() {
            let Ok(prefix) = sub_dir.strip_prefix(dir) else {
                continue;
            };
            let prefix_norm = prefix.to_string_lossy().replace('\\', "/");
            let Some(sub_db) = db.open_routed_dir(sub_dir) else {
                continue;
            };
            if let Ok(rows) = sub_db.all_xmp_meta() {
                for (k, v) in rows {
                    xmp_rows.insert(format!("{prefix_norm}/{k}"), v);
                }
            }
            if let Ok(rows) = sub_db.all_keywords() {
                for (k, v) in rows {
                    keyword_rows.insert(format!("{prefix_norm}/{k}"), v);
                }
            }
            if let Ok(rows) = sub_db.all_exif() {
                for (k, v) in rows {
                    exif_rows.insert(format!("{prefix_norm}/{k}"), v);
                }
            }
        }
    }

    let mut metas: Vec<CaptureMeta> = captures
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let mut meta = CaptureMeta::from_capture(c, i);
            let primary = &c.source_files[c.primary_index];
            let full_key = primary.path.to_string_lossy().to_string();
            let rel_key = primary
                .path
                .strip_prefix(dir)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| full_key.clone());
            if let Some(xmp) = xmp_rows.get(&rel_key).or_else(|| xmp_rows.get(&full_key)) {
                meta.enrich_with_xmp(xmp);
            }
            if let Some(kws) = keyword_rows
                .get(&rel_key)
                .or_else(|| keyword_rows.get(&full_key))
            {
                meta.enrich_with_keywords(kws);
            }
            if let Some(&(size, mtime_ns)) = fingerprints.get(&full_key)
                && let Some(row) = exif_rows.get(&rel_key).or_else(|| exif_rows.get(&full_key))
                && row.file_size == size as i64
                && row.mtime_ns == mtime_ns
            {
                meta.enrich_with_exif(&row.exif);
            }
            meta
        })
        .collect();

    // 填充已有识别记录（先父库兼容兜底，再各直接子目录库覆盖），并收集拍摄日期用于同步全局索引
    let mut date_by_rel: HashMap<String, Option<String>> = HashMap::new();
    let mut rec_map: HashMap<String, photo_domain::Recognition> = HashMap::new();
    if let Some(db) = &folder_db {
        if let Ok(recs) = db.all_recognitions() {
            for (rel, rec) in recs {
                rec_map.insert(rel, rec);
            }
        }
        for sub_dir in sub_entries_by_dir.keys() {
            let Ok(prefix) = sub_dir.strip_prefix(dir) else {
                continue;
            };
            let prefix_norm = prefix.to_string_lossy().replace('\\', "/");
            if let Some(sub_db) = db.open_routed_dir(sub_dir)
                && let Ok(sub_recs) = sub_db.all_recognitions()
            {
                for (k, rec) in sub_recs {
                    rec_map.insert(format!("{prefix_norm}/{k}"), rec);
                }
            }
        }

        for meta in metas.iter_mut() {
            let primary_path = Path::new(&meta.primary_path);
            let rel = primary_path
                .strip_prefix(dir)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            if let Some(r) = rec_map.get(rel.as_str()) {
                meta.enrich_with_recognition(r);
            }
            date_by_rel.insert(rel, meta.date_taken.clone());
        }

        // 全局索引同步：始终按照片**直接父目录**归属分桶写入 `global.db`，
        // 避免父目录递归打开与单开子目录在 `species_index` 中产生双份重复统计。
        if let Some(gdb) = &global_db {
            let mut rows_by_folder: HashMap<String, Vec<SpeciesRow>> = HashMap::new();
            let mut stale_by_folder: HashMap<String, Vec<String>> = HashMap::new();
            rows_by_folder.entry(dir.to_string_lossy().to_string()).or_default();
            for sub_dir in sub_entries_by_dir.keys() {
                rows_by_folder
                    .entry(sub_dir.to_string_lossy().to_string())
                    .or_default();
            }
            for (rel, rec) in &rec_map {
                let (folder_str, file_rel) =
                    photo_engine::global_db::canonical_photo_key(dir, rel);
                let date = date_by_rel.get(rel.as_str()).and_then(|d| d.clone());
                let new_rows =
                    SpeciesRow::from_recognition(&folder_str, &file_rel, rec, date.as_deref());
                if new_rows.is_empty() {
                    // 识别表里有记录但无任何物种结论（Unrecognized / 全部主体失败）：
                    // replace_folder 的「磁盘存在就保留」会留着旧行，必须显式清掉
                    stale_by_folder.entry(folder_str).or_default().push(file_rel);
                } else {
                    rows_by_folder.entry(folder_str).or_default().extend(new_rows);
                }
            }
            for (folder_str, rows) in &rows_by_folder {
                let _ = gdb.replace_folder(folder_str, rows);
            }
            for (folder_str, stale) in &stale_by_folder {
                if !stale.is_empty() {
                    let _ = gdb.delete_rows(folder_str, stale);
                }
            }
        }
    }

    // 调整标记回填：只认**非中性**行（显式全零 = 已复位），先父库兜底再各子库覆盖
    if let Some(db) = &folder_db {
        let mut adj_map = db.all_adjustments().unwrap_or_default();
        for sub_dir in sub_entries_by_dir.keys() {
            let Ok(prefix) = sub_dir.strip_prefix(dir) else {
                continue;
            };
            let prefix_norm = prefix.to_string_lossy().replace('\\', "/");
            if let Some(sub_db) = db.open_routed_dir(sub_dir)
                && let Ok(sub_adj) = sub_db.all_adjustments()
            {
                for (k, params) in sub_adj {
                    adj_map.insert(format!("{prefix_norm}/{k}"), params);
                }
            }
        }
        for meta in metas.iter_mut() {
            let rel = Path::new(&meta.primary_path)
                .strip_prefix(dir)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            if let Some(params) = adj_map.get(&rel) {
                meta.has_adjustments = !params.is_neutral();
                meta.has_crop = !params.crop.is_identity();
                meta.crop_hash = if meta.has_crop {
                    params.crop.cache_hash()
                } else {
                    0
                };
            }
        }
    }

    Ok((metas, folder_db))
}

/// 批量把一批 `(绝对路径, date_taken)` 的拍摄日期增量回写全局索引（按直接父目录路由兼容递归子目录）。
fn rewrite_index_dates_for_paths(
    folder_db: &FolderDb,
    global_db: &GlobalDb,
    folder: &Path,
    items: &[(&Path, &str)],
) -> usize {
    if items.is_empty() {
        return 0;
    }
    let mut rows: Vec<SpeciesRow> = Vec::new();
    for &(path, date) in items {
        let Some(rel) = rel_path_of(folder, path) else {
            continue;
        };
        let Ok(Some(rec)) = folder_db.get_recognition(&rel) else {
            continue;
        };
        let (folder_str, file_rel) = photo_engine::global_db::canonical_photo_key(folder, &rel);
        rows.extend(SpeciesRow::from_recognition(
            &folder_str,
            &file_rel,
            &rec,
            Some(date),
        ));
    }
    if rows.is_empty() {
        return 0;
    }
    match global_db.upsert_rows(&rows) {
        Ok(()) => rows.len(),
        Err(e) => {
            tracing::warn!("全局索引回写拍摄日期失败：{e}");
            0
        }
    }
}

/// EXIF 补提取完成后，把当前文件夹的拍摄日期回写全局索引（docs/todo.md #12 残留）。
///
/// 一次 `all_recognitions()` 拉全集替代 N+1 点查，避免大目录逐张查询 SQLite。
pub fn rewrite_folder_index_dates(
    folder_db: &FolderDb,
    global_db: &GlobalDb,
    folder: &Path,
    items: &[CaptureMeta],
) -> usize {
    let pairs: Vec<(&Path, &str)> = items
        .iter()
        .filter_map(|meta| {
            meta.date_taken
                .as_deref()
                .map(|date| (Path::new(&meta.primary_path), date))
        })
        .collect();
    rewrite_index_dates_for_paths(folder_db, global_db, folder, &pairs)
}

/// 后台增量 EXIF 提取（EXIF 提取、批量落库与全局日期回写全部留在后台线程）。
pub fn start_background_enrich(state_entity: Entity<AppState>, generation: u64, cx: &mut App) {
    let Some((to_enrich, cancel, folder_db, global_db, current_dir)) =
        state_entity.update(cx, |state, _| {
            if state.scan_generation != generation {
                return None;
            }
            let list: Vec<(usize, PathBuf, ImageFormat)> = state
                .items
                .iter()
                .enumerate()
                .filter(|(_, m)| m.camera_make.is_none() && m.date_taken.is_none())
                .filter_map(|(i, m)| {
                    let p = Path::new(&m.primary_path);
                    let ext = p.extension()?.to_str()?;
                    let fmt = ImageFormat::from_extension(ext)?;
                    Some((i, p.to_path_buf(), fmt))
                })
                .collect();
            if list.is_empty() {
                return None;
            }
            Some((
                list,
                state.scan_cancel.clone(),
                state.folder_db.clone(),
                state.global_db.clone(),
                state.current_dir.clone(),
            ))
        })
    else {
        return;
    };

    cx.spawn(async move |async_cx| {
        let enriched_results = async_cx
            .background_executor()
            .spawn(async move {
                let mut results = Vec::new();
                for (idx, path, fmt) in to_enrich {
                    if cancel.load(Ordering::Relaxed) {
                        break; // 换目录后停止昂贵的逐张提取，不只丢弃最后结果。
                    }
                    if let Ok(meta) = photo_engine::exif::extract_exif(&path, &fmt) {
                        results.push((idx, path, meta));
                    }
                }
                if !cancel.load(Ordering::Relaxed) && !results.is_empty() {
                    let is_removable = current_dir
                        .as_deref()
                        .is_some_and(|d| photo_engine::removable::drive_of_path(d).is_some());
                    if !is_removable
                        && let Some(db) = folder_db.as_ref()
                    {
                        let refs: Vec<(&Path, &photo_domain::ExifMetadata)> =
                            results.iter().map(|(_, p, m)| (p.as_path(), m)).collect();
                        if let Err(e) = db.put_exif_batch(&refs) {
                            tracing::warn!("批量写入 EXIF 缓存失败: {e}");
                        }
                        if let (Some(gdb), Some(dir)) = (global_db.as_ref(), current_dir.as_ref()) {
                            let date_pairs: Vec<(&Path, &str)> = results
                                .iter()
                                .filter_map(|(_, p, m)| {
                                    m.date_time_original
                                        .as_deref()
                                        .map(|d| (p.as_path(), d))
                                })
                                .collect();
                            let written = rewrite_index_dates_for_paths(db, gdb, dir, &date_pairs);
                            if written > 0 {
                                tracing::debug!("全局索引回写拍摄日期：{written} 行");
                            }
                        }
                    }
                }
                results
            })
            .await;

        let _ = async_cx.update(|cx| {
            state_entity.update(cx, |state, cx| {
                if state.scan_generation != generation {
                    return;
                }
                for (idx, path, meta) in enriched_results {
                    if let Some(item) = state.items.get_mut(idx)
                        && Path::new(&item.primary_path) == path
                    {
                        item.enrich_with_exif(&meta);
                    }
                }
                state.recompute_pipeline();
                cx.notify();
            });
        });
    })
    .detach();
}

/// 列出子目录
pub fn list_subdirectories(dir: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(read) = std::fs::read_dir(dir) {
        for entry in read.flatten() {
            if let Ok(file_type) = entry.file_type()
                && file_type.is_dir()
            {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if !name_str.starts_with('.') {
                    dirs.push(entry.path());
                }
            }
        }
    }
    dirs.sort();
    dirs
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
        let base = std::env::temp_dir().join(format!("ftpt-scan-{tag}-{}", std::process::id()));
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
    fn test_rewrite_folder_index_dates_backfills_first_date() {
        let (photo_dir, db, gdb) = temp_dbs("dates");
        let rec = crow();
        db.upsert_recognition("a.jpg", &rec).expect("写识别行");
        let folder = photo_dir.to_string_lossy().to_string();
        // 扫描那一刻：EXIF 还没提取，date_taken = None
        gdb.upsert_rows(&SpeciesRow::from_recognition(&folder, "a.jpg", &rec, None))
            .expect("写索引行");
        assert_eq!(
            gdb.species_stats().expect("统计")[0].first_date,
            None,
            "扫描时索引没有日期"
        );

        // 补提取完成后 items 带回日期 → 回写
        let mut meta = empty_meta();
        meta.primary_path = photo_dir.join("a.jpg").to_string_lossy().to_string();
        meta.date_taken = Some("2024:05:12 10:30:00".to_string());
        let written = rewrite_folder_index_dates(&db, &gdb, &photo_dir, &[meta]);
        assert_eq!(written, 1, "命中一条有识别记录的照片");

        let stats = gdb.species_stats().expect("统计");
        let stat = stats
            .iter()
            .find(|s| s.species_name == "大嘴乌鸦")
            .expect("物种行");
        assert_eq!(
            stat.first_date.as_deref(),
            Some("2024:05:12 10:30:00"),
            "首见日期被回写"
        );
        assert_eq!(stat.first_date, stat.last_date, "只有一条记录");
    }

    #[test]
    fn test_rewrite_folder_index_dates_skips_without_recognition() {
        let (photo_dir, db, gdb) = temp_dbs("nodate");
        let mut meta = empty_meta();
        meta.primary_path = photo_dir.join("b.jpg").to_string_lossy().to_string();
        meta.date_taken = Some("2024-01-01".to_string());
        // 没有识别记录 → 不新建索引行（回写是「更新」而不是「补录」）
        assert_eq!(rewrite_folder_index_dates(&db, &gdb, &photo_dir, &[meta]), 0);
        assert!(gdb.species_stats().expect("统计").is_empty());
    }

    #[test]
    fn test_rewrite_folder_index_dates_batch_updates_multiple_photos() {
        let (photo_dir, db, gdb) = temp_dbs("multi_dates");
        let rec = crow();
        db.upsert_recognitions_batch(&[("a.jpg", &rec), ("sub/b.jpg", &rec)])
            .expect("批量写识别");
        let folder = photo_dir.to_string_lossy().to_string();
        gdb.upsert_rows(&SpeciesRow::from_recognition(&folder, "a.jpg", &rec, None))
            .unwrap();
        gdb.upsert_rows(&SpeciesRow::from_recognition(&folder, "sub/b.jpg", &rec, None))
            .unwrap();

        let mut m1 = empty_meta();
        m1.primary_path = photo_dir.join("a.jpg").to_string_lossy().to_string();
        m1.date_taken = Some("2024:05:01 07:00:00".to_string());

        let mut m2 = empty_meta();
        m2.primary_path = photo_dir.join("sub").join("b.jpg").to_string_lossy().to_string();
        m2.date_taken = Some("2024:05:09 18:00:00".to_string());

        let mut m_unrec = empty_meta();
        m_unrec.primary_path = photo_dir.join("c.jpg").to_string_lossy().to_string();
        m_unrec.date_taken = Some("2024:06:01 00:00:00".to_string());

        assert_eq!(
            rewrite_folder_index_dates(&db, &gdb, &photo_dir, &[m1, m2, m_unrec]),
            2
        );
        let stats = gdb.species_stats().unwrap();
        assert_eq!(stats[0].first_date.as_deref(), Some("2024:05:01 07:00:00"));
        assert_eq!(stats[0].last_date.as_deref(), Some("2024:05:09 18:00:00"));
    }
}
