//! 导入引擎桥：流式可取消扫描、视口优先缩略图调度、去抖异步预检、可取消母版预览、
//! 字节级进度执行（EMA 吞吐/ETA）与主工作区联动收尾。

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use gpui_kit::{App, AppContext as _, Context, Entity, Window};
use photo_domain::{ImageFormat, SourceFile};
use photo_engine::{
    import_ledger::ImportLedger,
    ingest::{
        self, ImportFileOutcome, ImportMode, ImportPlan, ImportProgress, PlanAction,
    },
    removable::{self, DriveInfo},
    scanner::{self, ScannedImportFile},
    thumbnail_scheduler::{ThumbScheduleConfig, ThumbnailScheduler, recommended_workers},
};

use super::super::import_session::{
    FooterNotice, ImportCompletionSummary, ImportFailureItem, ImportPhase, ImportPlanView,
    ImportPreviewAsset, ImportProgressView, ImportSession, NoticeTone, plan_matches_options,
};
use super::super::{ActiveDialog, AppState};
use super::scan::start_scan;

/// 兼容无参入口：默认智能优先已挂载存储卡 DCIM，否则回退主工作区当前目录。
pub fn open_import(parent: Entity<AppState>, window: &mut Window, cx: &mut App) {
    open_import_from(parent, None, None, window, cx);
}

/// 统一打开导入工作区入口（顶栏/快捷键/左栏设备行「导入」/外部拖放共用）。
pub fn open_import_from(
    parent: Entity<AppState>,
    initial_source: Option<PathBuf>,
    preselect: Option<Vec<PathBuf>>,
    window: &mut Window,
    cx: &mut App,
) {
    {
        let app = parent.read(cx);
        if app.active_dialog.is_some() {
            return;
        }
        if app.is_copying || app.is_exporting {
            parent.update(cx, |app, cx| {
                app.set_status_message("当前有复制或导出任务正在进行，请完成后再打开导入");
                cx.notify();
            });
            return;
        }
    }

    // 决定默认源优先级：显式传入 > 首个已挂载存储卡 DCIM（或卡根） > 主工作区 current_dir
    let default_source = initial_source.or_else(|| {
        let app = parent.read(cx);
        app.removable_drives
            .first()
            .map(|d| d.dcim_path.clone().unwrap_or_else(|| PathBuf::from(&d.path)))
            .or_else(|| app.current_dir.clone())
    });

    let session = cx.new(|cx| ImportSession::new(parent.clone(), window, cx));
    let grid_focus = session.read(cx).grid_focus.clone();

    parent.update(cx, |app, cx| {
        // 清理浮层右键菜单，避免浮在模态导入窗口之上造成误操作或弹窗覆写
        app.context_menu = None;
        if app.try_open_dialog(ActiveDialog::Import) {
            app.import_session = Some(session.clone());
            cx.notify();
        }
    });

    // 首帧渲染完成注册焦点树后再聚焦中央审阅区（对齐 AppState::focus_root 纪律）
    window.on_next_frame(move |window, cx| grid_focus.focus(window, cx));

    // 打开即后台刷新可移动设备列表（热插拔立即可见）
    refresh_import_devices(session.clone(), cx);

    if let Some(source) = default_source {
        let preselect_set = preselect.map(|v| v.into_iter().collect::<HashSet<_>>());
        let (scan_gen, cancel, recursive) = session.update(cx, |s, cx| {
            s.prepare_source_scan_sync(source.clone(), preselect_set);
            cx.notify();
            (s.scan_gen, s.scan_cancel.clone(), s.recursive)
        });
        start_import_scan_worker(session, source, recursive, scan_gen, cancel, cx);
    }
}

/// 处理拖入主窗口的外部文件或目录：自动打开导入窗或切换导入源并预勾选拖入文件。
pub fn handle_external_drop(
    parent: Entity<AppState>,
    dropped: Vec<PathBuf>,
    window: &mut Window,
    cx: &mut App,
) {
    if dropped.is_empty() {
        return;
    }

    let (source_dir, preselect): (PathBuf, Option<Vec<PathBuf>>) =
        if dropped.len() == 1 && dropped[0].is_dir() {
            (dropped[0].clone(), None)
        } else {
            let files: Vec<PathBuf> = dropped
                .into_iter()
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|ext| ImageFormat::is_viewable(&ext.to_lowercase()))
                })
                .collect();
            if files.is_empty() {
                parent.update(cx, |app, cx| {
                    app.set_status_message("拖入的项目不含可导入的照片或文件夹");
                    cx.notify();
                });
                return;
            }
            let Some(dir) = files[0].parent().map(Path::to_path_buf) else {
                return;
            };
            (dir, Some(files))
        };

    // 若导入窗口已打开且空闲，直接切换来源（并按需预勾选）；否则新开导入窗口
    let existing_session = parent.read(cx).import_session.clone();
    if let Some(session) = existing_session {
        let blocked = session.read(cx).is_blocked();
        if blocked {
            return;
        }
        let preselect_set = preselect.map(|v| v.into_iter().collect::<HashSet<_>>());
        let (scan_gen, cancel, recursive) = session.update(cx, |s, cx| {
            let switched = s.source.as_ref() != Some(&source_dir);
            s.prepare_source_scan_sync(source_dir.clone(), preselect_set);
            if switched {
                s.clear_image_caches(Some(window), cx);
            }
            cx.notify();
            (s.scan_gen, s.scan_cancel.clone(), s.recursive)
        });
        start_import_scan_worker(session, source_dir, recursive, scan_gen, cancel, cx);
    } else {
        open_import_from(parent, Some(source_dir), preselect, window, cx);
    }
}

