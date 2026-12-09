//! 无头回归冒烟：右侧边栏（信息 / 调整 / 校核 / 保存）统一设计系统与 1366×768 布局验收。
//!
//! 不依赖 ONNX 模型：使用自建合成 JPEG 与预写入 `.pt/data.db` 的 EXIF / 关键词 / 多主体识别夹具；
//! 配置目录与 `global.db` 全隔离，不污染开发配置或开发库。
//!
//! 跑法：
//!   XDG_CONFIG_HOME=/tmp/pt-right-verify/right_panel_smoke xvfb-run -a \
//!     cargo run -p photo-ui --example right_panel_smoke
//!
//! 可选环境变量：
//! - `PHOTO_SMOKE_WINDOW=1366x768`（默认 `1366x768`）
//! - `PHOTO_SMOKE_DARK=0|1`（默认 `0` 浅色；`1` 深色）
//! - `PHOTO_SMOKE_SCREENSHOT_DIR=/path/to/dir`（输出 1366×768 整窗无裁切 PNG 截图）

use std::path::Path;
use std::time::Duration;

use gpui_kit::component::dock::DockPlacement;
use gpui_kit::component::scroll::ScrollbarHandle as _;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Bounds, Entity, WindowBounds, WindowOptions, point, px, size};
use photo_config::{RIGHT_PANEL_DEFAULT_WIDTH, RIGHT_PANEL_MIN_WIDTH};
use photo_domain::{
    BBox, CameraInfo, CnLevel, ExifMetadata, FocusPoint, GpsInfo, Recognition,
    RecognitionFailureStage, RecognitionStatus, ShootingParams, SubjectRecognition, SubjectSource,
    TaxonCandidate, TaxonMatch,
};
use photo_engine::folder_db::FolderDb;
use photo_ui::actions::OpenSubjectReview;
use photo_ui::model::adjust::AdjustField;
use photo_ui::state::engine_ops::{copy_summary, set_copy_dest};
use photo_ui::state::{AppState, CopyOutcome, ViewMode, engine_ops};
use photo_ui::views::dock_panels::{DockPanelKind, activate_panel, active_right_panel};

async fn pump(cx: &mut gpui_kit::AsyncApp, ms: u64) {
    cx.background_executor()
        .timer(Duration::from_millis(ms))
        .await;
}

fn render_frame(cx: &mut gpui_kit::AsyncApp, handle: gpui_kit::AnyWindowHandle) {
    cx.update(|cx| {
        let _ = handle.update(cx, |_view, window, cx| {
            window.render_frame(cx);
        });
    });
}

fn fire(
    cx: &mut gpui_kit::AsyncApp,
    handle: gpui_kit::AnyWindowHandle,
    action: Box<dyn gpui_kit::Action>,
) {
    cx.update(|cx| {
        let _ = handle.update(cx, |_view, window, cx| {
            window.dispatch_action(action, cx);
        });
    });
}

fn click(cx: &mut gpui_kit::AsyncApp, handle: gpui_kit::AnyWindowHandle, id: &str) {
    let id = id.to_string();
    cx.update(|cx| {
        handle
            .update(cx, |_view, window, cx| {
                window.render_frame(cx);
                window.click(id, cx);
                window.render_frame(cx);
            })
            .unwrap();
    });
}

fn bounds_of(
    cx: &mut gpui_kit::AsyncApp,
    handle: gpui_kit::AnyWindowHandle,
    id: &str,
) -> Option<Bounds<gpui_kit::Pixels>> {
    let id = id.to_string();
    cx.update(|cx| {
        handle
            .update(cx, |_view, window, cx| {
                window.render_frame(cx);
                let snap = window.try_find(id)?;
                if snap.visible() {
                    Some(snap.bounds())
                } else {
                    None
                }
            })
            .ok()
            .flatten()
    })
}

fn rect_edges(b: Bounds<gpui_kit::Pixels>) -> (f32, f32, f32, f32) {
    let l = f32::from(b.origin.x);
    let t = f32::from(b.origin.y);
    let w = f32::from(b.size.width);
    let h = f32::from(b.size.height);
    (l, t, l + w, t + h)
}

fn fits_horizontally_in(
    inner: Bounds<gpui_kit::Pixels>,
    outer: Bounds<gpui_kit::Pixels>,
    tol: f32,
) -> bool {
    let (il, _, ir, _) = rect_edges(inner);
    let (ol, _, or_, _) = rect_edges(outer);
    f32::from(inner.size.width) > 0.5 && il >= ol - tol && ir <= or_ + tol
}

fn fits_inside(inner: Bounds<gpui_kit::Pixels>, outer: Bounds<gpui_kit::Pixels>, tol: f32) -> bool {
    let (il, it, ir, ib) = rect_edges(inner);
    let (ol, ot, or_, ob) = rect_edges(outer);
    f32::from(inner.size.width) > 0.5
        && f32::from(inner.size.height) > 0.5
        && il >= ol - tol
        && ir <= or_ + tol
        && it >= ot - tol
        && ib <= ob + tol
}

fn capture_screenshot(tag: &str, dark: bool) {
    let Ok(dir) = std::env::var("PHOTO_SMOKE_SCREENSHOT_DIR") else {
        return;
    };
    if dir.trim().is_empty() {
        return;
    }
    let _ = std::fs::create_dir_all(&dir);
    let theme = if dark { "dark" } else { "light" };
    let out = Path::new(&dir).join(format!("right-{theme}-{tag}.png"));
    let status = std::process::Command::new("import")
        .args(["-window", "root", out.to_string_lossy().as_ref()])
        .status();
    match status {
        Ok(s) if s.success() => println!("SCREENSHOT_SAVED: {}", out.display()),
        other => eprintln!("WARN: 截图失败 ({tag}): {other:?}"),
    }
}

fn parse_window_size() -> (f32, f32) {
    std::env::var("PHOTO_SMOKE_WINDOW")
        .ok()
        .and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))
        })
        .unwrap_or((1366.0, 768.0))
}

