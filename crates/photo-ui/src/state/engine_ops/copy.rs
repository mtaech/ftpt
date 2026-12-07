//! 「保存到电脑」（来源导航 + 复制计划预览 + 后台分块复制与取消）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::{App, Entity};
use photo_domain::CaptureMeta;
use photo_engine::copy;

use super::super::app_state::{AppState, CopyOutcome, CopyScope};
use super::scan::start_scan;

enum CopyMessage {
    Planned { total: u32 },
    Progress { done: u32, current: String },
    Finished(CopyFinished),
}

struct CopyFinished {
    copied: usize,
    skipped: usize,
    failed: usize,
    cancelled: bool,
    results: Vec<(String, CopyOutcome)>,
    error: Option<String>,
}

fn renamed_from(expected: &Path, actual: &Path) -> bool {
    if actual == expected {
        return true;
    }
    if expected.parent() != actual.parent() || expected.extension() != actual.extension() {
        return false;
    }
    let (Some(expected_stem), Some(actual_stem)) = (expected.file_stem(), actual.file_stem()) else {
        return false;
    };
    let expected_stem = expected_stem.to_string_lossy();
    let actual_stem = actual_stem.to_string_lossy();
    let Some(suffix) = actual_stem.strip_prefix(expected_stem.as_ref()) else {
        return false;
    };
    let Some(number) = suffix.strip_prefix('_') else {
        return false;
    };
    !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
}

/// 把引擎的聚合报告还原成「每文件一条」的结果列表。
pub fn copy_results_from_report(
    plan: &copy::CopyPlan,
    report: &copy::CopyReport,
) -> Vec<(String, CopyOutcome)> {
    let mut results = Vec::new();
    let (mut copied_at, mut skipped_at, mut failed_at) = (0usize, 0usize, 0usize);
    for item in &plan.items {
        let expected = plan.dest_root.join(&item.relative);
        let relative = item.relative.to_string_lossy().to_string();
        if let Some((target, error)) = report.failed.get(failed_at)
            && renamed_from(&expected, target)
        {
            results.push((relative, CopyOutcome::Failed(error.clone())));
            failed_at += 1;
            continue;
        }
        if let Some(target) = report.skipped.get(skipped_at)
            && *target == expected
        {
            results.push((
                relative,
                CopyOutcome::Skipped(target.to_string_lossy().to_string()),
            ));
            skipped_at += 1;
            continue;
        }
        if let Some(target) = report.copied.get(copied_at)
            && renamed_from(&expected, target)
        {
            results.push((
                relative,
                CopyOutcome::Copied(target.to_string_lossy().to_string()),
            ));
            copied_at += 1;
            continue;
        }
    }
    results
}

/// 逐文件结果 → (copied, skipped, failed) 计数（面板完成态用）。
pub fn copy_outcome_counts(results: &[(String, CopyOutcome)]) -> (usize, usize, usize) {
    let mut copied = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    for (_, outcome) in results {
        match outcome {
            CopyOutcome::Copied(_) => copied += 1,
            CopyOutcome::Skipped(_) => skipped += 1,
            CopyOutcome::Failed(_) => failed += 1,
        }
    }
    (copied, skipped, failed)
}

/// 复制收尾的状态栏文案（纯函数，便于单测取消分支）。
pub fn copy_summary(copied: usize, skipped: usize, failed: usize, cancelled: bool) -> String {
    if cancelled {
        format!("复制已取消：成功 {copied}，跳过 {skipped}，失败 {failed}（已复制的文件保留）")
    } else {
        format!("复制完成：成功 {copied}，跳过 {skipped}，失败 {failed}")
    }
}

/// 目标目录校验（纯函数）。
pub fn copy_dest_error(dest: Option<&Path>, current: Option<&Path>) -> Option<String> {
    let dest = match dest {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => return Some("请先选择复制目标文件夹".to_string()),
    };
    let Some(current) = current else {
        return None;
    };
    if dest == current {
        return Some("目标文件夹不能是当前浏览的文件夹".to_string());
    }
    if dest.starts_with(current) {
        return Some(
            "目标文件夹在当前浏览的文件夹内部，复制出的副本会被再次扫描；请选择其他位置"
                .to_string(),
        );
    }
    None
}