/// 后台刷新可移动设备列表，同时回写 `ImportSession.devices` 与 `AppState.removable_drives`。
pub fn refresh_import_devices(session: Entity<ImportSession>, cx: &mut App) {
    let weak = session.downgrade();
    let task = cx
        .background_executor()
        .spawn(async move { removable::detect_removable_drives() });
    cx.spawn(async move |cx: &mut gpui_kit::AsyncApp| {
        let drives: Vec<DriveInfo> = task.await;
        let _ = weak.update(cx, |s, cx| {
            s.devices = drives.clone();
            // 同步更新当前源的只读/可移动标记
            if let Some(src) = &s.source
                && let Some(hit) = drives.iter().find(|d| src.starts_with(&d.path))
            {
                s.source_is_removable = true;
                s.source_read_only = hit.is_read_only;
            }
            let _ = s.parent.update(cx, |app, cx| {
                app.removable_drives = drives;
                cx.notify();
            });
            cx.notify();
        });
    })
    .detach();
}

/// 兼容入口（如测试/外部调用）：扫描指定来源目录。
pub fn scan_import(session: Entity<ImportSession>, path: PathBuf, cx: &mut App) {
    let Some((scan_gen, cancel, recursive, caches_to_clear)) = session.update(cx, |s, cx| {
        if s.is_blocked() {
            return None;
        }
        let switched = s.source.as_ref() != Some(&path);
        s.prepare_source_scan_sync(path.clone(), None);
        cx.notify();
        Some((
            s.scan_gen,
            s.scan_cancel.clone(),
            s.recursive,
            switched.then(|| (s.thumb_cache.clone(), s.preview_cache.clone())),
        ))
    }) else {
        return;
    };
    if let Some((thumb_cache, preview_cache)) = caches_to_clear {
        thumb_cache.update(cx, |c, cx| c.clear(None, cx));
        preview_cache.update(cx, |c, cx| c.clear(None, cx));
    }
    start_import_scan_worker(session, path, recursive, scan_gen, cancel, cx);
}

enum ScanStreamMsg {
    Meta {
        is_removable: bool,
        is_read_only: bool,
        subdirs: Vec<PathBuf>,
        l1_map: HashMap<(String, u64, i64), String>,
    },
    Batch(Vec<ScannedImportFile>),
    Finished,
    Error(String),
}