fn parse_dark_mode() -> bool {
    std::env::var("PHOTO_SMOKE_DARK")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

async fn scan(cx: &mut gpui_kit::AsyncApp, state: &Entity<AppState>, dir: &Path) {
    cx.update(|cx| engine_ops::start_scan(state.clone(), dir.to_path_buf(), false, cx));
    for _ in 0..200 {
        pump(cx, 25).await;
        if cx.update(|cx| !state.read(cx).is_scanning) {
            break;
        }
    }
    pump(cx, 250).await;
}

fn write_jpeg(path: &Path, w: u32, h: u32, base: (u8, u8, u8)) {
    let (r, g, b) = base;
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([
            r.saturating_add(((x / 6) % 70) as u8),
            g.saturating_add(((y / 6) % 70) as u8),
            b.saturating_add((((x + y) / 16) % 40) as u8),
        ])
    });
    img.save(path).expect("写测试 JPEG 失败");
}

fn taxon(id: Option<i64>, cn: &str, latin: &str) -> TaxonMatch {
    TaxonMatch {
        taxon_id: id,
        cn_name: cn.to_string(),
        latin_name: latin.to_string(),
        cn_level: CnLevel::Species,
        ranks: vec![],
    }
}

fn cand(class_index: u32, confidence: f32, t: TaxonMatch) -> TaxonCandidate {
    TaxonCandidate {
        class_index,
        confidence,
        taxon: Some(t),
    }
}

fn setup_fixtures(photos_dir: &Path) {
    std::fs::create_dir_all(photos_dir).expect("建素材目录失败");
    let flock = photos_dir.join("flock_multi.jpg");
    let low = photos_dir.join("low_conf.jpg");
    let norec = photos_dir.join("no_rec.jpg");

    write_jpeg(&flock, 1200, 900, (120, 155, 110));
    write_jpeg(&low, 1200, 900, (110, 130, 175));
    write_jpeg(&norec, 1200, 900, (165, 140, 105));

    let egret = taxon(Some(101), "白鹭", "Egretta garzetta");
    let mid_egret = taxon(Some(102), "中白鹭", "Ardea intermedia");
    let cattle_egret = taxon(Some(103), "牛背鹭", "Bubulcus ibis");
    let great_egret = taxon(Some(104), "大白鹭", "Ardea alba");
    let night_heron = taxon(Some(105), "夜鹭", "Nycticorax nycticorax");
    let grey_heron = taxon(Some(106), "苍鹭", "Ardea cinerea");
    let pond_heron = taxon(Some(108), "池鹭", "Ardeola bacchus");

    let s0_cands = vec![
        cand(2, 66.5, mid_egret.clone()),
        cand(3, 52.0, cattle_egret.clone()),
        cand(4, 45.0, great_egret.clone()),
    ];
    let s0 = SubjectRecognition {
        index: 0,
        bbox: BBox::new(0.06, 0.22, 0.86, 0.48),
        taxon: Some(egret.clone()),
        class_index: Some(1),
        confidence: Some(78.5),
        candidates: s0_cands.clone(),
        failure: RecognitionFailureStage::None,
        source: SubjectSource::Auto,
        verified: false,
    };
    let s1 = SubjectRecognition {
        index: 1,
        bbox: BBox::new(0.24, 0.24, 0.48, 0.50),
        taxon: Some(egret.clone()),
        class_index: Some(1),
        confidence: Some(42.0),
        candidates: vec![
            cand(5, 40.5, night_heron.clone()),
            cand(6, 38.0, grey_heron.clone()),
            cand(8, 35.0, pond_heron.clone()),
            cand(2, 31.0, mid_egret.clone()),
        ],
        failure: RecognitionFailureStage::None,
        source: SubjectSource::Auto,
        verified: false,
    };
    let s2 = SubjectRecognition {
        index: 2,
        bbox: BBox::new(0.68, 0.18, 0.94, 0.64),
        taxon: Some(grey_heron.clone()),
        class_index: Some(6),
        confidence: Some(35.0),
        candidates: vec![cand(4, 30.0, great_egret.clone())],
        failure: RecognitionFailureStage::None,
        source: SubjectSource::Auto,
        verified: false,
    };
    let flock_rec = Recognition {
        status: RecognitionStatus::Confirmed,
        taxon: s0.taxon.clone(),
        class_index: s0.class_index,
        confidence: s0.confidence,
        bbox: Some(s0.bbox),
        candidates: s0_cands,
        failure_stage: RecognitionFailureStage::None,
        recognized_at: "2026-12-05T08:00:00Z".to_string(),
        subjects: vec![s0, s1, s2],
    };

    let low_s0 = SubjectRecognition {
        index: 0,
        bbox: BBox::new(0.20, 0.20, 0.60, 0.60),
        taxon: Some(pond_heron),
        class_index: Some(8),
        confidence: Some(22.0),
        candidates: vec![cand(5, 20.5, night_heron)],
        failure: RecognitionFailureStage::None,
        source: SubjectSource::Auto,
        verified: false,
    };
    let low_rec = Recognition {
        status: RecognitionStatus::Confirmed,
        taxon: low_s0.taxon.clone(),
        class_index: low_s0.class_index,
        confidence: low_s0.confidence,
        bbox: Some(low_s0.bbox),
        candidates: low_s0.candidates.clone(),
        failure_stage: RecognitionFailureStage::None,
        recognized_at: "2026-12-05T08:01:00Z".to_string(),
        subjects: vec![low_s0],
    };

    let flock_exif = ExifMetadata {
        camera: CameraInfo {
            make: Some("SONY".to_string()),
            model: Some("ILCE-1".to_string()),
            lens: Some("FE 200-600mm F5.6-6.3 G OSS".to_string()),
        },
        shooting: ShootingParams {
            exposure_time: Some("1/2000".to_string()),
            f_number: Some("6.3".to_string()),
            iso: Some(800),
            focal_length: Some("600mm".to_string()),
            exposure_compensation: Some("+0.3".to_string()),
            white_balance: Some("Auto".to_string()),
        },
        gps: GpsInfo {
            latitude: Some((30.0, 15.0, 12.6)),
            longitude: Some((120.0, 9.0, 48.2)),
            altitude: Some(12.0),
        },
        date_time_original: Some("2026:12:05 07:32:18".to_string()),
        image_width: Some(1200),
        image_height: Some(900),
        file_size: std::fs::metadata(&flock).ok().map(|m| m.len()),
        color_space: Some("sRGB".to_string()),
        orientation: Some(1),
        focus_point: Some(FocusPoint::point(0.36, 0.37)),
    };

    let db = FolderDb::open_in_dir(photos_dir).expect("打开夹具 FolderDb 失败");
    db.upsert_recognition("flock_multi.jpg", &flock_rec)
        .expect("写入 flock_multi 识别夹具失败");
    db.upsert_recognition("low_conf.jpg", &low_rec)
        .expect("写入 low_conf 识别夹具失败");
    db.put_exif(&flock, &flock_exif)
        .expect("写入 flock_multi EXIF 失败");
    db.set_keywords(
        &flock.to_string_lossy(),
        &[
            "湿地".to_string(),
            "涉禽".to_string(),
            "群鸟".to_string(),
            "晨光".to_string(),
        ],
    )
    .expect("写入 flock_multi 关键词失败");
}