/// 按范围口径挑出待复制的源路径（纯函数，便于单测）。
pub fn copy_source_paths_from(
    indices: &[usize],
    items: &[CaptureMeta],
    current_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let Some(root) = current_dir else {
        return Vec::new();
    };
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut out = Vec::new();
    for &index in indices {
        let Some(meta) = items.get(index) else {
            continue;
        };
        if meta.primary_path.is_empty() {
            continue;
        }
        let path = PathBuf::from(&meta.primary_path);
        if path.strip_prefix(root).is_err() {
            continue;
        }
        if seen.insert(path.clone()) {
            out.push(path);
        }
    }
    out
}

/// 按当前 CopyDraft 的范围口径取源路径（Selected / VisibleRange）。
pub fn copy_source_paths(state: &AppState) -> Vec<PathBuf> {
    let indices: Vec<usize> = match state.copy.scope {
        CopyScope::Selected => state.selected_indices.clone(),
        CopyScope::VisibleRange => state.display_order.clone(),
    };
    copy_source_paths_from(&indices, &state.items, state.current_dir.as_deref())
}

/// 「保存到电脑」预览统计（全部来自引擎的 `CopyPlan`，UI 不另算）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CopyPreviewCounts {
    pub files: usize,
    pub bytes: u64,
    pub conflicts: usize,
    pub skipped_same: usize,
}

/// 计算预览统计，配对与冲突口径完全走引擎的 `build_copy_plan`。
pub fn copy_preview_counts(
    paths: &[PathBuf],
    root: &Path,
    dest: Option<&Path>,
    pair_raw: bool,
) -> CopyPreviewCounts {
    if paths.is_empty() {
        return CopyPreviewCounts::default();
    }
    let dest_root = match dest {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => std::env::temp_dir().join(format!("pt-copy-preview-none-{}", std::process::id())),
    };
    let entries: Vec<(PathBuf, Option<i64>)> = paths.iter().cloned().map(|p| (p, None)).collect();
    let options = copy::CopyOptions { dest_root, pair_raw };
    match copy::build_copy_plan(&entries, root, &options) {
        Ok(plan) => CopyPreviewCounts {
            files: plan.items.len(),
            bytes: plan.total_bytes,
            conflicts: plan.conflicts,
            skipped_same: plan.skipped_same,
        },
        Err(_) => CopyPreviewCounts::default(),
    }
}

/// 计算「保存到电脑」预览的完整状态指纹（纯内存滚动哈希，零 I/O）。
///
/// 覆盖：扫描世代、当前目录、目标目录、复制范围、配对开关，以及对应口径的索引列表
/// （`Selected` 仅看 `selected_indices`，`VisibleRange` 仅看 `display_order`）。
pub fn copy_preview_state_fingerprint(state: &AppState) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    fn mix(hash: &mut u64, v: u64) {
        *hash ^= v;
        *hash = hash.wrapping_mul(FNV_PRIME);
    }
    fn mix_bytes(hash: &mut u64, bytes: &[u8]) {
        mix(hash, bytes.len() as u64);
        for &b in bytes {
            mix(hash, b as u64);
        }
    }
    let mut hash = FNV_OFFSET;
    mix(&mut hash, state.scan_generation);
    mix(
        &mut hash,
        match state.copy.scope {
            CopyScope::Selected => 1,
            CopyScope::VisibleRange => 2,
        },
    );
    mix(&mut hash, u64::from(state.copy.pair_raw));
    if let Some(dir) = &state.current_dir {
        mix_bytes(&mut hash, dir.as_os_str().as_encoded_bytes());
    } else {
        mix(&mut hash, 0);
    }
    if let Some(dest) = &state.copy.dest_dir {
        mix_bytes(&mut hash, dest.as_os_str().as_encoded_bytes());
    } else {
        mix(&mut hash, 0);
    }
    let indices = match state.copy.scope {
        CopyScope::Selected => state.selected_indices.as_slice(),
        CopyScope::VisibleRange => state.display_order.as_slice(),
    };
    mix(&mut hash, indices.len() as u64);
    for &i in indices {
        mix(&mut hash, i as u64);
    }
    hash
}