/// 流式可取消扫描核心：每批 64 张即时推送前台，首批到达立刻切 `Ready` 并启动视口缩略图调度。
pub(crate) fn start_import_scan_worker(
    session: Entity<ImportSession>,
    path: PathBuf,
    recursive: bool,
    scan_gen: u64,
    cancel: Arc<AtomicBool>,
    cx: &mut App,
) {
    let (tx, rx) = std::sync::mpsc::channel::<ScanStreamMsg>();
    let worker_cancel = cancel.clone();
    let scan_path = path.clone();

    std::thread::Builder::new()
        .name("pt-import-scan".into())
        .spawn(move || {
            let result = (|| {
                // 先校验目录可读并收集直属子目录
                let mut subdirs: Vec<PathBuf> = std::fs::read_dir(&scan_path)
                    .map_err(|e| e.to_string())?
                    .flatten()
                    .filter_map(|e| {
                        let ft = e.file_type().ok()?;
                        if !ft.is_dir() {
                            return None;
                        }
                        let name = e.file_name();
                        let name_s = name.to_string_lossy();
                        if name_s == ".pt" || name_s.starts_with('.') {
                            return None;
                        }
                        Some(e.path())
                    })
                    .collect();
                subdirs.sort();

                if worker_cancel.load(Ordering::Relaxed) {
                    return Ok(());
                }

                let drive = removable::drive_of_path(&scan_path);
                let is_removable = drive.is_some();
                let is_read_only = drive.as_ref().is_some_and(|d| d.is_read_only);
                let canonical_root = scan_path
                    .canonicalize()
                    .unwrap_or_else(|_| scan_path.clone());
                let volume_id = drive
                    .and_then(|d| d.volume_id)
                    .or_else(|| removable::volume_id_of_path(&canonical_root))
                    .unwrap_or_else(|| format!("path:{}", canonical_root.to_string_lossy()));

                // 一次性预加载本卷 L1 已导入指纹（零读卡）
                let l1_map = photo_config::config_dir()
                    .ok()
                    .and_then(|dir| ImportLedger::open_in_config_dir(&dir).ok())
                    .and_then(|ledger| ledger.load_volume_l1_map(&volume_id).ok())
                    .unwrap_or_default();

                let _ = tx.send(ScanStreamMsg::Meta {
                    is_removable,
                    is_read_only,
                    subdirs,
                    l1_map,
                });

                let tx_batch = tx.clone();
                let cancel_ref = worker_cancel.clone();
                scanner::scan_import_streaming(&scan_path, recursive, &worker_cancel, 64, |batch| {
                    if tx_batch.send(ScanStreamMsg::Batch(batch)).is_err() {
                        cancel_ref.store(true, Ordering::Relaxed);
                    }
                })
                .map_err(|e| e.to_string())?;

                if !worker_cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(ScanStreamMsg::Finished);
                }
                Ok::<_, String>(())
            })();

            if let Err(e) = result {
                let _ = tx.send(ScanStreamMsg::Error(e));
            }
        })
        .ok();

    let weak = session.downgrade();
    cx.spawn(async move |cx: &mut gpui_kit::AsyncApp| {
        let mut l1_map: HashMap<(String, u64, i64), String> = HashMap::new();
        let mut is_removable = false;
        let mut first_batch_thumb_started = false;

        let scan_completed = loop {
            cx.background_executor()
                .timer(Duration::from_millis(25))
                .await;

            let mut batches: Vec<Vec<ScannedImportFile>> = Vec::new();
            let mut meta_update: Option<(bool, bool, Vec<PathBuf>)> = None;
            let mut finished = false;
            let mut error: Option<String> = None;
            let mut disconnected = false;

            loop {
                match rx.try_recv() {
                    Ok(ScanStreamMsg::Meta {
                        is_removable: rem,
                        is_read_only: ro,
                        subdirs,
                        l1_map: map,
                    }) => {
                        is_removable = rem;
                        l1_map = map;
                        meta_update = Some((rem, ro, subdirs));
                    }
                    Ok(ScanStreamMsg::Batch(b)) => batches.push(b),
                    Ok(ScanStreamMsg::Finished) => {
                        finished = true;
                        break;
                    }
                    Ok(ScanStreamMsg::Error(e)) => {
                        error = Some(e);
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }

            let mut start_first_thumbs: Option<Vec<SourceFile>> = None;
            let alive = weak
                .update(cx, |s, cx| {
                    if s.scan_gen != scan_gen || !Arc::ptr_eq(&s.scan_cancel, &cancel) {
                        return false;
                    }
                    let mut changed = false;

                    if let Some((rem, ro, subdirs)) = meta_update {
                        s.source_is_removable = rem;
                        s.source_read_only = ro;
                        s.subdirs = subdirs;
                        changed = true;
                    }

                    if !batches.is_empty() {
                        let mut first_sources = Vec::new();
                        for mut batch in batches {
                            batch.sort_by(|a, b| {
                                a.file_name
                                    .to_lowercase()
                                    .cmp(&b.file_name.to_lowercase())
                            });
                            let sources = s.ingest_scanned_batch(batch, &l1_map, &path);
                            if !first_batch_thumb_started {
                                first_sources.extend(sources);
                            }
                        }
                        if matches!(s.phase, ImportPhase::Scanning { .. }) {
                            if !s.photos.is_empty() {
                                // 首批到达立即切 Ready，秒出首屏！
                                s.phase = ImportPhase::Ready;
                                s.reset_thumb_viewport();
                            } else {
                                s.phase = ImportPhase::Scanning { found: 0 };
                            }
                        }
                        if !first_batch_thumb_started && !first_sources.is_empty() {
                            first_batch_thumb_started = true;
                            start_first_thumbs = Some(first_sources);
                        }
                        changed = true;
                    }

                    if let Some(e) = error.take() {
                        s.scan_in_progress = false;
                        s.scan_error = Some(e);
                        s.phase = ImportPhase::Ready;
                        s.thumbnails_loading = false;
                        s.thumb_scheduler = None;
                        cx.notify();
                        return false;
                    }

                    if finished || disconnected {
                        s.scan_in_progress = false;
                        if matches!(s.phase, ImportPhase::Scanning { .. }) {
                            s.phase = ImportPhase::Ready;
                        }
                        s.preselect_paths = None;
                        s.schedule_plan_refresh(cx);
                        if s.preview_mode && s.active_photo().is_some() {
                            s.trigger_preview_load(cx);
                        }
                        cx.notify();
                        return true;
                    }

                    if changed {
                        cx.notify();
                    }
                    true
                })
                .unwrap_or(false);

            if let Some(sources) = start_first_thumbs
                && let Some(entity) = weak.upgrade()
            {
                let _ = cx.update(|cx| {
                    start_import_thumb_pump(entity, scan_gen, is_removable, sources, cx);
                });
            }

            if !alive {
                cancel.store(true, Ordering::Relaxed);
                return;
            }
            if finished || disconnected {
                break true;
            }
        };

        if !scan_completed {
            return;
        }

        // 扫描完成后（或用户点「停止扫描」后），为所有已发现且尚缺缩略图/尺寸的主图启动独立缩略图管线
        //（使用独立 thumb_gen/thumb_cancel，与 scan_cancel 完全解耦，绝不被停止扫描误杀）。
        let Some(entity) = weak.upgrade() else {
            return;
        };
        let remaining_sources: Option<Vec<SourceFile>> = cx.update(|cx| {
            entity.update(cx, |s, cx| {
                if s.scan_gen != scan_gen || !Arc::ptr_eq(&s.scan_cancel, &cancel) {
                    return None;
                }
                let sources: Vec<SourceFile> = s
                    .photos
                    .iter()
                    .filter(|p| {
                        (p.thumb.is_none() || p.thumb_size.is_none())
                            && !p.primary.format.is_other()
                            && !p.is_symlink
                    })
                    .map(|p| p.primary.clone())
                    .collect();
                if sources.is_empty() {
                    s.thumbnails_loading = false;
                    s.thumb_scheduler = None;
                    cx.notify();
                    None
                } else {
                    Some(sources)
                }
            })
        });
        if let Some(sources) = remaining_sources {
            let _ = cx.update(|cx| {
                start_import_thumb_pump(entity, scan_gen, is_removable, sources, cx);
            });
        }
    })
    .detach();
}

/// 启动导入缩略图调度泵：拥有独立 `thumb_gen` + `thumb_cancel`（与 `scan_cancel` 完全解耦，
/// 启动前先终止前任调度器杜绝双并发互杀），复用 `session.image_manager` 的缓存与就绪索引，
/// 采用视口命中感知 + 400ms 低优节流，消除后台补齐期间的高频全树重绘风暴。
fn start_import_thumb_pump(
    session: Entity<ImportSession>,
    scan_gen: u64,
    is_removable: bool,
    sources: Vec<SourceFile>,
    cx: &mut App,
) {
    if sources.is_empty() {
        return;
    }
    let Some((scheduler, key_to_ids, thumb_gen, thumb_cancel)) = session.update(cx, |s, cx| {
        if s.scan_gen != scan_gen || s.is_busy() {
            return None;
        }
        let cache = s.image_manager.thumbnail_cache()?.clone();
        let ready_index = s.image_manager.ready_index()?;

        // 停止前任缩略图调度器并分配独立代际与取消令牌，杜绝 Pump #1 与 Pump #2 并发互杀
        s.thumb_gen = s.thumb_gen.wrapping_add(1);
        s.thumb_cancel.store(true, Ordering::Relaxed);
        let thumb_cancel = Arc::new(AtomicBool::new(false));
        s.thumb_cancel = thumb_cancel.clone();
        let thumb_gen = s.thumb_gen;

        let mut key_to_ids: HashMap<String, Vec<u64>> = HashMap::new();
        for photo in &s.photos {
            if photo.primary.format.is_other() || photo.is_symlink {
                continue;
            }
            let key = cache.cache_key(&photo.primary, crate::image::THUMB_SIZE_GRID, "std");
            key_to_ids.entry(key).or_default().push(photo.id);
        }

        let scheduler = ThumbnailScheduler::start(
            cache,
            ready_index,
            sources,
            thumb_cancel.clone(),
            ThumbScheduleConfig {
                thumb_size: crate::image::THUMB_SIZE_GRID,
                workers: recommended_workers(is_removable),
                read_dimensions: true,
            },
        );
        s.thumb_scheduler = Some(scheduler.clone());
        s.thumbnails_loading = true;
        s.reset_thumb_viewport();
        cx.notify();
        Some((scheduler, key_to_ids, thumb_gen, thumb_cancel))
    }) else {
        return;
    };

    let weak = session.downgrade();
    cx.spawn(async move |cx: &mut gpui_kit::AsyncApp| {
        let mut sleep_ms = 25u64;
        let mut last_low_notify = Instant::now();
        let mut hydrated = false;

        loop {
            cx.background_executor()
                .timer(Duration::from_millis(sleep_ms))
                .await;

            let (snapshot, completions) = scheduler.take_progress();
            if snapshot.index_hydrated {
                hydrated = true;
            }

            let mut hit_visible = false;
            let keep = weak
                .update(cx, |s, cx| {
                    if s.thumb_gen != thumb_gen || !Arc::ptr_eq(&s.thumb_cancel, &thumb_cancel) {
                        return false;
                    }
                    // 建立当前 photo.id → index 的 O(N) 快查（仅在有 completions 时）
                    let mut applied = false;
                    if !completions.is_empty() {
                        let id_to_idx: HashMap<u64, usize> = s
                            .photos
                            .iter()
                            .enumerate()
                            .map(|(ix, p)| (p.id, ix))
                            .collect();
                        for c in completions {
                            if let Some(ids) = key_to_ids.get(&c.key) {
                                for &id in ids {
                                    if let Some(&ix) = id_to_idx.get(&id)
                                        && let Some(photo) = s.photos.get_mut(ix)
                                    {
                                        photo.thumb = Some(c.path.clone());
                                        photo.thumb_size = c.dimensions;
                                        applied = true;
                                        if s.is_photo_index_in_viewport(ix) {
                                            hit_visible = true;
                                        }
                                    }
                                }
                            }
                        }
                    }

                    s.thumb_done = snapshot.done;
                    s.thumb_total = snapshot.total;

                    if snapshot.finished {
                        s.thumbnails_loading = false;
                        s.thumb_scheduler = None;
                        cx.notify();
                        return false;
                    }

                    let throttle_due =
                        applied && last_low_notify.elapsed() >= Duration::from_millis(400);
                    if hit_visible || snapshot.high_dirty || snapshot.index_hydrated || throttle_due
                    {
                        last_low_notify = Instant::now();
                        cx.notify();
                    }
                    true
                })
                .unwrap_or(false);

            if !keep {
                break;
            }

            sleep_ms = if !hydrated || snapshot.high_dirty || snapshot.index_hydrated || hit_visible
            {
                25
            } else {
                120
            };
        }
    })
    .detach();
}

/// 异步去抖刷新导入预检计划（`ingest::plan_import`）：实时反馈磁盘空间、L1/L2 去重、冲突改名与完整路径示例。
pub fn refresh_import_plan(session: Entity<ImportSession>, plan_gen: u64, cx: &mut App) {
    let Some((root, sources, options, cancel)) = session.update(cx, |s, cx| {
        if s.plan_gen != plan_gen
            || s.is_busy()
            || s.scan_in_progress
            || s.mode == ImportMode::Add
        {
            return None;
        }
        let root = s.source.clone()?;
        let sources = s.collect_selected_primary_paths();
        if sources.is_empty() {
            return None;
        }
        let options = s.plan_options(cx);
        s.plan_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        s.plan_cancel = cancel.clone();
        Some((root, sources, options, cancel))
    }) else {
        return;
    };

    let worker_cancel = cancel.clone();
    let task = cx
        .background_executor()
        .spawn(async move { ingest::plan_import(&root, &sources, &options, &worker_cancel) });

    let weak = session.downgrade();
    cx.spawn(async move |cx: &mut gpui_kit::AsyncApp| {
        let result = task.await;
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let _ = weak.update(cx, |s, cx| {
            if s.plan_gen != plan_gen {
                return;
            }
            match result {
                Ok(plan) => {
                    // 回写 L1/L2/目标查重发现的重复照片标记
                    let mut dup_sources: HashSet<PathBuf> = HashSet::new();
                    for item in &plan.items {
                        if matches!(item.action, PlanAction::SkipDuplicate { .. }) {
                            dup_sources.insert(item.source.clone());
                        }
                    }
                    let mut dup_changed = false;
                    if !dup_sources.is_empty() {
                        for photo in &mut s.photos {
                            if !photo.is_duplicate && dup_sources.contains(&photo.primary.path) {
                                photo.is_duplicate = true;
                                dup_changed = true;
                            }
                        }
                    }
                    if dup_changed {
                        s.rebuild_filtered_and_buckets();
                    }

                    s.plan = ImportPlanView {
                        plan_gen,
                        computing: false,
                        to_write_files: plan.to_transfer_count,
                        to_write_groups: plan.to_transfer_groups,
                        duplicate_count: plan.duplicate_count,
                        conflict_rename_count: plan.conflict_count,
                        skipped_symlink_count: plan.skipped_symlink_count,
                        total_bytes: plan.total_bytes,
                        available_bytes: plan.available_bytes,
                        insufficient_space: plan.insufficient_space,
                        sample_destination: plan
                            .sample_destination
                            .as_ref()
                            .map(|p| p.to_string_lossy().into_owned()),
                        error: None,
                    };
                    s.cached_plan = Some((plan_gen, Arc::new(plan)));
                }
                Err(err) => {
                    s.plan = ImportPlanView {
                        plan_gen,
                        computing: false,
                        error: Some(err),
                        ..Default::default()
                    };
                    s.cached_plan = None;
                }
            }
            cx.notify();
        });
    })
    .detach();
}

/// 目录选择器（独立线程，不占后台线程池）；`start` 已按来源/目标区分起始路径。
pub fn pick_import_folder(
    session: Entity<ImportSession>,
    destination: bool,
    start: Option<PathBuf>,
    cx: &mut App,
) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("pt-import-picker".into())
        .spawn(move || {
            let _ = tx.send(super::super::folder_picker::pick_folder(start.as_deref()));
        })
        .ok();

    let weak = session.downgrade();
    cx.spawn(async move |cx: &mut gpui_kit::AsyncApp| {
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(80))
                .await;
            match rx.try_recv() {
                Ok(result) => {
                    let mut source_to_scan: Option<PathBuf> = None;
                    let _ = weak.update(cx, |s, cx| {
                        s.picker_open = false;
                        match result {
                            Ok(Some(path)) if destination => {
                                s.pending_destination = Some(path);
                            }
                            Ok(Some(path)) => {
                                source_to_scan = Some(path);
                            }
                            Ok(None) => {}
                            Err(e) => {
                                s.transient_notice = Some(FooterNotice {
                                    tone: NoticeTone::Warning,
                                    text: e,
                                });
                            }
                        }
                        cx.notify();
                    });
                    if let Some(path) = source_to_scan
                        && let Some(entity) = weak.upgrade()
                    {
                        let _ = cx.update(|cx| scan_import(entity, path, cx));
                    }
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    if weak.upgrade().is_none() {
                        break;
                    }
                }
                Err(_) => {
                    let _ = weak.update(cx, |s, cx| {
                        s.picker_open = false;
                        s.transient_notice = Some(FooterNotice {
                            tone: NoticeTone::Warning,
                            text: "目录选择器意外退出，请重试".into(),
                        });
                        cx.notify();
                    });
                    break;
                }
            }
        }
    })
    .detach();
}