fn setup_isolated_data_root(data_root: &Path) {
    let data_dir = data_root.join("data");
    std::fs::create_dir_all(&data_dir).expect("建隔离 data 目录失败");
    let repo_catalog = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bird_catalog.db");
    let dst_catalog = data_dir.join("bird_catalog.db");
    if repo_catalog.exists() {
        let _ = std::fs::copy(&repo_catalog, &dst_catalog);
    }
}

fn find_item_idx(state: &AppState, file_name: &str) -> usize {
    state
        .items
        .iter()
        .position(|m| m.primary_path.ends_with(file_name))
        .unwrap_or_else(|| panic!("未找到夹具照片 {file_name}"))
}

fn set_right_width(
    cx: &mut gpui_kit::AsyncApp,
    handle: gpui_kit::AnyWindowHandle,
    state: &Entity<AppState>,
    width: f32,
) {
    cx.update(|cx| {
        let _ = handle.update(cx, |_view, window, cx| {
            let area = state.read(cx).dock_area.clone();
            if let Some(area) = area {
                area.update(cx, |a, cx| {
                    a.set_dock_size(DockPlacement::Right, px(width), window, cx);
                });
            }
            state.update(cx, |s, cx| {
                s.right_panel_width = width;
                cx.notify();
            });
            window.render_frame(cx);
        });
    });
}

fn activate_right(
    cx: &mut gpui_kit::AsyncApp,
    handle: gpui_kit::AnyWindowHandle,
    state: &Entity<AppState>,
    kind: DockPanelKind,
) -> bool {
    cx.update(|cx| {
        handle
            .update(cx, |_view, window, cx| {
                let ok = state
                    .read(cx)
                    .dock_area
                    .clone()
                    .is_some_and(|area| activate_panel(&area, kind, window, cx));
                window.render_frame(cx);
                ok
            })
            .unwrap_or(false)
    })
}

