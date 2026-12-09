//! 快速识图引擎桥（纯内存解码与识别：不创建 `.pt/`、不写入 `folder_db` / `global.db`）。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::{App, AppContext as _, Entity, Window};
use photo_domain::{BBox, ImageFormat, Recognition};
use photo_recognize::{
    BIRDTRACE_MAP_FILE, BIRDTRACE_MODEL_FILE, RecognizeInput, RecognizeMode, RecognizeOptions,
    TileDetectionMode,
};

use crate::model::quick_identify::{
    QuickIdentifySource, is_viewable_image_path, merge_manual_subject,
};
use crate::state::app_state::{ActiveDialog, AppState, data_root};
use crate::state::clipboard_file::{
    ClipboardImagePayload, read_clipboard_image, snapshot_gpui_clipboard,
};
use crate::state::engine_ops::recognize::ensure_recognizer;
use crate::state::quick_identify_session::{
    QUICK_PREVIEW_MAX_EDGE, QUICK_THUMB_MAX_EDGE, QuickIdentifyEntry, QuickIdentifySession,
    dynamic_image_to_render_image,
};

const QUICK_RECOGNIZE_MAX_SIDE: u32 = 2048;
const MAX_DROPPED_FILES_PER_BATCH: usize = 8;

/// 复用或创建常驻的 `QuickIdentifySession`（保留本次会话内的临时识图历史）。
pub fn ensure_quick_identify_session(
    parent: Entity<AppState>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<QuickIdentifySession> {
    if let Some(existing) = parent.read(cx).quick_identify_session.clone() {
        return existing;
    }
    let initial_region = parent.read(cx).app_config.recognition_region.clone();
    let birdtrace_available = data_root().is_some_and(|root| {
        root.join("models").join(BIRDTRACE_MODEL_FILE).exists()
            && root.join("data/taxon").join(BIRDTRACE_MAP_FILE).exists()
    });
    let weak_parent = parent.downgrade();
    let session = cx.new(|cx| {
        QuickIdentifySession::new(weak_parent, initial_region, birdtrace_available, window, cx)
    });
    parent.update(cx, |state, _cx| {
        state.quick_identify_session = Some(session.clone());
    });
    session
}

/// 打开「快速识图」独立模态弹窗并聚焦。
pub fn open_quick_identify(parent: Entity<AppState>, window: &mut Window, cx: &mut App) {
    let session = ensure_quick_identify_session(parent.clone(), window, cx);
    let focus = session.read(cx).dialog_focus.clone();
    parent.update(cx, |state, cx| {
        state.active_dialog = Some(ActiveDialog::QuickIdentify);
        cx.notify();
    });
    window.on_next_frame(move |window, cx| focus.focus(window, cx));
}

struct PreparedQuickImage {
    source: QuickIdentifySource,
    display_name: String,
    captured_at: String,
    orig_dims: (u32, u32),
    decoded: Arc<image::DynamicImage>,
    preview_image: Arc<gpui_kit::RenderImage>,
    thumb_image: Arc<gpui_kit::RenderImage>,
}

fn prepare_dynamic_image(
    img: image::DynamicImage,
    source: QuickIdentifySource,
) -> PreparedQuickImage {
    let long = img.width().max(img.height());
    let capped = if long > QUICK_RECOGNIZE_MAX_SIDE {
        img.resize(
            QUICK_RECOGNIZE_MAX_SIDE,
            QUICK_RECOGNIZE_MAX_SIDE,
            image::imageops::FilterType::Triangle,
        )
    } else {
        img
    };
    let orig_dims = (capped.width().max(1), capped.height().max(1));
    let preview_image = dynamic_image_to_render_image(&capped, QUICK_PREVIEW_MAX_EDGE);
    let thumb_image = dynamic_image_to_render_image(&capped, QUICK_THUMB_MAX_EDGE);
    let now_hms = chrono::Local::now().format("%H:%M:%S").to_string();
    let display_name = source.display_name(&now_hms);
    PreparedQuickImage {
        source,
        display_name,
        captured_at: now_hms,
        orig_dims,
        decoded: Arc::new(capped),
        preview_image,
        thumb_image,
    }
}

fn decode_local_image_for_quick_identify(path: &std::path::Path) -> Result<image::DynamicImage, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_default();
    let format = ImageFormat::from_extension(&ext).unwrap_or(ImageFormat::Other);
    if format.is_other() {
        return Err(format!("不支持的图片格式：{}", path.display()));
    }
    photo_engine::thumbnail::decode_image_for_recognition(path, &format, QUICK_RECOGNIZE_MAX_SIDE)
        .map_err(|e| format!("读取图片失败：{e}"))
}