/// 同步刷新「保存到电脑」预览（仅保留给非 UI 同步调用与单测；UI 路径统一走 `schedule_copy_preview_refresh`）。
pub fn refresh_copy_preview(state: &mut AppState) {
    let fp = copy_preview_state_fingerprint(state);
    let paths = copy_source_paths(state);
    let root = state.current_dir.clone();
    let pair_raw = state.copy.pair_raw;
    let dest = state.copy.dest_dir.clone();
    let counts = match root {
        Some(root) => copy_preview_counts(&paths, &root, dest.as_deref(), pair_raw),
        None => CopyPreviewCounts::default(),
    };
    state.copy.preview_files = counts.files;
    state.copy.preview_bytes = counts.bytes;
    state.copy.preview_conflicts = counts.conflicts;
    state.copy.preview_skipped_same = counts.skipped_same;
    state.copy.preview_fingerprint = Some(fp);
}

/// 后台异步刷新「保存到电脑」预览：主线程零磁盘 stat，自带指纹去重与世代守卫防过期覆写。
pub fn schedule_copy_preview_refresh(
    state_entity: Entity<AppState>,
    force: bool,
    cx: &mut App,
) {
    let job = state_entity.update(cx, |state, cx| {
        let fp = copy_preview_state_fingerprint(state);
        if !force && state.copy.preview_fingerprint == Some(fp) {
            return None;
        }
        state.copy.preview_fingerprint = Some(fp);
        state.copy.preview_generation = state.copy.preview_generation.wrapping_add(1);
        let generation = state.copy.preview_generation;
        let paths = copy_source_paths(state);
        let root = state.current_dir.clone();
        if paths.is_empty() || root.is_none() {
            state.copy.preview_files = 0;
            state.copy.preview_bytes = 0;
            state.copy.preview_conflicts = 0;
            state.copy.preview_skipped_same = 0;
            cx.notify();
            return None;
        }
        Some((
            generation,
            paths,
            root.unwrap(),
            state.copy.dest_dir.clone(),
            state.copy.pair_raw,
        ))
    });

    let Some((generation, paths, root, dest, pair_raw)) = job else {
        return;
    };

    cx.spawn(async move |async_cx| {
        let counts = async_cx
            .background_executor()
            .spawn(async move { copy_preview_counts(&paths, &root, dest.as_deref(), pair_raw) })
            .await;
        let _ = async_cx.update(|cx| {
            state_entity.update(cx, |state, cx| {
                if state.copy.preview_generation != generation {
                    return;
                }
                state.copy.preview_files = counts.files;
                state.copy.preview_bytes = counts.bytes;
                state.copy.preview_conflicts = counts.conflicts;
                state.copy.preview_skipped_same = counts.skipped_same;
                cx.notify();
            });
        });
    })
    .detach();
}

/// 切换复制范围口径（Selected / VisibleRange）：标记预览过期，由调用方异步刷新。
pub fn set_copy_scope(state: &mut AppState, scope: CopyScope) {
    if state.copy.scope == scope {
        return;
    }
    state.copy.scope = scope;
    state.copy.preview_fingerprint = None;
}

/// 切换「配对 RAW」：标记预览过期，由调用方异步刷新。
pub fn set_copy_pair_raw(state: &mut AppState, on: bool) {
    if state.copy.pair_raw == on {
        return;
    }
    state.copy.pair_raw = on;
    state.copy.preview_fingerprint = None;
}

/// 设定复制目标文件夹：写进草稿并同步 AppConfig.copy_dir 后落盘，标记预览过期。
pub fn set_copy_dest(state: &mut AppState, dir: PathBuf) {
    state.app_config.copy_dir = Some(dir.to_string_lossy().to_string());
    state.copy.dest_dir = Some(dir);
    state.save_config();
    state.copy.preview_fingerprint = None;
}

/// 刷新可移动设备列表（来源导航展示用）。
pub fn refresh_removable_drives(state_entity: Entity<AppState>, cx: &mut App) {
    let drives = photo_engine::removable::detect_removable_drives();
    state_entity.update(cx, |state, cx| {
        state.removable_drives = drives;
        cx.notify();
    });
}

/// 把某个可移动设备作为扫描来源打开（来源导航的「浏览此设备」）。
pub fn open_removable_source(state_entity: Entity<AppState>, drive: PathBuf, cx: &mut App) {
    let recursive = state_entity.read(cx).app_config.include_subdirectories;
    start_scan(state_entity, drive, recursive, cx);
}