/// 可取消的单张 2560px 母版路径加载（走磁盘 `PathBuf` + `preview_cache(6)` 彻底止漏），
/// 并在就绪后顺手预热下一张可见照片。
pub fn load_import_preview(session: Entity<ImportSession>, cx: &mut App) {
    let Some((source, next_source, image_manager, preview_gen, cancel)) =
        session.update(cx, |s, cx| {
            let Some(pos) = s.active_visible_pos else {
                return None;
            };
            let (source, is_symlink) = {
                let (_, photo) = s.photo_at_visible(pos)?;
                (photo.primary.clone(), photo.is_symlink)
            };

            if s.preview
                .as_ref()
                .is_some_and(|p| p.source_path == source.path)
            {
                s.preview_loading = false;
                s.preview_error = None;
                return None;
            }

            s.preview_gen = s.preview_gen.wrapping_add(1);
            s.preview_cancel.store(true, Ordering::Relaxed);
            let cancel = Arc::new(AtomicBool::new(false));
            s.preview_cancel = cancel.clone();

            if source.format.is_other() {
                s.preview = None;
                s.preview_loading = false;
                s.preview_error = Some("视频文件不支持大图预览".into());
                cx.notify();
                return None;
            }
            if is_symlink {
                s.preview = None;
                s.preview_loading = false;
                s.preview_error = Some("符号链接文件跳过大图预览".into());
                cx.notify();
                return None;
            }

            let next_source = s
                .photo_at_visible(pos + 1)
                .map(|(_, p)| p.primary.clone())
                .filter(|src| !src.format.is_other());

            s.preview = None;
            s.preview_loading = true;
            s.preview_error = None;
            cx.notify();
            Some((source, next_source, s.image_manager.clone(), s.preview_gen, cancel))
        })
    else {
        return;
    };

    let weak = session.downgrade();
    let path = source.path.clone();
    let bg_cancel = cancel.clone();
    let bg_manager = image_manager.clone();
    let task = cx
        .background_executor()
        .spawn(async move { bg_manager.ensure_master_path(&source, Some(&bg_cancel)) });

    cx.spawn(async move |cx: &mut gpui_kit::AsyncApp| {
        let result = task.await;
        let still_current = weak
            .update(cx, |s, cx| {
                if s.preview_gen != preview_gen || !Arc::ptr_eq(&s.preview_cancel, &cancel) {
                    return false;
                }
                s.preview_loading = false;
                match result {
                    Ok((master_path, dimensions)) => {
                        s.preview = Some(ImportPreviewAsset {
                            source_path: path,
                            master_path,
                            dimensions,
                        });
                        s.preview_error = None;
                    }
                    Err(e) => {
                        if !cancel.load(Ordering::Relaxed) {
                            s.preview_error = Some(format!("预览载入失败：{e}"));
                        }
                    }
                }
                cx.notify();
                true
            })
            .unwrap_or(false);

        // 后台预热下一张 2560px 母版到磁盘（切下一张即秒开；切图/关窗立刻取消）
        if still_current
            && let Some(next_src) = next_source
            && !cancel.load(Ordering::Relaxed)
        {
            cx.background_executor()
                .spawn(async move {
                    let _ = image_manager.ensure_master_path(&next_src, Some(&cancel));
                })
                .detach();
        }
    })
    .detach();
}

