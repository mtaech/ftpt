//! 批量导出（烘焙调整参数 → JPEG）与 eBird CSV 导出。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::{App, Context, Entity, Window};
use photo_domain::{AdjustParams, SourceFile};

use crate::image::source_file_of;

use super::super::app_state::AppState;
use super::preview::load_adjustments;

/// 一个导出作业：源文件 + 已解析的调整参数 + 已排定的输出路径。
struct ExportJob {
    filename: String,
    source: SourceFile,
    params: AdjustParams,
    output: PathBuf,
}

/// 导出结果（后台 worker → 前台）。
enum ExportOutcome {
    Done {
        filename: String,
        result: Result<String, String>,
    },
    Finished,
}

fn export_summary(done: usize, total: usize, failed: usize) -> String {
    if done < total {
        format!("导出已取消：完成 {done}/{total}（失败 {failed}）")
    } else if failed > 0 {
        format!(
            "导出完成：成功 {} 张，失败 {failed} 张（详见导出面板）",
            done - failed
        )
    } else {
        format!("导出完成：{done} 张")
    }
}

/// 批量导出（§9.10 / §10.6）：把当前目标集按草稿参数导出为 JPEG。
pub fn start_export(state_entity: Entity<AppState>, cx: &mut App) {
    const TICK_MS: u64 = 250;

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_flag = cancel.clone();
    let draft = state_entity.read(cx).export.clone().clamped();

    let jobs: Option<Vec<ExportJob>> = state_entity.update(cx, |state, cx| {
        // 已有在途导出时直接返回 None，绝不碰 state.is_exporting。
        if state.is_exporting {
            return None;
        }
        state.export = draft.clone();
        if !draft.is_ready() {
            state.set_status_message("导出失败：未选择目标目录");
            cx.notify();
            return None;
        }
        let dest = PathBuf::from(draft.dest_dir.trim());
        if let Err(e) = std::fs::create_dir_all(&dest) {
            state.set_status_message(format!(
                "导出失败：无法创建目标目录 {}（{e}）",
                dest.display()
            ));
            cx.notify();
            return None;
        }

        let targets =
            crate::model::export::export_targets(&state.selected_indices, &state.display_order);
        if targets.is_empty() {
            state.set_status_message("导出失败：没有可导出的照片");
            cx.notify();
            return None;
        }

        let mut used = std::collections::HashSet::new();
        let mut jobs: Vec<ExportJob> = Vec::with_capacity(targets.len());
        for (n, idx) in targets.iter().enumerate() {
            let Some(meta) = state.items.get(*idx) else {
                continue;
            };
            let Some(source) = source_file_of(meta) else {
                continue;
            };
            let ctx = photo_engine::template::NameTemplateContext {
                name: meta.base_name.clone(),
                species: meta.taxon_name.clone(),
                date: meta.date_taken.clone(),
                camera: meta.camera_model.clone(),
                seq: (n + 1) as u32,
            };
            let base = photo_engine::template::render_name_template(&draft.template, &ctx);
            let output = crate::model::export::unique_output_path(&dest, &base, "jpg", &mut used);
            jobs.push(ExportJob {
                filename: meta.display_name(),
                source,
                params: load_adjustments(state, &meta.primary_path),
                output,
            });
        }

        if jobs.is_empty() {
            state.set_status_message("导出失败：没有可导出的照片");
            cx.notify();
            return None;
        }

        state.is_exporting = true;
        state.export_cancel = cancel.clone();
        state.export_done = 0;
        state.export_total = jobs.len() as u32;
        state.export_current.clear();
        state.export_results.clear();
        state.app_config.export_dir = Some(draft.dest_dir.trim().to_string());
        state.save_config();
        cx.notify();
        Some(jobs)
    });

    let Some(jobs) = jobs else {
        return;
    };

    let (tx, rx) = std::sync::mpsc::channel::<ExportOutcome>();

    cx.spawn(async move |async_cx: &mut gpui_kit::AsyncApp| {
        async_cx
            .background_executor()
            .spawn(async move {
                for job in jobs {
                    if cancel_flag.load(Ordering::Relaxed) {
                        break;
                    }
                    let result = photo_engine::convert::export_with_preset(
                        &job.source,
                        &job.params,
                        draft.long_edge,
                        draft.quality,
                        &job.output,
                    )
                    .map(|p| p.to_string_lossy().to_string())
                    .map_err(|e| e.to_string());

                    if tx
                        .send(ExportOutcome::Done {
                            filename: job.filename,
                            result,
                        })
                        .is_err()
                    {
                        return;
                    }
                }
                let _ = tx.send(ExportOutcome::Finished);
            })
            .detach();

        loop {
            async_cx
                .background_executor()
                .timer(Duration::from_millis(TICK_MS))
                .await;

            let keep_running = async_cx.update(|cx| {
                state_entity.update(cx, |state, cx| {
                    if !Arc::ptr_eq(&state.export_cancel, &cancel) {
                        return false;
                    }

                    let mut applied = 0usize;
                    let mut finished = false;

                    while let Ok(outcome) = rx.try_recv() {
                        match outcome {
                            ExportOutcome::Done { filename, result } => {
                                state.export_done += 1;
                                state.export_current = filename.clone();
                                state.export_results.push((filename, result));
                                applied += 1;
                            }
                            ExportOutcome::Finished => finished = true,
                        }
                    }

                    if finished || !state.is_exporting {
                        let done = state.export_done as usize;
                        let total = state.export_total as usize;
                        let failed = state
                            .export_results
                            .iter()
                            .filter(|(_, r)| r.is_err())
                            .count();
                        state.is_exporting = false;
                        state.set_status_message(export_summary(done, total, failed));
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

/// 导出当前目录的观鸟（eBird）记录 CSV（手册 §10.6 统计页「导出记录 → CSV」）。
pub fn start_ebird_export(state_entity: Entity<AppState>, cx: &mut App) {
    let prepared: Option<(PathBuf, PathBuf)> = state_entity.update(cx, |state, cx| {
        if state.is_ebird_exporting {
            return None;
        }
        let Some(dir) = state.current_dir.clone() else {
            state.set_status_message("导出失败：未打开目录");
            cx.notify();
            return None;
        };
        if crate::model::ebird::ebird_candidates(&state.items) == 0 {
            state.set_status_message("没有可导出的物种记录（需要已识别且带物种结论的照片）");
            cx.notify();
            return None;
        }
        let base = state
            .app_config
            .export_dir
            .clone()
            .map(PathBuf::from)
            .unwrap_or_else(|| dir.join("exports"));
        let stamp = chrono::Local::now().format("%Y%m%d").to_string();
        let mut used = std::collections::HashSet::new();
        let dest = crate::model::export::unique_output_path(
            &base,
            &format!("ebird_{stamp}"),
            "csv",
            &mut used,
        );
        state.is_ebird_exporting = true;
        cx.notify();
        Some((dir, dest))
    });

    // 重入或前置校验失败时均直接返回，绝不清掉在途任务的 is_ebird_exporting 标志。
    let Some((dir, dest)) = prepared else {
        return;
    };

    cx.spawn(async move |async_cx: &mut gpui_kit::AsyncApp| {
        let outcome = async_cx
            .background_executor()
            .spawn(async move {
                match photo_engine::export_ebird::build_rows(&dir) {
                    Ok(rows) if rows.is_empty() => Err("汇总后没有可导出的观鸟记录".to_string()),
                    Ok(rows) => match photo_engine::export_ebird::write_csv(&rows, &dest) {
                        Ok(()) => Ok((rows.len(), dest)),
                        Err(e) => Err(format!("写 CSV 失败：{e}")),
                    },
                    Err(e) => Err(format!("汇总观鸟记录失败：{e}")),
                }
            })
            .await;

        let _ = async_cx.update(|cx| {
            state_entity.update(cx, |state, cx| {
                state.is_ebird_exporting = false;
                match outcome {
                    Ok((count, path)) => state.set_status_message(format!(
                        "已导出观鸟记录 {count} 条 → {}",
                        path.display()
                    )),
                    Err(msg) => state.set_status_message(format!("导出失败：{msg}")),
                }
                cx.notify();
            });
        });
    })
    .detach();
}

/// 选择导出目标目录（系统目录对话框）→ 回填草稿与输入框。
pub fn pick_export_dest(window: &mut Window, cx: &mut Context<AppState>) {
    super::super::folder_picker::pick_folder_async(window, cx, |entity, window, cx, path| {
        let text = path.to_string_lossy().to_string();
        entity.update(cx, |state, cx| {
            state.export.dest_dir = text.clone();
            if let Some(input) = state.export_dest_input.clone() {
                input.update(cx, |input_state, cx| {
                    input_state.set_value(text.clone(), window, cx);
                });
            }
            cx.notify();
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_export_summary_branches() {
        assert_eq!(export_summary(2, 5, 1), "导出已取消：完成 2/5（失败 1）");
        assert_eq!(
            export_summary(5, 5, 2),
            "导出完成：成功 3 张，失败 2 张（详见导出面板）"
        );
        assert_eq!(export_summary(5, 5, 0), "导出完成：5 张");
    }
}