/// 开始「保存到电脑」：后台线程 build_copy_plan + execute_copy_plan，前台按节拍收进度。
pub fn start_copy(state_entity: Entity<AppState>, cx: &mut App) {
    const TICK_MS: u64 = 250;

    let Some((root, paths, pair_raw, dest, cancel)) = state_entity.update(cx, |state, cx| {
        if state.is_copying {
            state.set_status_message("复制正在进行中…");
            cx.notify();
            return None;
        }
        if let Some(err) =
            copy_dest_error(state.copy.dest_dir.as_deref(), state.current_dir.as_deref())
        {
            state.set_status_message(err);
            cx.notify();
            return None;
        }
        let Some(root) = state.current_dir.clone() else {
            state.set_status_message("请先打开一个文件夹");
            cx.notify();
            return None;
        };
        let paths = copy_source_paths(state);
        if paths.is_empty() {
            state.set_status_message("复制失败：没有可复制的照片");
            cx.notify();
            return None;
        }
        let dest = state.copy.dest_dir.clone().unwrap_or_default();
        state.copy_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        state.copy_cancel = cancel.clone();
        state.is_copying = true;
        state.copy_done = 0;
        state.copy_total = 0;
        state.copy_current.clear();
        state.copy_cancelled = false;
        state.copy_results.clear();
        state.app_config.copy_dir = Some(dest.to_string_lossy().to_string());
        state.save_config();
        cx.notify();
        Some((root, paths, state.copy.pair_raw, dest, cancel))
    }) else {
        return;
    };

    let (tx, rx) = std::sync::mpsc::channel::<CopyMessage>();
    let cancel_flag = cancel.clone();
    let root_for_thread = root.clone();
    std::thread::spawn(move || {
        let entries: Vec<(PathBuf, Option<i64>)> = paths.into_iter().map(|p| (p, None)).collect();
        let options = copy::CopyOptions {
            dest_root: dest,
            pair_raw,
        };
        let plan = match copy::build_copy_plan(&entries, &root_for_thread, &options) {
            Ok(plan) => plan,
            Err(e) => {
                let _ = tx.send(CopyMessage::Finished(CopyFinished {
                    copied: 0,
                    skipped: 0,
                    failed: 0,
                    cancelled: false,
                    results: Vec::new(),
                    error: Some(e.to_string()),
                }));
                return;
            }
        };
        let _ = tx.send(CopyMessage::Planned {
            total: plan.items.len() as u32,
        });
        let report = copy::execute_copy_plan(&plan, &cancel_flag, |progress| {
            if tx
                .send(CopyMessage::Progress {
                    done: progress.done as u32,
                    current: progress.current.clone(),
                })
                .is_err()
            {
                cancel_flag.store(true, Ordering::Relaxed);
            }
        });
        let results = copy_results_from_report(&plan, &report);
        let _ = tx.send(CopyMessage::Finished(CopyFinished {
            copied: report.copied.len(),
            skipped: report.skipped.len(),
            failed: report.failed.len(),
            cancelled: report.cancelled,
            results,
            error: None,
        }));
    });

    cx.spawn(async move |async_cx: &mut gpui_kit::AsyncApp| {
        loop {
            async_cx
                .background_executor()
                .timer(Duration::from_millis(TICK_MS))
                .await;

            let keep_running = async_cx.update(|cx| {
                state_entity.update(cx, |state, cx| {
                    if !Arc::ptr_eq(&state.copy_cancel, &cancel) {
                        return false;
                    }

                    let mut applied = false;
                    let mut finished: Option<CopyFinished> = None;
                    while let Ok(msg) = rx.try_recv() {
                        match msg {
                            CopyMessage::Planned { total } => state.copy_total = total,
                            CopyMessage::Progress { done, current } => {
                                state.copy_done = done;
                                state.copy_current = current;
                                applied = true;
                            }
                            CopyMessage::Finished(done) => finished = Some(done),
                        }
                    }

                    if let Some(done) = finished {
                        state.is_copying = false;
                        state.copy_cancelled = done.cancelled;
                        state.copy_results = done.results;
                        match done.error {
                            Some(err) => state.set_status_message(format!("复制失败：{err}")),
                            None => state.set_status_message(copy_summary(
                                done.copied,
                                done.skipped,
                                done.failed,
                                done.cancelled,
                            )),
                        }
                        cx.notify();
                        return false;
                    }

                    if applied {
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

/// 取消正在进行的复制：置取消位即可。
pub fn cancel_copy(state_entity: Entity<AppState>, cx: &mut App) {
    state_entity.update(cx, |state, cx| {
        if state.is_copying {
            state.copy_cancel.store(true, Ordering::Relaxed);
            state.set_status_message("正在取消复制（已复制的文件保留）…");
        } else {
            state.set_status_message("当前没有正在进行的复制");
        }
        cx.notify();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use photo_domain::ImageFormat;
    use photo_engine::copy::{CopyItem, CopyItemKind, CopyPlan, CopyReport};

    fn meta_for(path: &str, index: usize) -> CaptureMeta {
        let capture = photo_domain::Capture {
            base_name: "img".to_string(),
            source_files: vec![photo_domain::SourceFile {
                path: PathBuf::from(path),
                format: ImageFormat::Jpeg,
                file_size: Some(10),
            }],
            primary_index: 0,
        };
        CaptureMeta::from_capture(&capture, index)
    }

    #[test]
    fn test_copy_source_paths_selected_vs_visible() {
        let root = PathBuf::from("/tmp/pt-copy-root");
        let items = vec![
            meta_for("/tmp/pt-copy-root/a.jpg", 0),
            meta_for("/tmp/pt-copy-root/sub/b.jpg", 1),
            meta_for("/tmp/pt-other/c.jpg", 2),
        ];

        let selected = copy_source_paths_from(&[0, 2], &items, Some(&root));
        assert_eq!(
            selected,
            vec![PathBuf::from("/tmp/pt-copy-root/a.jpg")],
            "Selected 只保留 current_dir 下的项"
        );

        let visible = copy_source_paths_from(&[1, 2], &items, Some(&root));
        assert_eq!(
            visible,
            vec![PathBuf::from("/tmp/pt-copy-root/sub/b.jpg")],
            "VisibleRange 保留子目录里的照片，剔除目录外的项"
        );

        let deduped = copy_source_paths_from(&[0, 0], &items, Some(&root));
        assert_eq!(deduped.len(), 1, "同一路径只保留一次");

        assert!(copy_source_paths_from(&[0, 1], &items, None).is_empty());
    }

    #[test]
    fn test_copy_dest_error_rejects_empty_self_and_nested() {
        let current = Path::new("/tmp/pt-copy-root");

        assert!(copy_dest_error(None, Some(current)).is_some(), "None 应报错");
        assert!(
            copy_dest_error(Some(Path::new("")), Some(current)).is_some(),
            "空路径应报错"
        );
        assert!(
            copy_dest_error(Some(current), Some(current)).is_some(),
            "等于 current_dir 应报错"
        );
        let nested = current.join("keep");
        assert!(
            copy_dest_error(Some(&nested), Some(current)).is_some(),
            "内部子目录应报错"
        );
        assert!(
            copy_dest_error(Some(Path::new("/tmp/pt-copy-dest")), Some(current)).is_none(),
            "外部目录应放行"
        );
        assert!(
            copy_dest_error(Some(Path::new("/tmp/pt-copy-root2")), Some(current)).is_none(),
            "仅同名前缀不构成内部目录"
        );
        assert!(copy_dest_error(Some(Path::new("/tmp/x")), None).is_none());
    }

    #[test]
    fn test_refresh_copy_preview_counts() {
        let base = std::env::temp_dir().join(format!("ftpt-copy-preview-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let photos = base.join("photos");
        std::fs::create_dir_all(&photos).expect("建照片目录");

        let jpg_a = photos.join("a.jpg");
        let jpg_b = photos.join("b.jpg");
        let raw_a = photos.join("a.NEF");
        std::fs::write(&jpg_a, b"jpeg-a").expect("写 a.jpg");
        std::fs::write(&jpg_b, b"jpeg-bb").expect("写 b.jpg");
        std::fs::write(&raw_a, b"raw-a-1234").expect("写 a.NEF");

        let paths = vec![jpg_a.clone(), jpg_b.clone()];
        let paired = copy_preview_counts(&paths, &photos, None, true);
        assert_eq!(
            (paired.files, paired.bytes, paired.conflicts, paired.skipped_same),
            (3, 23, 0, 0),
            "配对 RAW 时应有 3 个文件、23 字节，无目标则无冲突"
        );
        let plain = copy_preview_counts(&paths, &photos, None, false);
        assert_eq!(
            (plain.files, plain.bytes),
            (2, 13),
            "不配对时应只有 2 个文件"
        );
        assert_eq!(
            copy_preview_counts(&[], &photos, None, true),
            CopyPreviewCounts::default()
        );

        let dest = base.join("dest");
        std::fs::create_dir_all(&dest).expect("建目标目录");
        std::fs::write(dest.join("a.jpg"), b"jpeg-a").expect("写同名同内容");
        std::fs::write(dest.join("b.jpg"), b"different-content-longer").expect("写同名不同内容");
        let counted = copy_preview_counts(&paths, &photos, Some(&dest), false);
        assert_eq!(
            (counted.files, counted.conflicts, counted.skipped_same),
            (2, 1, 1),
            "a.jpg 同名同内容 → 跳过；b.jpg 同名不同内容 → 冲突另存"
        );
        assert_eq!(
            counted.conflicts + counted.skipped_same,
            1 + 1,
            "同名总数 = 两者之和（互斥）"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_copy_cancel_flag_semantics() {
        let flag = AtomicBool::new(false);
        assert!(!flag.load(Ordering::Relaxed));
        flag.store(true, Ordering::Relaxed);
        assert!(flag.load(Ordering::Relaxed), "置位后应读到 true");

        let cancelled = copy_summary(1, 0, 0, true);
        assert!(cancelled.contains("已取消"), "{cancelled}");
        assert!(cancelled.contains("成功 1"), "{cancelled}");
        assert!(cancelled.contains("保留"), "{cancelled}");

        assert_eq!(
            copy_summary(2, 1, 0, false),
            "复制完成：成功 2，跳过 1，失败 0"
        );
        assert_eq!(
            copy_summary(1, 1, 1, false),
            "复制完成：成功 1，跳过 1，失败 1"
        );
    }

    #[test]
    fn test_copy_results_from_report_maps_rename_skip_and_failure() {
        let plan = CopyPlan {
            items: vec![
                CopyItem {
                    source: PathBuf::from("/src/a.jpg"),
                    relative: PathBuf::from("a.jpg"),
                    kind: CopyItemKind::Primary,
                    size: 4,
                },
                CopyItem {
                    source: PathBuf::from("/src/a.NEF"),
                    relative: PathBuf::from("a.NEF"),
                    kind: CopyItemKind::RawPair,
                    size: 6,
                },
                CopyItem {
                    source: PathBuf::from("/src/b.jpg"),
                    relative: PathBuf::from("b.jpg"),
                    kind: CopyItemKind::Primary,
                    size: 5,
                },
            ],
            total_bytes: 15,
            conflicts: 1,
            skipped_same: 1,
            dest_root: PathBuf::from("/out"),
        };

        let mut report = CopyReport::default();
        report.copied.push(PathBuf::from("/out/a_1.jpg"));
        report
            .failed
            .push((PathBuf::from("/out/a.NEF"), "磁盘已满".to_string()));
        report.skipped.push(PathBuf::from("/out/b.jpg"));

        let results = copy_results_from_report(&plan, &report);
        assert_eq!(results.len(), 3, "三个条目各有结果");
        assert_eq!(
            results[0],
            (
                "a.jpg".to_string(),
                CopyOutcome::Copied("/out/a_1.jpg".to_string())
            ),
            "改名后的目标要能对回 a.jpg，且算 Copied"
        );
        assert_eq!(
            results[1],
            (
                "a.NEF".to_string(),
                CopyOutcome::Failed("磁盘已满".to_string())
            )
        );
        assert_eq!(
            results[2],
            (
                "b.jpg".to_string(),
                CopyOutcome::Skipped("/out/b.jpg".to_string())
            ),
            "内容相同 → Skipped（不再混进 Copied）"
        );
        assert_eq!(copy_outcome_counts(&results), (1, 1, 1));
        assert_eq!(
            (copy_outcome_counts(&results).0, copy_outcome_counts(&results).1),
            (report.copied.len(), report.skipped.len())
        );
    }
}