/// 关闭导入窗并切换到目标目录（保留 `recursive` 语义，并用 `HashSet` O(N+M) 恢复选中集）。
pub fn browse_import(
    session: &mut ImportSession,
    target: PathBuf,
    selected: Vec<PathBuf>,
    recursive: bool,
    window: &mut Window,
    cx: &mut Context<ImportSession>,
) {
    if session.is_busy() {
        return;
    }
    let parent = session.parent.clone();
    // 即将主动扫描目标目录，清空 close() 里的自动联动避免重复触发 start_scan
    session.moved_sources.clear();
    session.touched_destinations.clear();
    session.close(window, cx);

    let first_selected = selected.first().map(|p| p.to_string_lossy().into_owned());
    let selected_set: HashSet<String> = selected
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();

    cx.spawn(async move |_, async_cx| {
        let Some(parent) = parent.upgrade() else {
            return;
        };
        let generation = async_cx.update(|cx| {
            parent.update(cx, |app, _| {
                // 防止历史单层 browse_position 覆写显式要求的 recursive 扫描范围
                let target_str = target.to_string_lossy();
                if let Some(pos) = app
                    .app_config
                    .browse_positions
                    .iter_mut()
                    .find(|p| p.directory == target_str.as_ref())
                {
                    pos.recursive = recursive;
                }
                if let Some(first) = first_selected.clone() {
                    app.pending_select_path = Some(first);
                }
            });
            start_scan(parent.clone(), target.clone(), recursive, cx);
            parent.read(cx).scan_generation
        });
        if selected_set.is_empty() {
            return;
        }
        loop {
            async_cx
                .background_executor()
                .timer(Duration::from_millis(80))
                .await;
            let (keep, refresh_copy) = async_cx.update(|cx| {
                parent.update(cx, |app, cx| {
                    if app.scan_generation != generation
                        || app.current_dir.as_ref() != Some(&target)
                    {
                        return (false, false);
                    }
                    if app.is_scanning {
                        return (true, false);
                    }
                    let matched: Vec<usize> = app
                        .items
                        .iter()
                        .enumerate()
                        .filter(|(_, m)| selected_set.contains(&m.primary_path))
                        .map(|(ix, _)| ix)
                        .collect();
                    // 仅当存在实际匹配项时覆盖选中集（防可移动卡跳过 RAW 场景把默认选中清空）
                    let mut need_copy_refresh = false;
                    if !matched.is_empty() {
                        app.selected_indices = matched;
                        app.anchor_index = app.selected_indices.first().copied();
                        if app.copy.scope == crate::state::CopyScope::Selected {
                            app.copy.preview_fingerprint = None;
                            need_copy_refresh = true;
                        }
                        cx.notify();
                    }
                    (false, need_copy_refresh)
                })
            });
            if refresh_copy {
                let _ = async_cx.update(|cx| {
                    super::copy::schedule_copy_preview_refresh(parent.clone(), false, cx);
                });
            }
            if !keep {
                break;
            }
        }
    })
    .detach();
}