fn insert_prepared_and_recognize(
    session: Entity<QuickIdentifySession>,
    prepared: PreparedQuickImage,
    activate: bool,
    cx: &mut App,
) {
    let entry_id = session.update(cx, |s, cx| {
        let id = s.allocate_entry_id();
        let region_used = s.region.clone();
        let classifier_mode_used = s.classifier_mode;
        let entry = QuickIdentifyEntry {
            id,
            source: prepared.source,
            display_name: prepared.display_name,
            captured_at: prepared.captured_at,
            orig_dims: prepared.orig_dims,
            decoded: prepared.decoded,
            preview_image: prepared.preview_image,
            thumb_image: prepared.thumb_image,
            recognition: None,
            region_used,
            classifier_mode_used,
            selected_subject_index: None,
            error: None,
            recognizing: true,
        };
        if activate {
            s.push_entry(entry);
        } else {
            let prev_active = s.active_id;
            s.push_entry(entry);
            if prev_active.is_some() {
                s.active_id = prev_active;
            }
        }
        s.notice = None;
        cx.notify();
        id
    });
    run_quick_recognition(
        session,
        entry_id,
        RecognizeMode::Auto {
            focus_override: None,
        },
        None,
        cx,
    );
}

/// 从系统剪贴板读取图片并执行快速识别。
///
/// `open_only_on_image = true` 用于主界面快捷键 `Ctrl+V`：若剪贴板没有图片或图片文件，
/// 不打开弹窗、仅在主状态栏轻提示；`false` 用于弹窗内粘贴，失败时直接在弹窗内提示。
pub fn paste_quick_identify(
    parent: Entity<AppState>,
    window: &mut Window,
    cx: &mut App,
    open_only_on_image: bool,
) {
    let snapshot = snapshot_gpui_clipboard(cx);
    let weak_parent = parent.downgrade();
    let window_handle = window.window_handle();

    cx.spawn(async move |async_cx| {
        let decoded: Result<PreparedQuickImage, String> = async_cx
            .background_executor()
            .spawn(async move {
                let payload = read_clipboard_image(snapshot)?;
                match payload {
                    ClipboardImagePayload::EncodedBytes(bytes) => {
                        let img = photo_engine::thumbnail::decode_bytes_for_recognition(
                            &bytes,
                            QUICK_RECOGNIZE_MAX_SIDE,
                        )
                        .map_err(|e| format!("解码剪贴板图片失败：{e}"))?;
                        Ok(prepare_dynamic_image(img, QuickIdentifySource::ClipboardImage))
                    }
                    ClipboardImagePayload::Rgba {
                        width,
                        height,
                        bytes,
                    } => {
                        let rgba = image::RgbaImage::from_raw(width, height, bytes)
                            .ok_or_else(|| "剪贴板图像像素缓冲无效".to_string())?;
                        Ok(prepare_dynamic_image(
                            image::DynamicImage::ImageRgba8(rgba),
                            QuickIdentifySource::ClipboardImage,
                        ))
                    }
                    ClipboardImagePayload::FilePath(path) => {
                        let img = decode_local_image_for_quick_identify(&path)?;
                        Ok(prepare_dynamic_image(
                            img,
                            QuickIdentifySource::ClipboardFile(path),
                        ))
                    }
                }
            })
            .await;

        let _ = async_cx.update(|cx| {
            let Some(app) = weak_parent.upgrade() else {
                return;
            };
            let _ = window_handle.update(cx, |_, window, cx| match decoded {
                Ok(prepared) => {
                    let session = ensure_quick_identify_session(app.clone(), window, cx);
                    let focus = session.read(cx).dialog_focus.clone();
                    app.update(cx, |state, cx| {
                        state.active_dialog = Some(ActiveDialog::QuickIdentify);
                        cx.notify();
                    });
                    window.on_next_frame(move |window, cx| focus.focus(window, cx));
                    insert_prepared_and_recognize(session, prepared, true, cx);
                }
                Err(err) => {
                    if open_only_on_image {
                        app.update(cx, |state, cx| {
                            state.set_status_message(
                                "剪贴板中没有图片或本地图片文件（可点击顶栏「识图」选本地图片）",
                            );
                            cx.notify();
                        });
                    } else if let Some(session) = app.read(cx).quick_identify_session.clone() {
                        session.update(cx, |s, cx| {
                            s.notice = Some((err, true));
                            cx.notify();
                        });
                    }
                }
            });
        });
    })
    .detach();
}