fn main() {
    photo_ui::app::prepare_headless_smoke();

    let (win_w, win_h) = parse_window_size();
    let dark = parse_dark_mode();

    let root = std::env::temp_dir().join(format!("pt_right_panel_smoke_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let photos_dir = root.join("photos");
    let legacy_cfg_dir = root.join("legacy_cfg");
    let clean_cfg_dir = root.join("clean_cfg");
    let data_root = root.join("data_root");
    let copy_dest = root.join("copy_dest");

    setup_fixtures(&photos_dir);
    setup_isolated_data_root(&data_root);
    std::fs::create_dir_all(&legacy_cfg_dir).expect("建旧配置目录失败");
    std::fs::create_dir_all(&clean_cfg_dir).expect("建干净配置目录失败");
    std::fs::create_dir_all(&copy_dest).expect("建复制目标目录失败");

    // ── (a-1) 旧配置 rightPanelWidth = 200 加载后自动 clamp 到 240 ──
    let legacy_toml = legacy_cfg_dir.join("config.toml");
    std::fs::write(&legacy_toml, "rightPanelWidth = 200\n").expect("写旧配置失败");
    let loaded_legacy = photo_config::load_config(&legacy_toml).expect("读旧配置失败");

    // SAFETY: 在 GPUI 启动前主线程单线程配置隔离目录
    unsafe {
        std::env::set_var("PHOTO_CONFIG_DIR", &legacy_cfg_dir);
        std::env::set_var("PHOTO_DATA_DIR", &data_root);
    }
    let legacy_state = AppState::new();
    let legacy_state_width = legacy_state.right_panel_width;
    drop(legacy_state);

    // 切换到干净配置目录供主窗口测试默认宽度 268 与默认激活页 Info
    // SAFETY: 在 GPUI 启动前主线程单线程设置
    unsafe {
        std::env::set_var("PHOTO_CONFIG_DIR", &clean_cfg_dir);
    }

    let photos_for_run = photos_dir.clone();
    let copy_dest_for_run = copy_dest.clone();
    let root_for_clean = root.clone();

    let app = gpui_kit::application().with_assets(gpui_kit::assets::AllAssets);
    app.run(move |cx| {
        gpui_kit::component::init(cx);
        photo_ui::theme::apply(None, dark, None, None, cx);
        AppState::register_keybindings(cx);

        let window_options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(win_w), px(win_h)),
            })),
            titlebar: None,
            ..Default::default()
        };

        let open_task = cx.open_window(window_options, move |window, cx| {
            let state = cx.new(|cx| AppState::build(window, cx));
            let handle = window.window_handle();
            photo_ui::app::focus_root(&state, window, cx);

            let task_state = state.clone();
            cx.spawn(async move |async_cx: &mut gpui_kit::AsyncApp| {
                let mut failures = 0usize;
                macro_rules! check {
                    ($name:expr, $cond:expr) => {
                        if $cond {
                            println!("OK: {}", $name);
                        } else {
                            eprintln!("FAIL: {}", $name);
                            failures += 1;
                        }
                    };
                }
                macro_rules! read_state {
                    ($f:expr) => {
                        async_cx.update(|cx| $f(task_state.read(cx)))
                    };
                }

                // =========================================================================
                // (a) 默认激活页 Info + 默认宽 268px + 旧配置 200px 自动 clamp 到 240px
                // =========================================================================
                check!(
                    format!(
                        "旧配置 right_panel_width=200 加载后 clamp 到 {}px（实测 {}）",
                        RIGHT_PANEL_MIN_WIDTH, loaded_legacy.right_panel_width
                    ),
                    loaded_legacy.right_panel_width == RIGHT_PANEL_MIN_WIDTH
                );
                check!(
                    format!(
                        "AppState::new 加载旧配置 200px 后夹紧为 240.0px（实测 {legacy_state_width}）"
                    ),
                    (legacy_state_width - RIGHT_PANEL_MIN_WIDTH as f32).abs() < 0.5
                );

                pump(async_cx, 250).await;
                render_frame(async_cx, handle);

                let (init_tab, init_dock_w, init_state_w) = async_cx.update(|cx| {
                    let s = task_state.read(cx);
                    let tab = s
                        .dock_area
                        .as_ref()
                        .and_then(|area| active_right_panel(area, cx));
                    let dock_w = s
                        .dock_area
                        .as_ref()
                        .and_then(|area| area.read(cx).dock_size(DockPlacement::Right))
                        .map(f32::from);
                    (tab, dock_w, s.right_panel_width)
                });
                check!(
                    format!("默认右栏激活页为 Info（实测 {init_tab:?}）"),
                    init_tab == Some(DockPanelKind::Info)
                );
                check!(
                    format!(
                        "默认右栏宽度为 {}px（dock={init_dock_w:?}, state={init_state_w}）",
                        RIGHT_PANEL_DEFAULT_WIDTH
                    ),
                    init_dock_w.is_some_and(|w| (w - RIGHT_PANEL_DEFAULT_WIDTH as f32).abs() < 0.5)
                        && (init_state_w - RIGHT_PANEL_DEFAULT_WIDTH as f32).abs() < 0.5
                );

                // 扫描合成夹具
                scan(async_cx, &task_state, &photos_for_run).await;
                let count = read_state!(|s: &AppState| s.items.len());
                check!(format!("扫描加载 3 张合成素材（实测 {count}）"), count == 3);
                if count != 3 {
                    std::process::exit(1);
                }

                // 网格态选中 flock_multi.jpg：未进预览前无直方图，不画空白灰框
                let flock_idx = read_state!(|s: &AppState| find_item_idx(s, "flock_multi.jpg"));
                let low_idx = read_state!(|s: &AppState| find_item_idx(s, "low_conf.jpg"));
                let norec_idx = read_state!(|s: &AppState| find_item_idx(s, "no_rec.jpg"));
                let flock_path = read_state!(|s: &AppState| s.items[flock_idx].primary_path.clone());
                let low_path = read_state!(|s: &AppState| s.items[low_idx].primary_path.clone());

                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.view_mode = ViewMode::Grid;
                        s.select_single(flock_idx);
                        cx.notify();
                    });
                });
                pump(async_cx, 200).await;
                render_frame(async_cx, handle);

                let hist_in_grid = read_state!(|s: &AppState| s.histogram_for(&flock_path).0.is_some());
                check!(
                    format!("网格态未进预览时无直方图数据（不画空灰框，has_hist={hist_in_grid}）"),
                    !hist_in_grid
                );

                // 进入单图预览（加载母版与直方图）
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.view_mode = ViewMode::Preview;
                        s.show_bbox = true;
                        cx.notify();
                    });
                });
                pump(async_cx, 800).await;
                render_frame(async_cx, handle);
                pump(async_cx, 200).await;

                let hist_ready = read_state!(|s: &AppState| s.histogram_for(&flock_path).0.is_some());
                check!(format!("单图预览后直方图就绪（ready={hist_ready}）"), hist_ready);

                // =========================================================================
                // (c-1) Info 面板：展开 EXIF 详情 + 关键词 + 多主体 → 超视口可滚动 + 底部元素可达
                // =========================================================================
                activate_right(async_cx, handle, &task_state, DockPanelKind::Info);
                pump(async_cx, 150).await;
                render_frame(async_cx, handle);

                let (info_vh_0, info_ch_before) = read_state!(|s: &AppState| {
                    (
                        f32::from(s.info_scroll.viewport_bounds().size.height),
                        f32::from(s.info_scroll.content_size().height),
                    )
                });
                // 先滚到底部让「详情」按钮完全进入视口再真实点击
                let pre_scroll = (info_ch_before - info_vh_0).max(0.0);
                if pre_scroll > 1.0 {
                    async_cx.update(|cx| {
                        task_state.update(cx, |s, cx| {
                            s.info_scroll.set_offset(point(px(0.), px(-pre_scroll)));
                            cx.notify();
                        });
                    });
                    pump(async_cx, 150).await;
                    render_frame(async_cx, handle);
                }

                let exif_toggle_visible = bounds_of(async_cx, handle, "info-exif-toggle").is_some();
                check!("信息面板存在拍摄参数「详情」折叠按钮", exif_toggle_visible);
                if exif_toggle_visible {
                    click(async_cx, handle, "info-exif-toggle");
                    pump(async_cx, 150).await;
                    render_frame(async_cx, handle);
                }

                let exif_expanded = read_state!(|s: &AppState| s.info_exif_expanded);
                check!("点击「详情」展开扩展 EXIF", exif_expanded);

                let (info_vh, info_ch) = read_state!(|s: &AppState| {
                    (
                        f32::from(s.info_scroll.viewport_bounds().size.height),
                        f32::from(s.info_scroll.content_size().height),
                    )
                });
                check!(
                    format!(
                        "Info 展开 EXIF 后内容高度增加且超出视口（before={info_ch_before:.1}, after={info_ch:.1}, viewport={info_vh:.1}）"
                    ),
                    info_vh > 100.0 && info_ch > info_ch_before + 40.0 && info_ch > info_vh + 10.0
                );

                // 回到顶部截取 268px Info 首屏（文件名 + 直方图 + 快速标记 + 多主体）
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.info_scroll.set_offset(point(px(0.), px(0.)));
                        cx.notify();
                    });
                });
                pump(async_cx, 150).await;
                render_frame(async_cx, handle);
                capture_screenshot("info-268px", dark);

                // 滚到底部校验偏移跨帧保留 + 底部控件进入视口并截屏（关键词 + 展开 EXIF 详情）
                let scroll_delta = (info_ch - info_vh).max(40.0);
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.info_scroll.set_offset(point(px(0.), px(-scroll_delta)));
                        cx.notify();
                    });
                });
                pump(async_cx, 200).await;
                render_frame(async_cx, handle);

                let info_off_y = read_state!(|s: &AppState| f32::from(s.info_scroll.offset().y));
                let info_panel_b = bounds_of(async_cx, handle, "info-panel");
                let info_toggle_b = bounds_of(async_cx, handle, "info-exif-toggle");
                check!(
                    format!("Info ScrollHandle 滚动偏移跨帧保留（offset_y={info_off_y:.1}）"),
                    info_off_y < -10.0
                );
                check!(
                    format!(
                        "Info 滚到底后拍摄参数区进入视口（panel={info_panel_b:?}, toggle={info_toggle_b:?}）"
                    ),
                    matches!((info_panel_b, info_toggle_b), (Some(p), Some(t)) if fits_inside(t, p, 2.0))
                );
                capture_screenshot("info-scrolled-268px", dark);

                // 复位 Info 滚位
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.info_scroll.set_offset(point(px(0.), px(0.)));
                        cx.notify();
                    });
                });

                // =========================================================================
                // (c-2) Adjustments 面板：非中性按需重置 + 预设 + 可滚动 + 跨图直方图不串图
                // =========================================================================
                activate_right(async_cx, handle, &task_state, DockPanelKind::Adjustments);
                pump(async_cx, 200).await;
                render_frame(async_cx, handle);

                let neutral_has_reset = bounds_of(async_cx, handle, "adjust-reset-all").is_some();
                check!("Adjustments 中性态隐藏「全部重置」", !neutral_has_reset);

                // 调整曝光 +0.9 EV 并保存一条预设
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.set_adjust_field(AdjustField::Exposure, 0.9, cx);
                        s.save_adjust_preset(cx);
                        cx.notify();
                    });
                });
                pump(async_cx, 350).await;
                render_frame(async_cx, handle);

                let non_neutral_reset = bounds_of(async_cx, handle, "adjust-reset-all").is_some();
                let exp_row_reset =
                    bounds_of(async_cx, handle, "adjust-reset-曝光 (EV)").is_some();
                let contrast_row_reset =
                    bounds_of(async_cx, handle, "adjust-reset-对比度").is_some();
                check!(
                    format!(
                        "Adjustments 非中性态按需展示重置（all={non_neutral_reset}, exp={exp_row_reset}, contrast={contrast_row_reset}）"
                    ),
                    non_neutral_reset && exp_row_reset && !contrast_row_reset
                );

                // 截屏：268px Adjustments（非中性态 + 直方图 + 三组滑杆 + 预设）
                capture_screenshot("adjust-268px", dark);

                let (adj_vh, adj_ch) = read_state!(|s: &AppState| {
                    (
                        f32::from(s.adjust_scroll.viewport_bounds().size.height),
                        f32::from(s.adjust_scroll.content_size().height),
                    )
                });
                check!(
                    format!("Adjustments 内容超出 1366×768 视口高（content={adj_ch:.1} > viewport={adj_vh:.1}）"),
                    adj_vh > 100.0 && adj_ch > adj_vh + 10.0
                );
                let adj_delta = (adj_ch - adj_vh).max(40.0);
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.adjust_scroll.set_offset(point(px(0.), px(-adj_delta)));
                        cx.notify();
                    });
                });
                pump(async_cx, 200).await;
                render_frame(async_cx, handle);

                let adj_off_y = read_state!(|s: &AppState| f32::from(s.adjust_scroll.offset().y));
                let adj_panel_b = bounds_of(async_cx, handle, "adjust-panel");
                let adj_preset_b = bounds_of(async_cx, handle, "adjust-preset-0");
                check!(
                    format!("Adjustments ScrollHandle 滚动偏移跨帧保留（offset_y={adj_off_y:.1}）"),
                    adj_off_y < -10.0
                );
                check!(
                    format!("Adjustments 滚到底后预设 chip 可达（panel={adj_panel_b:?}, preset={adj_preset_b:?}）"),
                    matches!((adj_panel_b, adj_preset_b), (Some(p), Some(pr)) if fits_inside(pr, p, 2.0))
                );
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.adjust_scroll.set_offset(point(px(0.), px(0.)));
                        cx.notify();
                    });
                });

                // 跨图直方图归属校验：当 preview_image 仍指向 flock_multi.jpg 时，
                // 查询其他照片路径的 histogram_for 必须严格返回 (None, None)，绝不串图
                let (preview_is_flock, hist_for_flock, hist_for_low) = read_state!(|s: &AppState| {
                    let prev_is_flock = s
                        .preview_image
                        .as_ref()
                        .is_some_and(|(p, _)| p == &flock_path);
                    let hf = s.histogram_for(&flock_path).0.is_some();
                    let hl = s.histogram_for(&low_path).0.is_some();
                    (prev_is_flock, hf, hl)
                });
                check!(
                    format!(
                        "切图前 histogram_for 严格按路径校验不串图（preview_flock={preview_is_flock}, flock={hist_for_flock}, low={hist_for_low}）"
                    ),
                    preview_is_flock && hist_for_flock && !hist_for_low
                );
                // 同步验证：网格态立即切选另一张未加载预览的图，在后台尚未替换 preview_image 前不串图
                let stale_cross_hist = async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.view_mode = ViewMode::Grid;
                        s.select_single(low_idx);
                        cx.notify();
                    });
                    let s = task_state.read(cx);
                    let prev_still_flock = s
                        .preview_image
                        .as_ref()
                        .is_some_and(|(p, _)| p == &flock_path);
                    (prev_still_flock, s.histogram_for(&low_path).0.is_some())
                });
                check!(
                    format!(
                        "网格态切选后在预览未切换前 histogram_for 不串图（prev_flock={}, low_hist={}）",
                        stale_cross_hist.0, stale_cross_hist.1
                    ),
                    stale_cross_hist.0 && !stale_cross_hist.1
                );

                // =========================================================================
                // (c-3) 多选提示条 rp-multi-select-banner 在 Info 与 Adjustments 均顶置可见
                // =========================================================================
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.selected_indices = vec![flock_idx, low_idx];
                        s.anchor_index = Some(flock_idx);
                        cx.notify();
                    });
                });
                pump(async_cx, 150).await;
                render_frame(async_cx, handle);

                let adj_banner = bounds_of(async_cx, handle, "rp-multi-select-banner");
                let adj_panel_m = bounds_of(async_cx, handle, "adjust-panel");
                check!(
                    "多选态 Adjustments 顶置 rp-multi-select-banner",
                    matches!((adj_banner, adj_panel_m), (Some(b), Some(p)) if fits_inside(b, p, 1.5))
                );

                activate_right(async_cx, handle, &task_state, DockPanelKind::Info);
                pump(async_cx, 150).await;
                render_frame(async_cx, handle);
                let info_banner = bounds_of(async_cx, handle, "rp-multi-select-banner");
                let info_panel_m = bounds_of(async_cx, handle, "info-panel");
                check!(
                    "多选态 Info 顶置 rp-multi-select-banner",
                    matches!((info_banner, info_panel_m), (Some(b), Some(p)) if fits_inside(b, p, 1.5))
                );

                // 恢复单选 flock_multi.jpg + Preview 供后续宽度矩阵与校核检查
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.select_single(flock_idx);
                        s.view_mode = ViewMode::Preview;
                        cx.notify();
                    });
                });
                pump(async_cx, 400).await;
                render_frame(async_cx, handle);

                // =========================================================================
                // (d) SubjectReview：裁片 240/268/480px 不越界 + 焦点徽标 + 切离自动归零 + 空态识别入口
                // =========================================================================
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.select_subject(1, cx);
                    });
                });
                fire(async_cx, handle, Box::new(OpenSubjectReview));
                pump(async_cx, 450).await;
                render_frame(async_cx, handle);
                pump(async_cx, 150).await;

                let (focus_on, kbd_badge_vis) = (
                    read_state!(|s: &AppState| s.subject_review_focus),
                    bounds_of(async_cx, handle, "review-kbd-badge").is_some(),
                );
                check!(
                    format!("激活校核焦点态时显示 1-5 键位徽标（focus={focus_on}, badge={kbd_badge_vis}）"),
                    focus_on && kbd_badge_vis
                );

                // 截屏：268px SubjectReview 单只态
                capture_screenshot("review-single-268px", dark);

                // 切到宽幅主体 #1（index 0，4.1:1 宽框）验证单裁片随 240/268/480px 响应式放大且零越界
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.select_subject(0, cx);
                    });
                });
                pump(async_cx, 350).await;
                render_frame(async_cx, handle);

                let mut single_crop_widths: Vec<(f32, f32)> = Vec::new();
                for &w in &[240.0_f32, 268.0, 480.0] {
                    set_right_width(async_cx, handle, &task_state, w);
                    pump(async_cx, 200).await;
                    render_frame(async_cx, handle);

                    let panel_b = bounds_of(async_cx, handle, "subject-review-panel");
                    let box_b = bounds_of(async_cx, handle, "review-subject-crop");
                    let img_b = bounds_of(async_cx, handle, "review-subject-crop-img");
                    let ok = matches!((panel_b, box_b, img_b), (Some(p), Some(bx), Some(im))
                        if fits_horizontally_in(bx, p, 1.5) && fits_inside(im, bx, 1.0));
                    if let Some(im) = img_b {
                        single_crop_widths.push((w, f32::from(im.size.width)));
                    }
                    check!(
                        format!(
                            "SubjectReview 单裁片 {w:.0}px 不越界不裁切（box={box_b:?}, img={img_b:?}）"
                        ),
                        ok
                    );
                }
                check!(
                    format!("SubjectReview 宽幅单裁片宽随面板自适应放大（{single_crop_widths:?}）"),
                    single_crop_widths.len() == 3
                        && single_crop_widths[1].1 > single_crop_widths[0].1 + 5.0
                        && single_crop_widths[2].1 > single_crop_widths[1].1 + 50.0
                );
                // 切回主体 #2（index 1）
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.select_subject(1, cx);
                    });
                });
                pump(async_cx, 250).await;

                // 恢复 268px 进入同种聚合裁片墙
                set_right_width(async_cx, handle, &task_state, 268.0);
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.enter_species_cluster("白鹭".to_string(), cx);
                    });
                });
                pump(async_cx, 450).await;
                render_frame(async_cx, handle);
                pump(async_cx, 150).await;

                // 截屏：268px SubjectReview 同种聚合裁片墙
                capture_screenshot("review-cluster-268px", dark);

                for &w in &[240.0_f32, 268.0, 480.0] {
                    set_right_width(async_cx, handle, &task_state, w);
                    pump(async_cx, 200).await;
                    render_frame(async_cx, handle);

                    let panel_b = bounds_of(async_cx, handle, "subject-review-panel");
                    let wall_b = bounds_of(async_cx, handle, "review-cluster-wall");
                    let c1_b = bounds_of(async_cx, handle, "review-cluster-crop-1");
                    let i1_b = bounds_of(async_cx, handle, "review-cluster-crop-img-1");
                    let c0_b = bounds_of(async_cx, handle, "review-cluster-crop-0");
                    let i0_b = bounds_of(async_cx, handle, "review-cluster-crop-img-0");

                    let ok = matches!(
                        (panel_b, wall_b, c1_b, i1_b, c0_b, i0_b),
                        (Some(p), Some(wl), Some(c1), Some(i1), Some(c0), Some(i0))
                            if fits_horizontally_in(wl, p, 1.5)
                                && fits_horizontally_in(c1, p, 1.5)
                                && fits_horizontally_in(c0, p, 1.5)
                                && fits_inside(i1, c1, 1.0)
                                && fits_inside(i0, c0, 1.0)
                    );
                    check!(
                        format!(
                            "SubjectReview 聚合双列裁片 {w:.0}px 不越界（c1={c1_b:?}, i1={i1_b:?}, c0={c0_b:?}, i0={i0_b:?}）"
                        ),
                        ok
                    );
                    if (w - 240.0).abs() < 0.5 {
                        capture_screenshot("review-cluster-240px", dark);
                    }
                }

                // 退回单只态并验证：切离校核 Tab 后 subject_review_focus 自动归零
                set_right_width(async_cx, handle, &task_state, 268.0);
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.select_subject(1, cx);
                    });
                });
                fire(async_cx, handle, Box::new(OpenSubjectReview));
                pump(async_cx, 200).await;
                render_frame(async_cx, handle);
                let before_switch_focus = read_state!(|s: &AppState| s.subject_review_focus);
                activate_right(async_cx, handle, &task_state, DockPanelKind::Info);
                pump(async_cx, 150).await;
                render_frame(async_cx, handle);
                let after_switch_focus = read_state!(|s: &AppState| s.subject_review_focus);
                check!(
                    format!(
                        "切离校核 Tab 后 subject_review_focus 自动归零（before={before_switch_focus}, after={after_switch_focus}）"
                    ),
                    before_switch_focus && !after_switch_focus
                );

                // 无主体空态检查（no_rec.jpg）
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.select_single(norec_idx);
                        cx.notify();
                    });
                });
                activate_right(async_cx, handle, &task_state, DockPanelKind::SubjectReview);
                pump(async_cx, 200).await;
                render_frame(async_cx, handle);
                let empty_vis = bounds_of(async_cx, handle, "subject-review-empty").is_some();
                let rec_btn_vis = bounds_of(async_cx, handle, "review-recognize-btn").is_some();
                check!(
                    format!("无主体空态展示居中提示与「识别当前图」引导按钮（empty={empty_vis}, btn={rec_btn_vis}）"),
                    empty_vis && rec_btn_vis
                );

                // 切回 flock_multi.jpg
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.select_single(flock_idx);
                        s.select_subject(1, cx);
                        cx.notify();
                    });
                });
                pump(async_cx, 250).await;

                // =========================================================================
                // (e) Copy 面板：sticky_footer 无需滚动底端可见 + 完成态成功/告警区分
                // =========================================================================
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        set_copy_dest(s, copy_dest_for_run.clone());
                        cx.notify();
                    });
                });
                activate_right(async_cx, handle, &task_state, DockPanelKind::Copy);
                pump(async_cx, 350).await;
                render_frame(async_cx, handle);

                let copy_panel_b = bounds_of(async_cx, handle, "copy-panel");
                let copy_start_b = bounds_of(async_cx, handle, "copy-start");
                let sticky_visible_at_bottom = matches!((copy_panel_b, copy_start_b), (Some(p), Some(s)) if {
                    let (_, pt, _, pb) = rect_edges(p);
                    let (_, st, _, sb) = rect_edges(s);
                    fits_inside(s, p, 1.5) && st > pt + 100.0 && (pb - sb).abs() <= 40.0
                });
                check!(
                    format!(
                        "Copy 固定底栏 copy-start 在 1366×768 无需滚动即位于底端可见（panel={copy_panel_b:?}, start={copy_start_b:?}）"
                    ),
                    sticky_visible_at_bottom
                );

                // 截屏：268px Copy 计划态（固定底栏可见）
                capture_screenshot("copy-268px", dark);

                // 完成态 1：纯成功
                let dest_str = copy_dest_for_run.join("flock_multi.jpg").display().to_string();
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.copy_cancelled = false;
                        s.copy_results = vec![(flock_path.clone(), CopyOutcome::Copied(dest_str.clone()))];
                        cx.notify();
                    });
                });
                pump(async_cx, 150).await;
                render_frame(async_cx, handle);
                let ok_done_dest = bounds_of(async_cx, handle, "copy-done-dest").is_some();
                let ok_continue = bounds_of(async_cx, handle, "copy-continue").is_some();
                let ok_path_btn = bounds_of(async_cx, handle, "copy-path").is_some();
                let ok_no_fail = bounds_of(async_cx, handle, "copy-fail-tip-0").is_none();
                check!(
                    format!(
                        "Copy 完成态（纯成功）渲染摘要与双按钮且无失败区（dest={ok_done_dest}, cont={ok_continue}, path={ok_path_btn}, no_fail={ok_no_fail}）"
                    ),
                    ok_done_dest
                        && ok_continue
                        && ok_path_btn
                        && ok_no_fail
                        && copy_summary(1, 0, 0, false) == "复制完成：成功 1，跳过 0，失败 0"
                );

                // 完成态 2：取消 + 失败（告警语义分支 + 失败清单）
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.copy_cancelled = true;
                        s.copy_results =
                            vec![(flock_path.clone(), CopyOutcome::Failed("目标目录无写权限".to_string()))];
                        cx.notify();
                    });
                });
                pump(async_cx, 150).await;
                render_frame(async_cx, handle);
                let warn_fail_row = bounds_of(async_cx, handle, "copy-fail-tip-0").is_some();
                let warn_done_dest = bounds_of(async_cx, handle, "copy-done-dest").is_some();
                let warn_summary = copy_summary(0, 0, 1, true);
                check!(
                    format!(
                        "Copy 完成态（取消/失败告警）展示失败清单与告警摘要（fail_row={warn_fail_row}, dest={warn_done_dest}, summary={warn_summary:?}）"
                    ),
                    warn_fail_row
                        && warn_done_dest
                        && warn_summary.contains("已取消")
                        && warn_summary.contains("失败 1")
                );

                // 恢复 Copy 计划态供宽度矩阵检查
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.copy_results.clear();
                        s.copy_cancelled = false;
                        cx.notify();
                    });
                });
                pump(async_cx, 150).await;

                // =========================================================================
                // (b) 240px / 268px / 480px × 4 Tab 完整 bounds 矩阵：严格落在右栏内部、零横向溢出
                // =========================================================================
                let tab_specs: [(DockPanelKind, &str, &[&str]); 4] = [
                    (
                        DockPanelKind::Info,
                        "info-panel",
                        &["flag-pick", "flag-reject", "flag-clear", "info-subject-row-0", "btn-recognize", "btn-open-review"],
                    ),
                    (
                        DockPanelKind::Adjustments,
                        "adjust-panel",
                        &["adjust-reset-all", "adjust-reset-曝光 (EV)"],
                    ),
                    (
                        DockPanelKind::SubjectReview,
                        "subject-review-panel",
                        &["review-subject-crop", "review-subject-species", "review-confirm-btn"],
                    ),
                    (
                        DockPanelKind::Copy,
                        "copy-panel",
                        &["copy-scope-selected", "copy-scope-visible", "copy-dest-path", "copy-start"],
                    ),
                ];

                for &w in &[240.0_f32, 268.0, 480.0] {
                    set_right_width(async_cx, handle, &task_state, w);
                    pump(async_cx, 150).await;

                    for (kind, panel_id, child_ids) in tab_specs {
                        let activated = activate_right(async_cx, handle, &task_state, kind);
                        pump(async_cx, 150).await;
                        render_frame(async_cx, handle);

                        let active_now = async_cx.update(|cx| {
                            task_state
                                .read(cx)
                                .dock_area
                                .as_ref()
                                .and_then(|area| active_right_panel(area, cx))
                        });
                        let panel_b = bounds_of(async_cx, handle, panel_id);

                        let shell_ok = activated
                            && active_now == Some(kind)
                            && panel_b.is_some_and(|p| {
                                let (pl, _, pr, _) = rect_edges(p);
                                let pw = f32::from(p.size.width);
                                pl >= win_w - w - 3.0
                                    && pr <= win_w + 1.5
                                    && (pw - w).abs() <= 4.0
                            });
                        let mut bad_children: Vec<String> = Vec::new();
                        if let Some(p) = panel_b {
                            for cid in child_ids {
                                match bounds_of(async_cx, handle, cid) {
                                    Some(cb) if fits_horizontally_in(cb, p, 1.5) => {}
                                    other => bad_children.push(format!("{cid}={other:?}")),
                                }
                            }
                        } else {
                            bad_children.push(format!("{panel_id}=None"));
                        }

                        check!(
                            format!(
                                "宽度 {w:.0}px × {kind:?}：容器贴边且零横向溢出（panel={panel_b:?}, bad={bad_children:?}）"
                            ),
                            shell_ok && bad_children.is_empty()
                        );

                        if (w - 240.0).abs() < 0.5 && kind == DockPanelKind::Info {
                            capture_screenshot("info-240px", dark);
                        }
                        if kind == DockPanelKind::Adjustments {
                            // 滚到底部再核对复用与预设按钮零横向溢出
                            let bottom_y = read_state!(|s: &AppState| {
                                (f32::from(s.adjust_scroll.content_size().height)
                                    - f32::from(s.adjust_scroll.viewport_bounds().size.height))
                                .max(0.0)
                            });
                            async_cx.update(|cx| {
                                task_state.update(cx, |s, cx| {
                                    s.adjust_scroll.set_offset(point(px(0.), px(-bottom_y)));
                                    cx.notify();
                                });
                            });
                            pump(async_cx, 120).await;
                            render_frame(async_cx, handle);
                            let mut bad_bottom: Vec<String> = Vec::new();
                            if let Some(p) = panel_b {
                                for cid in ["adjust-copy", "adjust-paste", "adjust-reuse-prev", "adjust-preset-save"] {
                                    match bounds_of(async_cx, handle, cid) {
                                        Some(cb) if fits_horizontally_in(cb, p, 1.5) => {}
                                        other => bad_bottom.push(format!("{cid}={other:?}")),
                                    }
                                }
                            }
                            check!(
                                format!("宽度 {w:.0}px × Adjustments 底部复用/预设行零横向溢出（bad={bad_bottom:?}）"),
                                bad_bottom.is_empty()
                            );
                            async_cx.update(|cx| {
                                task_state.update(cx, |s, cx| {
                                    s.adjust_scroll.set_offset(point(px(0.), px(0.)));
                                    cx.notify();
                                });
                            });
                        }
                    }
                }

                // 清理临时目录
                let _ = std::fs::remove_dir_all(&root_for_clean);

                if failures > 0 {
                    eprintln!("{failures} 项失败");
                    std::process::exit(1);
                }
                println!("全部通过");
                std::process::exit(0);
            })
            .detach();

            state
        });
        cx.spawn(async move |_: &mut gpui_kit::AsyncApp| {
            open_task.await.expect("打开窗口失败");
        })
        .detach();
    });
}