enum ImportExecMsg {
    Progress(ImportProgress),
    Finished(Result<(ImportPlan, ingest::ImportExecutionReport), String>),
}

/// 两阶段执行导入：复用匹配 `cached_plan`（或现场 `plan_import`）→ `execute_import_plan`，
/// 实时上报字节级进度、EMA MB/s 与 ETA，完成后清理 Move 幽灵项并支持自动打开目标。
pub fn run_import(session: Entity<ImportSession>, cx: &mut App) {
    let Some((
        root,
        sources,
        options,
        cached_plan,
        run_gen,
        cancel,
        parent,
        initial_total_files,
        initial_total_bytes,
    )) = session.update(cx, |s, cx| {
        if s.is_busy() || s.scan_in_progress || s.mode == ImportMode::Add {
            return None;
        }
        if s.mode == ImportMode::Move && s.source_read_only {
            s.phase = ImportPhase::Ready;
            s.transient_notice = Some(FooterNotice {
                tone: NoticeTone::Danger,
                text: "来源介质为只读保护，无法移动，请改用复制模式".into(),
            });
            cx.notify();
            return None;
        }
        if let Some(err) = s.blocking_error(cx) {
            s.transient_notice = Some(FooterNotice {
                tone: NoticeTone::Warning,
                text: err,
            });
            cx.notify();
            return None;
        }
        let root = s.source.clone()?;
        let sources = s.collect_selected_primary_paths();
        if sources.is_empty() {
            return None;
        }
        let options = s.plan_options(cx);
        let reusable_plan = s
            .cached_plan
            .as_ref()
            .filter(|(g, p)| *g == s.plan_gen && plan_matches_options(p, &options))
            .map(|(_, p)| p.clone());

        // 停掉后台缩略图/预检/预览，把存储卡 I/O 带宽完全让给导入传输
        s.scan_cancel.store(true, Ordering::Relaxed);
        s.thumb_gen = s.thumb_gen.wrapping_add(1);
        s.thumb_cancel.store(true, Ordering::Relaxed);
        s.plan_cancel.store(true, Ordering::Relaxed);
        s.preview_cancel.store(true, Ordering::Relaxed);
        s.plan.computing = false;
        s.thumbnails_loading = false;
        s.thumb_scheduler = None;

        s.run_gen = s.run_gen.wrapping_add(1);
        s.run_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        s.run_cancel = cancel.clone();

        let total_files = reusable_plan
            .as_ref()
            .map(|p| p.to_transfer_count)
            .unwrap_or(s.selected_file_count);
        let total_bytes = reusable_plan
            .as_ref()
            .map(|p| p.total_bytes)
            .unwrap_or(s.selected_bytes);

        s.transient_notice = None;
        s.pending_auto_open = None;
        s.phase = ImportPhase::Running(ImportProgressView {
            done_files: 0,
            total_files,
            done_bytes: 0,
            total_bytes,
            current_file: String::new(),
            speed_bps: 0.0,
            eta_secs: None,
            elapsed_ms: 0,
        });
        cx.notify();
        Some((
            root,
            sources,
            options,
            reusable_plan,
            s.run_gen,
            cancel,
            s.parent.clone(),
            total_files,
            total_bytes,
        ))
    }) else {
        return;
    };

    let mode = options.mode;
    let (tx, rx) = std::sync::mpsc::channel::<ImportExecMsg>();
    let worker_cancel = cancel.clone();
    let root_for_worker = root.clone();

    std::thread::Builder::new()
        .name("pt-import-exec".into())
        .spawn(move || {
            let result = (|| {
                let plan = match cached_plan {
                    Some(arc_plan) => (*arc_plan).clone(),
                    None => ingest::plan_import(&root_for_worker, &sources, &options, &worker_cancel)?,
                };
                if plan.insufficient_space {
                    return Err("目标磁盘剩余空间不足，已取消导入".into());
                }
                let report = ingest::execute_import_plan(&plan, &worker_cancel, |progress| {
                    if tx.send(ImportExecMsg::Progress(progress.clone())).is_err() {
                        worker_cancel.store(true, Ordering::Relaxed);
                    }
                })?;
                Ok::<_, String>((plan, report))
            })();
            let _ = tx.send(ImportExecMsg::Finished(result));
        })
        .ok();

    let weak = session.downgrade();
    cx.spawn(async move |cx: &mut gpui_kit::AsyncApp| {
        let started = Instant::now();
        let mut last_sample_time = started;
        let mut last_sample_bytes = 0u64;
        let mut ema_speed_bps = 0.0f64;
        let mut latest_view = ImportProgressView {
            total_files: initial_total_files,
            total_bytes: initial_total_bytes,
            ..Default::default()
        };

        loop {
            cx.background_executor()
                .timer(Duration::from_millis(80))
                .await;

            let mut last_progress: Option<ImportProgress> = None;
            let mut finished: Option<Result<(ImportPlan, ingest::ImportExecutionReport), String>> =
                None;

            loop {
                match rx.try_recv() {
                    Ok(ImportExecMsg::Progress(p)) => last_progress = Some(p),
                    Ok(ImportExecMsg::Finished(res)) => {
                        finished = Some(res);
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(_) => {
                        finished = Some(Err(
                            "导入任务意外退出，已完成的文件保留，请核对结果后重试".into(),
                        ));
                        break;
                    }
                }
            }

            if let Some(p) = last_progress {
                let now = Instant::now();
                let dt = now.duration_since(last_sample_time).as_secs_f64();
                if dt >= 0.15 {
                    let delta_bytes = p.bytes_done.saturating_sub(last_sample_bytes);
                    let instant_bps = delta_bytes as f64 / dt;
                    ema_speed_bps = if ema_speed_bps <= 1.0 {
                        instant_bps
                    } else {
                        0.3 * instant_bps + 0.7 * ema_speed_bps
                    };
                    last_sample_time = now;
                    last_sample_bytes = p.bytes_done;
                }
                let elapsed_ms = started.elapsed().as_millis() as u64;
                let effective_speed = if ema_speed_bps > 1.0 {
                    ema_speed_bps
                } else if elapsed_ms > 100 && p.bytes_done > 0 {
                    p.bytes_done as f64 / (elapsed_ms as f64 / 1000.0)
                } else {
                    0.0
                };
                let eta_secs = if effective_speed > 1.0 && p.total_bytes > p.bytes_done {
                    Some(((p.total_bytes - p.bytes_done) as f64 / effective_speed).ceil() as u64)
                } else {
                    None
                };
                latest_view = ImportProgressView {
                    done_files: p.done_files,
                    total_files: p.total_files,
                    done_bytes: p.bytes_done,
                    total_bytes: p.total_bytes,
                    current_file: p.current_file,
                    speed_bps: effective_speed,
                    eta_secs,
                    elapsed_ms,
                };
            }

            let is_end = finished.is_some();
            let mut undo_journal = Vec::new();
            let mut dest_to_record: Option<String> = None;

            let updated = weak.update(cx, |s, cx| {
                // 严格代际与取消令牌一致性校验，防止串台
                if s.run_gen != run_gen || !Arc::ptr_eq(&s.run_cancel, &cancel) {
                    return false;
                }

                if let Some(result) = finished {
                    let elapsed_ms = started.elapsed().as_millis() as u64;
                    match result {
                        Ok((plan, report)) => {
                            let dest_display = plan.destination_display.clone();
                            let mut failed_items = Vec::new();
                            let mut failed_sources: HashSet<PathBuf> = HashSet::new();
                            let mut succeeded_sources: HashSet<PathBuf> = HashSet::new();
                            let mut transferred_sources: HashSet<PathBuf> = HashSet::new();
                            let mut transferred_dests: Vec<PathBuf> = Vec::new();
                            let mut skipped_duplicates = 0usize;

                            for (src_path, outcome) in &report.results {
                                match outcome {
                                    ImportFileOutcome::Transferred(dst) => {
                                        succeeded_sources.insert(src_path.clone());
                                        transferred_sources.insert(src_path.clone());
                                        transferred_dests.push(dst.clone());
                                    }
                                    ImportFileOutcome::Skipped(_) => {
                                        skipped_duplicates += 1;
                                        succeeded_sources.insert(src_path.clone());
                                    }
                                    ImportFileOutcome::SkippedSymlink(_) => {
                                        // 符号链接不计入 skipped_duplicates，避免全软链误判为可打开目标目录
                                        succeeded_sources.insert(src_path.clone());
                                    }
                                    ImportFileOutcome::Failed(reason) => {
                                        failed_sources.insert(src_path.clone());
                                        failed_items.push(ImportFailureItem {
                                            source_path: src_path.clone(),
                                            display_name: src_path
                                                .file_name()
                                                .map(|n| n.to_string_lossy().into_owned())
                                                .unwrap_or_else(|| {
                                                    src_path.to_string_lossy().into_owned()
                                                }),
                                            reason: reason.clone(),
                                        });
                                    }
                                }
                            }

                            let summary = ImportCompletionSummary {
                                mode,
                                destination: dest_display.clone(),
                                succeeded_files: report.copied,
                                skipped_duplicates,
                                failed: failed_items,
                                cancelled: report.cancelled,
                                undoable: !report.undo_ops.is_empty(),
                                elapsed_ms,
                                transferred_bytes: report.bytes_transferred,
                            };

                            // Move 物理移除已搬走照片（若主图移走但配对 RAW 失败留卡则晋升 RAW 供重试）；
                            // Copy 与残留组仅在整组（primary / paired_raw / xmp）均无失败时才标重并取消勾选。
                            if mode == ImportMode::Move && !transferred_sources.is_empty() {
                                s.remove_moved_sources(&transferred_sources);
                            }
                            if !succeeded_sources.is_empty() {
                                let mut to_deselect = Vec::new();
                                for (ix, photo) in s.photos.iter_mut().enumerate() {
                                    let group_has_failure = failed_sources
                                        .contains(&photo.primary.path)
                                        || photo
                                            .paired_raw
                                            .as_ref()
                                            .is_some_and(|r| failed_sources.contains(&r.path))
                                        || photo
                                            .xmp_sidecar
                                            .as_ref()
                                            .is_some_and(|x| failed_sources.contains(x));
                                    if !group_has_failure
                                        && succeeded_sources.contains(&photo.primary.path)
                                    {
                                        photo.is_duplicate = true;
                                        to_deselect.push(ix);
                                    }
                                }
                                for ix in to_deselect {
                                    s.selected.remove(&ix);
                                }
                                s.recompute_selection_totals();
                                s.rebuild_filtered_and_buckets();
                            }

                            // 仅在真正有落地/命中有效目标时记录目标历史与自动联动
                            if summary.can_open_destination() {
                                let dest_str = dest_display.to_string_lossy().into_owned();
                                dest_to_record = Some(dest_str);
                                if report.copied > 0 {
                                    if !s.touched_destinations.contains(&dest_display) {
                                        s.touched_destinations.push(dest_display.clone());
                                    }
                                    if mode == ImportMode::Move {
                                        s.moved_sources.push((root.clone(), dest_display.clone()));
                                    }
                                }
                            }

                            let auto_open = s.auto_open_destination
                                && !summary.cancelled
                                && summary.succeeded_files > 0
                                && !summary.has_failures();
                            if auto_open {
                                let status_msg = format!(
                                    "导入完成：{} {} 个文件，跳过 {} 个{}",
                                    summary.mode.label(),
                                    summary.succeeded_files,
                                    summary.skipped_duplicates,
                                    if summary.undoable {
                                        "（Ctrl+Z 可撤销）"
                                    } else {
                                        ""
                                    }
                                );
                                s.pending_auto_open =
                                    Some((dest_display, transferred_dests, status_msg));
                            }

                            undo_journal = report.undo_ops;
                            s.cached_plan = None;
                            s.plan = ImportPlanView {
                                plan_gen: s.plan_gen,
                                ..Default::default()
                            };
                            s.phase = ImportPhase::Finished(summary);
                        }
                        Err(err) => {
                            s.phase = ImportPhase::Ready;
                            s.transient_notice = Some(FooterNotice {
                                tone: NoticeTone::Danger,
                                text: format!("导入失败：{err}"),
                            });
                        }
                    }
                    cx.notify();
                    return false;
                }

                // 仅在 Running / Cancelling 期间刷新实时进度
                match s.phase {
                    ImportPhase::Running(_) => {
                        s.phase = ImportPhase::Running(latest_view.clone());
                        cx.notify();
                    }
                    ImportPhase::Cancelling(_) => {
                        s.phase = ImportPhase::Cancelling(latest_view.clone());
                        cx.notify();
                    }
                    _ => return false,
                }
                true
            });

            if dest_to_record.is_some() || !undo_journal.is_empty() {
                let mut updated_recents: Option<Vec<PathBuf>> = None;
                let _ = parent.update(cx, |app, _| {
                    if !undo_journal.is_empty() {
                        app.op_journal.record(undo_journal);
                    }
                    if let Some(dest_str) = dest_to_record {
                        app.app_config.record_import_destination(&dest_str);
                        app.save_config();
                        updated_recents = Some(
                            app.app_config
                                .import
                                .recent_destinations
                                .iter()
                                .map(PathBuf::from)
                                .collect(),
                        );
                    }
                });
                if let Some(recents) = updated_recents {
                    let _ = weak.update(cx, |s, cx| {
                        s.recent_destinations = recents;
                        cx.notify();
                    });
                }
            }

            let keep = updated.unwrap_or(false);
            if is_end || !keep {
                cancel.store(true, Ordering::Relaxed);
                break;
            }
        }
    })
    .detach();
}