/// 载入单张本地图片文件并启动临时自动识别（不写 `.pt/` 与名录）。
pub fn identify_file_in_quick_identify(
    session: Entity<QuickIdentifySession>,
    path: PathBuf,
    source: QuickIdentifySource,
    cx: &mut App,
) {
    if !is_viewable_image_path(&path) {
        session.update(cx, |s, cx| {
            s.notice = Some((format!("不支持的图片格式：{}", path.display()), true));
            cx.notify();
        });
        return;
    }
    let weak = session.downgrade();
    cx.spawn(async move |async_cx| {
        let prepared = async_cx
            .background_executor()
            .spawn(async move {
                let img = decode_local_image_for_quick_identify(&path)?;
                Ok::<PreparedQuickImage, String>(prepare_dynamic_image(img, source))
            })
            .await;

        let _ = async_cx.update(|cx| {
            let Some(session) = weak.upgrade() else {
                return;
            };
            match prepared {
                Ok(prep) => insert_prepared_and_recognize(session, prep, true, cx),
                Err(err) => {
                    session.update(cx, |s, cx| {
                        s.notice = Some((err, true));
                        cx.notify();
                    });
                }
            }
        });
    })
    .detach();
}

/// 处理快速识图弹窗打开时的外部拖入文件（与主界面导入拖放彻底分离）。
pub fn handle_quick_identify_drop(
    parent: Entity<AppState>,
    dropped: Vec<PathBuf>,
    window: &mut Window,
    cx: &mut App,
) {
    let session = ensure_quick_identify_session(parent, window, cx);
    let files: Vec<PathBuf> = dropped
        .into_iter()
        .filter(|p| p.is_file() && is_viewable_image_path(p))
        .take(MAX_DROPPED_FILES_PER_BATCH)
        .collect();

    if files.is_empty() {
        session.update(cx, |s, cx| {
            s.notice = Some(("拖入的项目不含可识别的图片文件".to_string(), true));
            cx.notify();
        });
        return;
    }

    for path in files {
        identify_file_in_quick_identify(
            session.clone(),
            path.clone(),
            QuickIdentifySource::DroppedFile(path),
            cx,
        );
    }
}

/// 按当前弹窗临时地区重新识别当前激活图片（纯内存，不重新解码文件）。
pub fn re_recognize_active(session: Entity<QuickIdentifySession>, cx: &mut App) {
    let active_id = session.read(cx).active_id;
    let Some(entry_id) = active_id else {
        return;
    };
    run_quick_recognition(
        session,
        entry_id,
        RecognizeMode::Auto {
            focus_override: None,
        },
        None,
        cx,
    );
}

/// 在当前图片内存像素上运行手动拉框识别，并把新主体追加进当前条目。
pub fn recognize_manual_region(
    session: Entity<QuickIdentifySession>,
    entry_id: u64,
    bbox: BBox,
    cx: &mut App,
) {
    run_quick_recognition(
        session,
        entry_id,
        RecognizeMode::Region(bbox),
        Some(bbox),
        cx,
    );
}

