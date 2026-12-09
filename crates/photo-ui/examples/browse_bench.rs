//! 浏览性能基线：真实 GPUI 窗口、冷/热目录扫描、首张缩略图、连续预览与调度间隔。
//! 用法：xvfb-run -a cargo run -p photo-ui --example browse_bench -- <数量> <报告.json> [真实素材目录]
//! 所有素材复制到唯一临时目录；不修改输入目录、用户配置或全局索引。
//! 默认生成重复纹理 JPEG，只能评估目录规模与调度，不能代替真实 RAW 评测。

use gpui_kit::{AppContext as _, Bounds, WindowBounds, WindowOptions, point, px, size};
use photo_domain::FilterCriteria;
use photo_ui::image::source_file_of;
use photo_ui::state::{AppState, ViewMode, engine_ops};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn prepare(root: &Path, count: usize, source: Option<&Path>) -> Result<(), String> {
    let photos = root.join("photos");
    std::fs::create_dir_all(&photos).map_err(|e| e.to_string())?;
    if let Some(source) = source {
        let captures = photo_engine::scanner::scan_directory_recursive(
            source,
            &FilterCriteria::default(),
            None,
        )
        .map_err(|e| e.to_string())?;
        let files: Vec<_> = captures
            .iter()
            .flat_map(|c| c.source_files.iter())
            .filter(|s| !s.format.is_other())
            .collect();
        if files.len() < count {
            return Err(format!(
                "素材只有 {} 张，要求 {count} 张；不重复复制来冒充真实样本",
                files.len()
            ));
        }
        for (i, file) in files.into_iter().take(count).enumerate() {
            let folder = if i % 5 == 0 {
                photos.join("sub")
            } else {
                photos.clone()
            };
            std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
            let extension = file.path.extension().unwrap_or_default().to_string_lossy();
            std::fs::copy(&file.path, folder.join(format!("photo_{i:05}.{extension}")))
                .map_err(|e| e.to_string())?;
        }
    } else {
        let template = root.join("template.jpg");
        image::RgbImage::from_fn(1600, 1067, |x, y| {
            image::Rgb([
                ((x * 17 + y * 7) % 256) as u8,
                ((x / 8 + y / 8) % 256) as u8,
                ((x ^ y) % 256) as u8,
            ])
        })
        .save(&template)
        .map_err(|e| e.to_string())?;
        for i in 0..count {
            let folder = if i % 5 == 0 {
                photos.join("sub")
            } else {
                photos.clone()
            };
            std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
            std::fs::copy(&template, folder.join(format!("photo_{i:05}.jpg")))
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Linux 的进程 RSS / 历史峰值；其他平台明确输出 null，不伪造跨平台数据。
fn memory_kib(field: &str) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        status.lines().find_map(|line| {
            line.strip_prefix(field)?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = field;
        None
    }
}

#[derive(Default)]
struct Heartbeat {
    last: Option<Instant>,
    max_ms: f64,
}
impl Heartbeat {
    async fn tick(&mut self, cx: &mut gpui_kit::AsyncApp) {
        cx.background_executor()
            .timer(Duration::from_millis(10))
            .await;
        let now = Instant::now();
        if let Some(last) = self.last {
            self.max_ms = self
                .max_ms
                .max(now.duration_since(last).as_secs_f64() * 1000.);
        }
        self.last = Some(now);
    }
}

fn percentile(values: &[f64], fraction: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    Some(
        sorted[((sorted.len() as f64 * fraction).ceil() as usize)
            .saturating_sub(1)
            .min(sorted.len() - 1)],
    )
}

fn main() {
    photo_ui::app::prepare_headless_smoke();
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let count = args
        .first()
        .and_then(|s| s.to_str())
        .and_then(|s| s.parse::<usize>().ok());
    let Some(count) = count.filter(|n| (1..=10_000).contains(n)) else {
        eprintln!("用法：browse_bench <1..10000> <报告.json> [真实素材目录]");
        std::process::exit(2);
    };
    if !(2..=3).contains(&args.len()) {
        eprintln!("请指定报告路径及可选素材目录");
        std::process::exit(2);
    }
    let output = PathBuf::from(&args[1]);
    // 不静默覆盖已有报告，保证前后对照不会丢失。
    if output.exists() {
        eprintln!("报告已存在：{}", output.display());
        std::process::exit(2);
    }
    let source = args.get(2).map(PathBuf::from);
    let root = std::env::temp_dir().join(format!(
        "pt_browse_bench_{}_{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    if let Err(error) = prepare(&root, count, source.as_deref()) {
        eprintln!("准备素材失败：{error}");
        std::process::exit(2);
    }
    unsafe {
        std::env::set_var("PHOTO_CONFIG_DIR", root.join("config"));
        // AppState::build 会先打开全局索引，必须在构造前隔离数据根，而不是事后设 None。
        std::env::set_var("PHOTO_DATA_DIR", root.join("isolated-data-root"));
    }
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
        gpui_kit::component::init(cx);
        photo_ui::theme::apply(None, false, None, None, cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(1280.), px(800.)),
            })),
            ..Default::default()
        };
        let open_task = cx.open_window(options, move |window, cx| {
            let state = cx.new(|cx| AppState::build(window, cx));
            state.update(cx, |s, _| s.global_db = None);
            let task = state.clone();
            cx.spawn(async move |cx: &mut gpui_kit::AsyncApp| {
                let mut heartbeat = Heartbeat::default();
                let initial_rss = memory_kib("VmRSS:");
                let mut scans = Vec::new();
                let mut errors = Vec::new();
                let mut cold = Vec::new();
                let mut warm = Vec::new();
                let mut first_pass = Vec::new();
                for pass in 0..2 {
                    let cold_start = cold.len();
                    let warm_start = warm.len();
                    let started = Instant::now();
                    heartbeat.last = Some(started);
                    cx.update(|cx| engine_ops::start_scan(task.clone(), root.join("photos"), true, cx));
                    loop {
                        heartbeat.tick(cx).await;
                        if cx.update(|cx| !task.read(cx).is_scanning) { break; }
                        if started.elapsed() > Duration::from_secs(180) { errors.push("扫描超时".to_string()); break; }
                    }
                    let ready_ms = started.elapsed().as_secs_f64() * 1000.;
                    let actual = cx.update(|cx| task.read(cx).items.len());
                    if actual != count { errors.push(format!("扫描数量 {actual}，期望 {count}")); }
                    let thumb_started = Instant::now();
                    let mut first_thumb = false;
                    while thumb_started.elapsed() < Duration::from_secs(30) {
                        first_thumb = cx.update(|cx| {
                            let s = task.read(cx);
                            s.display_order.first().and_then(|i| s.items.get(*i)).and_then(source_file_of)
                                .and_then(|source| s.image_manager.get_cached_thumb_path(&source, photo_ui::image::THUMB_SIZE_GRID)).is_some()
                        });
                        if first_thumb { break; }
                        heartbeat.tick(cx).await;
                    }
                    if !first_thumb { errors.push("首张缩略图超时".to_string()); }
                    scans.push(json!({"pass":pass, "scan_ready_ms":ready_ms, "first_thumb_disk_ready_ms":started.elapsed().as_secs_f64()*1000., "items":actual}));
                    // 只测前 12 张，第二遍往返覆盖八张母版缓存边界；每张都等真实预览槽位更新。
                    for round in 0..2 {
                        for position in 0..actual.min(12) {
                            let requested = cx.update(|cx| task.update(cx, |s, cx| {
                                s.view_mode = ViewMode::Preview;
                                let position = if round == 0 { position } else { actual.min(12) - 1 - position };
                                let Some(&idx) = s.display_order.get(position) else { return None; };
                                s.select_single(idx);
                                cx.notify();
                                Some(s.items[idx].primary_path.clone())
                            }));
                            let Some(requested) = requested else { continue; };
                            let began = Instant::now();
                            loop {
                                heartbeat.tick(cx).await;
                                let loaded = cx.update(|cx| task.read(cx).preview_image.as_ref().is_some_and(|(p, _)| p == &requested));
                                if loaded {
                                    let ms = began.elapsed().as_secs_f64()*1000.;
                                    if round == 0 { cold.push(ms); } else { warm.push(ms); }
                                    break;
                                }
                                if began.elapsed() > Duration::from_secs(30) { errors.push(format!("预览超时：{requested}")); break; }
                            }
                        }
                    }
                    let scan = scans.last_mut().expect("本轮已有扫描记录");
                    scan["preview_first_round_ms"] = json!(&cold[cold_start..]);
                    scan["preview_first_round_p95_ms"] = json!(percentile(&cold[cold_start..], 0.95));
                    scan["preview_revisit_ms"] = json!(&warm[warm_start..]);
                    scan["preview_revisit_p95_ms"] = json!(percentile(&warm[warm_start..], 0.95));
                    if pass == 0 { first_pass.extend_from_slice(&cold[cold_start..]); }
                    cx.update(|cx| task.update(cx, |s, cx| { s.view_mode = ViewMode::Grid; cx.notify(); }));
                }
                let report = json!({
                    "schema_version":3, "synthetic":source.is_none(), "source":source,
                    "initial_rss_kib":initial_rss, "final_rss_kib":memory_kib("VmRSS:"), "peak_rss_kib":memory_kib("VmHWM:"),
                    "count":count, "fixture_dir":root, "window":"1280x800", "debug_assertions":cfg!(debug_assertions),
                    "scans":scans, "preview_first_visit_ms":first_pass, "all_pass_first_round_ms":cold, "preview_revisit_ms":warm,
                    "preview_first_visit_p50_ms":percentile(&first_pass,0.5), "preview_first_visit_p95_ms":percentile(&first_pass,0.95),
                    "preview_revisit_p50_ms":percentile(&warm,0.5), "preview_revisit_p95_ms":percentile(&warm,0.95),
                    "max_frontend_timer_interval_ms":heartbeat.max_ms, "errors":errors,
                    "notes":["首张缩略图计时只表示磁盘可用，不是像素上屏时间", "重扫时缩略图可能仅部分预热，不声称全量热缓存", "预览槽位可用不等同于 GPU 完成绘制", "素材准备不计入扫描时间；不清系统页缓存"]
                });
                let result = std::fs::OpenOptions::new().write(true).create_new(true).open(&output)
                    .and_then(|file| serde_json::to_writer_pretty(file, &report).map_err(std::io::Error::other));
                if let Err(e) = result { eprintln!("写报告失败：{e}"); std::process::exit(1); }
                println!("{}", serde_json::to_string_pretty(&report).unwrap());
                cx.update(|cx| task.update(cx, |s, _| s.scan_cancel.store(true, std::sync::atomic::Ordering::Relaxed)));
                std::process::exit(if errors.is_empty() { 0 } else { 1 });
            }).detach();
            cx.new(|cx| gpui_kit::component::Root::new(state, window, cx))
        });
        cx.spawn(async move |_: &mut gpui_kit::AsyncApp| {
            open_task.await.expect("打开窗口失败");
        })
        .detach();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_percentile_nearest_rank() {
        assert_eq!(percentile(&[], 0.95), None);
        assert_eq!(percentile(&[4., 1., 3., 2.], 0.5), Some(2.));
        assert_eq!(percentile(&[4., 1., 3., 2.], 0.95), Some(4.));
    }
}