fn run_quick_recognition(
    session: Entity<QuickIdentifySession>,
    entry_id: u64,
    mode: RecognizeMode,
    manual_bbox: Option<BBox>,
    cx: &mut App,
) {
    let (parent_weak, region, classifier_mode, entry_snap) = {
        let s = session.read(cx);
        let snap = s
            .entries
            .iter()
            .find(|e| e.id == entry_id)
            .map(|e| (e.display_name.clone(), e.decoded.clone()));
        (s.parent.clone(), s.region.clone(), s.classifier_mode, snap)
    };
    let Some((display_name, decoded)) = entry_snap else {
        return;
    };
    let Some(parent) = parent_weak.upgrade() else {
        return;
    };

    let (shared, recognize_options) = parent.update(cx, |state, _cx| {
        state.recognizer_last_used = Instant::now();
        let tile_detection = match state.app_config.tile_detection {
            photo_config::TileDetectionMode::Auto => TileDetectionMode::Auto,
            photo_config::TileDetectionMode::Always => TileDetectionMode::Always,
            photo_config::TileDetectionMode::Off => TileDetectionMode::Off,
        };
        let opts = RecognizeOptions {
            tile_detection,
            max_subjects: state.app_config.recognition_max_subjects,
            classifier_mode,
            ..RecognizeOptions::default()
        };
        (state.recognizer.clone(), opts)
    });

    let Some(data_root) = data_root() else {
        session.update(cx, |s, cx| {
            if let Some(entry) = s.entries.iter_mut().find(|e| e.id == entry_id) {
                entry.recognizing = false;
                entry.error = Some("无法定位模型与名录库数据目录 (PHOTO_DATA_DIR)".to_string());
            }
            cx.notify();
        });
        return;
    };
    let models_dir = data_root.join("models");
    let catalog_db = data_root.join("data/bird_catalog.db");

    let job_gen = session.update(cx, |s, cx| {
        s.job_gen = s.job_gen.wrapping_add(1);
        if let Some(entry) = s.entries.iter_mut().find(|e| e.id == entry_id) {
            entry.recognizing = true;
            entry.error = None;
        }
        cx.notify();
        s.job_gen
    });

    let weak_session = session.downgrade();
    let weak_parent = parent.downgrade();
    let region_for_worker = region.clone();

    cx.spawn(async move |async_cx| {
        let result: Result<Recognition, String> = async_cx
            .background_executor()
            .spawn(async move {
                ensure_recognizer(&shared, &models_dir, &catalog_db, &region_for_worker)?;
                let mut guard = shared.lock();
                let Some(recognizer) = guard.as_mut() else {
                    return Err("识别器未就绪".to_string());
                };
                recognizer.set_region(&region_for_worker);
                let input = RecognizeInput::Decoded {
                    base_name: &display_name,
                    image: decoded.as_ref().clone(),
                };
                recognizer
                    .recognize_input_with_options(input, mode, recognize_options, None)
                    .map_err(|e| e.to_string())
            })
            .await;

        let _ = async_cx.update(|cx| {
            if let Some(app) = weak_parent.upgrade() {
                app.update(cx, |state, _cx| {
                    state.recognizer_last_used = Instant::now();
                });
            }
            let Some(session) = weak_session.upgrade() else {
                return;
            };
            session.update(cx, |s, cx| {
                // 若在手动框选过程中又发起了新一轮全图识别，仅丢弃过期结果；不同条目的并发仍允许回写
                let is_stale_auto = manual_bbox.is_none() && s.job_gen != job_gen && s.active_id == Some(entry_id);
                let Some(entry) = s.entries.iter_mut().find(|e| e.id == entry_id) else {
                    return;
                };
                entry.recognizing = false;
                if is_stale_auto {
                    cx.notify();
                    return;
                }
                match result {
                    Err(err) => {
                        entry.error = Some(err.clone());
                        s.notice = Some((err, true));
                    }
                    Ok(rec) => {
                        entry.error = None;
                        entry.region_used = region;
                        entry.classifier_mode_used = classifier_mode;
                        if let Some(bbox) = manual_bbox {
                            let (merged, new_idx) =
                                merge_manual_subject(entry.recognition.as_ref(), rec, bbox);
                            entry.recognition = Some(merged);
                            entry.selected_subject_index = Some(new_idx);
                            s.region_bbox_pending = None;
                            s.region_select_mode = false;
                            let name = entry
                                .active_subject()
                                .and_then(|sub| sub.taxon.as_ref())
                                .map(|t| t.display_name())
                                .unwrap_or_else(|| "未检出物种".to_string());
                            s.notice = Some((format!("手动框选识别：{name}"), false));
                        } else {
                            entry.selected_subject_index =
                                rec.subjects.first().map(|sub| sub.index);
                            entry.recognition = Some(rec);
                        }
                    }
                }
                cx.notify();
            });
        });
    })
    .detach();
}
