//! 无头回归冒烟：多主体预览全框渲染、校核工作台、撤销、重认保护、复核队列与键位隔离（§9.3）。
//!
//! 不依赖 ONNX 模型：使用自建合成 JPEG 与合成多主体 `Recognition` 记录（预写入 `.pt/data.db`）。
//! 配置与全局索引目录完全隔离，不污染开发库。
//!
//! 跑法：
//!   XDG_CONFIG_HOME=/tmp/pt-swarm-review xvfb-run -a \
//!     cargo run -p photo-ui --example review_smoke
//! 全部通过退出码 0；失败退出码 1。

use std::path::Path;
use std::time::Duration;

use gpui_kit::component::dock::DockPlacement;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Bounds, Entity, WindowBounds, WindowOptions, point, px, size};
use photo_domain::{
    BBox, CnLevel, Rating, Recognition, RecognitionFailureStage, RecognitionFilter,
    RecognitionStatus, SortBy, SortDirection, SubjectRecognition, SubjectSource, TaxonCandidate,
    TaxonMatch, merge_recognition,
};
use photo_engine::folder_db::FolderDb;
use photo_engine::global_db::SpeciesRow;
use photo_ui::actions::{OpenSubjectReview, ReviewPickCandidate1};
use photo_ui::model::filter::review_queue_summary;
use photo_ui::model::subject_review::{aggregate_subjects_by_species, hit_test_subject};
use photo_ui::state::review_ops::{delete_subject, search_catalog_sync, set_subject_manual_taxon};
use photo_ui::state::{AppState, ViewMode, engine_ops};
use photo_ui::views::dock_panels::{DockPanelKind, activate_panel};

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

fn key(cx: &mut gpui_kit::AsyncApp, handle: gpui_kit::AnyWindowHandle, key_str: &'static str) {
    cx.update(|cx| {
        handle
            .update(cx, |_view, window, cx| {
                let stroke = gpui_kit::Keystroke::parse(key_str).unwrap();
                window.render_frame(cx);
                window.dispatch_event(
                    gpui_kit::PlatformInput::KeyDown(gpui_kit::KeyDownEvent {
                        keystroke: stroke.clone(),
                        is_held: false,
                        prefer_character_input: false,
                    }),
                    cx,
                );
                window.dispatch_event(
                    gpui_kit::PlatformInput::KeyUp(gpui_kit::KeyUpEvent { keystroke: stroke }),
                    cx,
                );
                window.render_frame(cx);
            })
            .unwrap()
    });
}

fn click(cx: &mut gpui_kit::AsyncApp, handle: gpui_kit::AnyWindowHandle, id: &str) {
    cx.update(|cx| {
        handle
            .update(cx, |_view, window, cx| {
                window.render_frame(cx);
                window.click(id.to_string(), cx);
                window.render_frame(cx);
            })
            .unwrap()
    });
}

fn click_at(
    cx: &mut gpui_kit::AsyncApp,
    handle: gpui_kit::AnyWindowHandle,
    position: gpui_kit::Point<gpui_kit::Pixels>,
) {
    cx.update(|cx| {
        handle
            .update(cx, |_view, window, cx| {
                window.render_frame(cx);
                window.dispatch_event(
                    gpui_kit::PlatformInput::MouseMove(gpui_kit::MouseMoveEvent {
                        position,
                        pressed_button: None,
                        modifiers: Default::default(),
                    }),
                    cx,
                );
                window.dispatch_event(
                    gpui_kit::PlatformInput::MouseDown(gpui_kit::MouseDownEvent {
                        button: gpui_kit::MouseButton::Left,
                        position,
                        modifiers: Default::default(),
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                window.dispatch_event(
                    gpui_kit::PlatformInput::MouseUp(gpui_kit::MouseUpEvent {
                        button: gpui_kit::MouseButton::Left,
                        position,
                        modifiers: Default::default(),
                        click_count: 1,
                    }),
                    cx,
                );
                window.render_frame(cx);
            })
            .unwrap()
    });
}

fn has_rendered_box(
    cx: &mut gpui_kit::AsyncApp,
    handle: gpui_kit::AnyWindowHandle,
    id: &str,
) -> bool {
    cx.update(|cx| {
        handle
            .update(cx, |_view, window, cx| {
                window.render_frame(cx);
                let b = window.find(id.to_string()).bounds();
                f32::from(b.size.width) > 1.0 && f32::from(b.size.height) > 1.0
            })
            .unwrap_or(false)
    })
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

fn write_jpeg(path: &Path, base: (u8, u8, u8)) {
    let (r, g, b) = base;
    let img = image::RgbImage::from_fn(1200, 900, |x, y| {
        image::Rgb([
            r.saturating_add(((x / 4) % 60) as u8),
            g.saturating_add(((y / 4) % 60) as u8),
            b,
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

/// 构造三张合成照片与对应多主体 `Recognition` 夹具（不依赖 ONNX 模型）：
/// - `flock_multi.jpg`：3 主体（0=大框白鹭 78.5%，1=嵌套小框白鹭 42.0% 待复核，2=右框苍鹭 35.0% 待复核）
///   → 0 与 1 重叠用于验证 `hit_test_subject` 小框优先，且 0 与 1 同种用于验证单张同种聚合核对。
/// - `low_conf.jpg`：1 主体（池鹭 22.0% 待复核，目录最低相似度 → 队列排序首位）。
/// - `high_conf.jpg`：1 主体（大山雀 91.0%，间隔 25.0，无需复核 → 筛选排除且排序沉底）。
fn setup_fixtures(photos_dir: &Path) {
    std::fs::create_dir_all(photos_dir).expect("建素材目录失败");
    write_jpeg(&photos_dir.join("flock_multi.jpg"), (140, 170, 120));
    write_jpeg(&photos_dir.join("low_conf.jpg"), (120, 140, 180));
    write_jpeg(&photos_dir.join("high_conf.jpg"), (180, 150, 110));

    let egret = taxon(Some(101), "白鹭", "Egretta garzetta");
    let mid_egret = taxon(Some(102), "中白鹭", "Ardea intermedia");
    let cattle_egret = taxon(Some(103), "牛背鹭", "Bubulcus ibis");
    let great_egret = taxon(Some(104), "大白鹭", "Ardea alba");
    let night_heron = taxon(Some(105), "夜鹭", "Nycticorax nycticorax");
    let grey_heron = taxon(Some(106), "苍鹭", "Ardea cinerea");
    let purple_heron = taxon(Some(107), "草鹭", "Ardea purpurea");
    let pond_heron = taxon(Some(108), "池鹭", "Ardeola bacchus");
    let great_tit = taxon(Some(109), "大山雀", "Parus cinereus");

    // 1. flock_multi.jpg：3 主体
    let s0_cands = vec![
        cand(2, 66.5, mid_egret.clone()),
        cand(3, 52.0, cattle_egret.clone()),
        cand(4, 45.0, great_egret.clone()),
    ];
    let s0 = SubjectRecognition {
        index: 0,
        bbox: BBox::new(0.10, 0.10, 0.70, 0.70), // 大框（面积 0.36）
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
        bbox: BBox::new(0.25, 0.25, 0.45, 0.45), // 嵌套小框（面积 0.04，完全在 s0 内）
        taxon: Some(egret.clone()),
        class_index: Some(1),
        confidence: Some(42.0), // < 50 待复核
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
        bbox: BBox::new(0.72, 0.20, 0.94, 0.60), // 独立右框
        taxon: Some(grey_heron.clone()),
        class_index: Some(6),
        confidence: Some(35.0), // < 50 待复核
        candidates: vec![
            cand(7, 33.5, purple_heron.clone()),
            cand(4, 30.0, great_egret.clone()),
        ],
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
        recognized_at: "2026-10-24T08:00:00Z".to_string(),
        subjects: vec![s0, s1, s2],
    };

    // 2. low_conf.jpg：1 主体（22.0%，全目录最低相似度）
    let low_s0 = SubjectRecognition {
        index: 0,
        bbox: BBox::new(0.20, 0.20, 0.60, 0.60),
        taxon: Some(pond_heron.clone()),
        class_index: Some(8),
        confidence: Some(22.0),
        candidates: vec![cand(5, 20.5, night_heron.clone())],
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
        recognized_at: "2026-10-24T08:01:00Z".to_string(),
        subjects: vec![low_s0],
    };

    // 3. high_conf.jpg：1 主体（91.0%，间隔 25.0，无需复核）
    let high_s0 = SubjectRecognition {
        index: 0,
        bbox: BBox::new(0.30, 0.30, 0.70, 0.70),
        taxon: Some(great_tit.clone()),
        class_index: Some(9),
        confidence: Some(91.0),
        candidates: vec![cand(3, 66.0, cattle_egret.clone())],
        failure: RecognitionFailureStage::None,
        source: SubjectSource::Auto,
        verified: false,
    };
    let high_rec = Recognition {
        status: RecognitionStatus::Confirmed,
        taxon: high_s0.taxon.clone(),
        class_index: high_s0.class_index,
        confidence: high_s0.confidence,
        bbox: Some(high_s0.bbox),
        candidates: high_s0.candidates.clone(),
        failure_stage: RecognitionFailureStage::None,
        recognized_at: "2026-10-24T08:02:00Z".to_string(),
        subjects: vec![high_s0],
    };

    let db = FolderDb::open_in_dir(photos_dir).expect("打开夹具 FolderDb 失败");
    db.upsert_recognition("flock_multi.jpg", &flock_rec)
        .expect("写入 flock_multi 识别夹具失败");
    db.upsert_recognition("low_conf.jpg", &low_rec)
        .expect("写入 low_conf 识别夹具失败");
    db.upsert_recognition("high_conf.jpg", &high_rec)
        .expect("写入 high_conf 识别夹具失败");
}

/// 准备隔离的数据目录：复制仓库 `data/bird_catalog.db`（只读名录搜索用），
/// 同时保持 `global.db` 完全隔离在临时目录内。
fn setup_isolated_data_root(data_root: &Path) -> bool {
    let data_dir = data_root.join("data");
    std::fs::create_dir_all(&data_dir).expect("建隔离 data 目录失败");
    let repo_catalog = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bird_catalog.db");
    let dst_catalog = data_dir.join("bird_catalog.db");
    if repo_catalog.exists() {
        std::fs::copy(&repo_catalog, &dst_catalog).expect("复制 bird_catalog.db 失败");
        true
    } else {
        false
    }
}

fn find_item_idx(state: &AppState, file_name: &str) -> usize {
    state
        .items
        .iter()
        .position(|m| m.primary_path.ends_with(file_name))
        .unwrap_or_else(|| panic!("未找到夹具照片 {file_name}"))
}

fn main() {
    photo_ui::app::prepare_headless_smoke();

    let root = std::env::temp_dir().join(format!("pt_review_smoke_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let photos_dir = root.join("photos");
    let config_dir = root.join("config");
    let data_root = root.join("data_root");

    setup_fixtures(&photos_dir);
    let has_catalog = setup_isolated_data_root(&data_root);

    // SAFETY: 在 GPUI 启动前、主线程单线程初始化隔离路径
    unsafe {
        std::env::set_var("PHOTO_CONFIG_DIR", &config_dir);
        std::env::set_var("PHOTO_DATA_DIR", &data_root);
    }

    let photos_for_run = photos_dir.clone();
    let app = gpui_kit::application().with_assets(gpui_kit::assets::AllAssets);
    app.run(move |cx| {
        gpui_kit::component::init(cx);
        photo_ui::theme::apply(None, false, None, None, cx);
        AppState::register_keybindings(cx);

        let window_options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(1366.), px(768.)),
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

                pump(async_cx, 250).await;
                scan(async_cx, &task_state, &photos_for_run).await;

                let count = read_state!(|s: &AppState| s.items.len());
                check!(format!("扫描加载 3 张合成夹具（实际 {count}）"), count == 3);
                if count != 3 {
                    eprintln!("FAIL: 合成夹具未加载齐，终止");
                    std::process::exit(1);
                }

                // =========================================================================
                // 行为 6：复核队列筛选（NeedsReviewSubject）+ LowestConfidence 排序顺序正确
                // =========================================================================
                let queue_summary = read_state!(|s: &AppState| {
                    review_queue_summary(
                        &s.items,
                        s.app_config.recognition_review_threshold,
                        s.app_config.recognition_review_gap_threshold,
                    )
                });
                check!(
                    format!("复核队列汇总 = (2张, 3只待复核主体)（实测 {queue_summary:?}）"),
                    queue_summary == (2, 3)
                );

                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.criteria.recognition_filter = RecognitionFilter::NeedsReviewSubject;
                        s.sort_by = SortBy::LowestConfidence;
                        s.sort_direction = SortDirection::Ascending;
                        s.recompute_pipeline();
                        cx.notify();
                    });
                });
                render_frame(async_cx, handle);

                let filtered_names = read_state!(|s: &AppState| {
                    s.display_order
                        .iter()
                        .map(|&ix| s.items[ix].display_name())
                        .collect::<Vec<_>>()
                });
                check!(
                    format!("NeedsReviewSubject + LowestConfidence 排序正确（{filtered_names:?}）"),
                    filtered_names == vec!["low_conf.jpg", "flock_multi.jpg"]
                );

                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.criteria.recognition_filter = RecognitionFilter::All;
                        s.recompute_pipeline();
                        cx.notify();
                    });
                });
                let all_sorted_names = read_state!(|s: &AppState| {
                    s.display_order
                        .iter()
                        .map(|&ix| s.items[ix].display_name())
                        .collect::<Vec<_>>()
                });
                check!(
                    format!("All + LowestConfidence 顺序（高分/无需复核靠后：{all_sorted_names:?}）"),
                    all_sorted_names == vec!["low_conf.jpg", "flock_multi.jpg", "high_conf.jpg"]
                );

                // 恢复默认筛选排序并进入 flock_multi.jpg 预览
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.sort_by = SortBy::FileName;
                        s.recompute_pipeline();
                        let ix = find_item_idx(s, "flock_multi.jpg");
                        s.select_single(ix);
                        s.view_mode = ViewMode::Preview;
                        s.show_bbox = true;
                        cx.notify();
                    });
                });
                pump(async_cx, 350).await;
                render_frame(async_cx, handle);
                pump(async_cx, 150).await;

                // =========================================================================
                // 行为 1：预览全主体框渲染 + hit_test_subject 小框优先命中 + 信息栏多主体联动
                // =========================================================================
                let b0 = has_rendered_box(async_cx, handle, "preview-subject-bbox-0");
                let b1 = has_rendered_box(async_cx, handle, "preview-subject-bbox-1");
                let b2 = has_rendered_box(async_cx, handle, "preview-subject-bbox-2");
                check!(
                    format!("预览渲染全部 3 个主体框（0={b0}, 1={b1}, 2={b2}）"),
                    b0 && b1 && b2
                );

                // 预览底部 HUD 工具条（含「校核」入口）总宽 <= 760px，确保 1366×768 不裁切
                let hud_w = async_cx.update(|cx| {
                    handle
                        .update(cx, |_view, window, cx| {
                            window.render_frame(cx);
                            f32::from(window.find("preview-bottom-hud").bounds().size.width)
                        })
                        .unwrap_or(9999.0)
                });
                check!(
                    format!("预览底部 HUD 含「校核」按钮且总宽 <= 760px（实测 {hud_w:.1}px）"),
                    hud_w > 100.0 && hud_w <= 760.0
                );

                // 纯逻辑小框优先命中校验
                let pure_hit = read_state!(|s: &AppState| {
                    let meta = &s.items[find_item_idx(s, "flock_multi.jpg")];
                    (
                        hit_test_subject(&meta.subjects, 0.35, 0.35),
                        hit_test_subject(&meta.subjects, 0.15, 0.15),
                        hit_test_subject(&meta.subjects, 0.80, 0.40),
                    )
                });
                check!(
                    format!("hit_test_subject 小框优先（重叠点→1, 外圈→0, 右框→2；实测 {pure_hit:?}）"),
                    pure_hit == (Some(1), Some(0), Some(2))
                );

                // 真实窗口点击重叠区域 (0.35, 0.35) → 命中嵌套小框 subject 1
                let img_rect = read_state!(|s: &AppState| s.preview_image_rect);
                check!(format!("预览图片 rect 已测量（{img_rect:?}）"), img_rect.is_some());
                if let Some((rx, ry, rw, rh)) = img_rect {
                    let overlap_pt = point(px((rx + rw * 0.35) as f32), px((ry + rh * 0.35) as f32));
                    click_at(async_cx, handle, overlap_pt);
                    pump(async_cx, 100).await;
                    let selected_overlap = read_state!(|s: &AppState| s.selected_subject_index);
                    check!(
                        format!("预览真实点击重叠区命中嵌套小框 #2（selected={selected_overlap:?}）"),
                        selected_overlap == Some(1)
                    );

                    let outer_pt = point(px((rx + rw * 0.15) as f32), px((ry + rh * 0.15) as f32));
                    click_at(async_cx, handle, outer_pt);
                    pump(async_cx, 100).await;
                    let selected_outer = read_state!(|s: &AppState| s.selected_subject_index);
                    check!(
                        format!("预览真实点击大框外圈命中大框 #1（selected={selected_outer:?}）"),
                        selected_outer == Some(0)
                    );
                }

                // 切到右栏「信息」tab，验证全部主体行渲染 + 点击主体行选中并切入校核面板
                async_cx.update(|cx| {
                    let _ = handle.update(cx, |_view, window, cx| {
                        if let Some(area) = task_state.read(cx).dock_area.clone() {
                            activate_panel(&area, DockPanelKind::Info, window, cx);
                        }
                    });
                });
                pump(async_cx, 150).await;
                render_frame(async_cx, handle);

                let info_row_0 = has_rendered_box(async_cx, handle, "info-subject-row-0");
                let info_row_2 = has_rendered_box(async_cx, handle, "info-subject-row-2");
                check!(
                    format!("信息栏渲染含主主体的全部主体行（row0={info_row_0}, row2={info_row_2}）"),
                    info_row_0 && info_row_2
                );
                click(async_cx, handle, "info-subject-row-2");
                pump(async_cx, 250).await;
                let (after_row_sel, after_row_focus) = read_state!(|s: &AppState| {
                    (s.selected_subject_index, s.subject_review_focus)
                });
                check!(
                    format!("点击信息栏主体 #3 行即选中并打开校核面板（sel={after_row_sel:?}, focus={after_row_focus}）"),
                    after_row_sel == Some(2) && after_row_focus
                );

                // =========================================================================
                // 行为 8：单张同种聚合核对态可列出该种主体并点击选中回单只校核
                // =========================================================================
                let egret_cluster_indices = read_state!(|s: &AppState| {
                    let meta = &s.items[find_item_idx(s, "flock_multi.jpg")];
                    aggregate_subjects_by_species(&meta.subjects)
                        .into_iter()
                        .find(|c| c.display_name == "白鹭")
                        .map(|c| c.subject_indices)
                });
                check!(
                    format!("同种聚合按相似度升序排列离群优先（白鹭={egret_cluster_indices:?} == [1, 0]）"),
                    egret_cluster_indices == Some(vec![1, 0])
                );

                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.enter_species_cluster("白鹭".to_string(), cx);
                    });
                });
                pump(async_cx, 400).await;
                render_frame(async_cx, handle);
                pump(async_cx, 250).await;

                let (cluster_species, cluster_crops_loaded) = read_state!(|s: &AppState| {
                    (
                        s.subject_cluster_species.clone(),
                        s.subject_cluster_crops.len(),
                    )
                });
                check!(
                    format!("进入白鹭同种聚合核对态并从母版加载裁片墙（species={cluster_species:?}, crops={cluster_crops_loaded}）"),
                    cluster_species.as_deref() == Some("白鹭") && cluster_crops_loaded == 2
                );

                // 点选聚合墙中离群主体 1 → 选中主体 1 并退回单只校核态
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.select_subject(1, cx);
                    });
                });
                pump(async_cx, 350).await;
                render_frame(async_cx, handle);

                let (after_cluster_pick_species, after_cluster_pick_idx) =
                    read_state!(|s: &AppState| {
                        (s.subject_cluster_species.clone(), s.selected_subject_index)
                    });
                check!(
                    format!("聚合墙点击主体 #2 选中并回到单只校核态（cluster={after_cluster_pick_species:?}, sel={after_cluster_pick_idx:?}）"),
                    after_cluster_pick_species.is_none() && after_cluster_pick_idx == Some(1)
                );

                // =========================================================================
                // 行为 2：校核面板渲染 + 选 Top-5 候选改判落库（Picked + verified）并刷新内存/统计
                // =========================================================================
                let (dock_open, crop_loaded) = async_cx.update(|cx| {
                    let s = task_state.read(cx);
                    let right_open = s
                        .dock_area
                        .as_ref()
                        .is_some_and(|a| a.read(cx).is_dock_open(DockPlacement::Right));
                    let has_crop = s.subject_crop_image.as_ref().is_some_and(|(p, idx, _)| {
                        p.ends_with("flock_multi.jpg") && *idx == 1
                    });
                    (right_open, has_crop)
                });
                check!(
                    format!("校核面板已展开且主裁片已从母版加载（right_open={dock_open}, crop={crop_loaded}）"),
                    dock_open && crop_loaded
                );

                // 改判主体 1（原白鹭 42.0%，Top-1 备选为夜鹭）
                fire(async_cx, handle, Box::new(ReviewPickCandidate1));
                pump(async_cx, 250).await;
                render_frame(async_cx, handle);

                let mem_s1 = read_state!(|s: &AppState| {
                    s.items[find_item_idx(s, "flock_multi.jpg")].subjects[1].clone()
                });
                let db_s1 = read_state!(|s: &AppState| {
                    s.folder_db
                        .as_ref()
                        .and_then(|db| db.get_recognition("flock_multi.jpg").ok().flatten())
                        .and_then(|r| r.subjects.get(1).cloned())
                });
                let has_night_heron_stat = read_state!(|s: &AppState| {
                    s.global_db
                        .as_ref()
                        .and_then(|g| g.species_stats().ok())
                        .is_some_and(|stats| stats.iter().any(|st| st.species_name == "夜鹭"))
                });
                let verified_badge_visible =
                    has_rendered_box(async_cx, handle, "preview-subject-verified-1");

                check!(
                    format!("选 Top-5 候选改判刷新内存（name={}, source={:?}, verified={}）", mem_s1.display_name, mem_s1.source, mem_s1.verified),
                    mem_s1.display_name == "夜鹭"
                        && mem_s1.source == SubjectSource::Picked
                        && mem_s1.verified
                );
                check!(
                    "选 Top-5 候选改判已落库 folder_db（Picked + verified）",
                    db_s1.as_ref().is_some_and(|s| {
                        s.source == SubjectSource::Picked
                            && s.verified
                            && s.taxon.as_ref().is_some_and(|t| t.cn_name == "夜鹭")
                    })
                );
                check!("改判后全局统计 global_db 已同步刷新含夜鹭", has_night_heron_stat);
                check!("已确认主体在预览框右上角渲染对勾徽标", verified_badge_visible);

                // =========================================================================
                // 行为 7：SubjectReview 键位上下文按 1–5 仅改判候选、不修改照片评分
                // =========================================================================
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.select_subject(2, cx);
                    });
                });
                fire(async_cx, handle, Box::new(OpenSubjectReview));
                pump(async_cx, 200).await;

                let rating_before = read_state!(|s: &AppState| {
                    s.items[find_item_idx(s, "flock_multi.jpg")].rating
                });
                check!(
                    format!("校核态按数字键前照片评分为 None（{rating_before:?}）"),
                    rating_before == Rating::None
                );

                // 真实键盘输入 "1"：主体 2 原苍鹭，candidates[0] = 草鹭
                key(async_cx, handle, "1");
                pump(async_cx, 200).await;

                let (rating_after_review_key, mem_s2_after_key) = read_state!(|s: &AppState| {
                    let meta = &s.items[find_item_idx(s, "flock_multi.jpg")];
                    (meta.rating, meta.subjects[2].clone())
                });
                check!(
                    format!(
                        "SubjectReview 按 1 仅改判候选（{} / {:?} / verified={}）且绝不改评分（{:?}）",
                        mem_s2_after_key.display_name,
                        mem_s2_after_key.source,
                        mem_s2_after_key.verified,
                        rating_after_review_key
                    ),
                    rating_after_review_key == Rating::None
                        && mem_s2_after_key.display_name == "草鹭"
                        && mem_s2_after_key.source == SubjectSource::Picked
                        && mem_s2_after_key.verified
                );

                // 按 Esc 退回 PhotoBrowser，再按 4 应正常触发评分（双向隔离）
                key(async_cx, handle, "escape");
                pump(async_cx, 200).await;
                key(async_cx, handle, "4");
                pump(async_cx, 200).await;
                let (focus_after_esc, rating_after_esc_key) = read_state!(|s: &AppState| {
                    (
                        s.subject_review_focus,
                        s.items[find_item_idx(s, "flock_multi.jpg")].rating,
                    )
                });
                check!(
                    format!("Esc 退出校核态后按 4 恢复照片评分（focus={focus_after_esc}, rating={rating_after_esc_key:?}）"),
                    !focus_after_esc && rating_after_esc_key == Rating::Four
                );

                // =========================================================================
                // 行为 3：名录搜索手定物种（Manual + verified = true）
                // =========================================================================
                key(async_cx, handle, "r");
                pump(async_cx, 200).await;
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.select_subject(0, cx);
                    });
                });
                pump(async_cx, 120).await;

                let manual_taxon = if has_catalog {
                    let hits = search_catalog_sync("乌鸫", 20);
                    check!(
                        format!("CatalogDb::search(\"乌鸫\") 返回真实名录结果（{} 条）", hits.len()),
                        !hits.is_empty() && hits[0].cn_name.contains("乌鸫")
                    );
                    hits.into_iter()
                        .next()
                        .unwrap_or_else(|| taxon(Some(1), "乌鸫", "Turdus mandarinus"))
                } else {
                    println!("INFO: 未检测到 bird_catalog.db，使用合成 TaxonMatch 验证手定路径");
                    taxon(Some(1), "乌鸫", "Turdus mandarinus")
                };
                let expected_manual_name = manual_taxon.display_name();

                let manual_ok = async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        set_subject_manual_taxon(s, 0, manual_taxon.clone(), cx)
                    })
                });
                pump(async_cx, 200).await;

                let mem_s0 = read_state!(|s: &AppState| {
                    s.items[find_item_idx(s, "flock_multi.jpg")].subjects[0].clone()
                });
                let db_s0 = read_state!(|s: &AppState| {
                    s.folder_db
                        .as_ref()
                        .and_then(|db| db.get_recognition("flock_multi.jpg").ok().flatten())
                        .and_then(|r| r.subjects.first().cloned())
                });
                check!(
                    format!("名录搜索手定物种落库并刷新内存（name={}, source={:?}, verified={}, conf={:?}）", mem_s0.display_name, mem_s0.source, mem_s0.verified, mem_s0.confidence),
                    manual_ok
                        && mem_s0.display_name == expected_manual_name
                        && mem_s0.source == SubjectSource::Manual
                        && mem_s0.verified
                        && mem_s0.confidence.is_none()
                        && mem_s0.candidates.is_empty()
                        && db_s0.as_ref().is_some_and(|s| {
                            s.source == SubjectSource::Manual
                                && s.verified
                                && s.confidence.is_none()
                                && s.candidates.is_empty()
                        })
                );

                // =========================================================================
                // 行为 4：删除主体 → Ctrl+Z（Undo）恢复该主体
                // =========================================================================
                let deleted_ok = async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| delete_subject(s, 2, cx))
                });
                pump(async_cx, 200).await;

                let (mem_after_del, db_after_del, stats_after_del) = read_state!(|s: &AppState| {
                    let mem_n = s.items[find_item_idx(s, "flock_multi.jpg")].subjects.len();
                    let db_n = s
                        .folder_db
                        .as_ref()
                        .and_then(|db| db.get_recognition("flock_multi.jpg").ok().flatten())
                        .map(|r| r.subjects.len())
                        .unwrap_or(0);
                    let has_purple = s
                        .global_db
                        .as_ref()
                        .and_then(|g| g.species_stats().ok())
                        .is_some_and(|st| st.iter().any(|x| x.species_name == "草鹭"));
                    (mem_n, db_n, has_purple)
                });
                check!(
                    format!("删除主体 #3 后内存/库/统计均剔除（mem={mem_after_del}, db={db_after_del}, has_purple={stats_after_del}）"),
                    deleted_ok && mem_after_del == 2 && db_after_del == 2 && !stats_after_del
                );

                // 真实 Ctrl+Z 撤销删除
                key(async_cx, handle, "ctrl-z");
                pump(async_cx, 250).await;

                let (mem_after_undo, db_after_undo, s2_restored, stats_after_undo) =
                    read_state!(|s: &AppState| {
                        let meta = &s.items[find_item_idx(s, "flock_multi.jpg")];
                        let db_n = s
                            .folder_db
                            .as_ref()
                            .and_then(|db| db.get_recognition("flock_multi.jpg").ok().flatten())
                            .map(|r| r.subjects.len())
                            .unwrap_or(0);
                        let restored = meta.subjects.get(2).is_some_and(|sub| {
                            sub.display_name == "草鹭"
                                && sub.source == SubjectSource::Picked
                                && sub.verified
                        });
                        let has_purple = s
                            .global_db
                            .as_ref()
                            .and_then(|g| g.species_stats().ok())
                            .is_some_and(|st| st.iter().any(|x| x.species_name == "草鹭"));
                        (meta.subjects.len(), db_n, restored, has_purple)
                    });
                check!(
                    format!("Ctrl+Z 撤销恢复已删主体及全局统计（mem={mem_after_undo}, db={db_after_undo}, restored={s2_restored}, stats={stats_after_undo}）"),
                    mem_after_undo == 3 && db_after_undo == 3 && s2_restored && stats_after_undo
                );

                // =========================================================================
                // 行为 5：模拟重认走 merge_recognition 后人工确认/手定主体依然保留不被覆盖
                // =========================================================================
                let old_rec = read_state!(|s: &AppState| {
                    s.folder_db
                        .as_ref()
                        .and_then(|db| db.get_recognition("flock_multi.jpg").ok().flatten())
                });
                let new_auto_rec = Recognition {
                    status: RecognitionStatus::Confirmed,
                    taxon: Some(taxon(Some(901), "误认物种A", "Wrongus alpha")),
                    class_index: Some(901),
                    confidence: Some(88.0),
                    bbox: Some(BBox::new(0.10, 0.10, 0.70, 0.70)),
                    candidates: vec![],
                    failure_stage: RecognitionFailureStage::None,
                    recognized_at: "2026-10-24T09:00:00Z".to_string(),
                    subjects: vec![
                        // 与人工手定 s0 IoU = 1.0 → 必须被丢弃
                        SubjectRecognition {
                            index: 0,
                            bbox: BBox::new(0.10, 0.10, 0.70, 0.70),
                            taxon: Some(taxon(Some(901), "误认物种A", "Wrongus alpha")),
                            class_index: Some(901),
                            confidence: Some(88.0),
                            candidates: vec![],
                            failure: RecognitionFailureStage::None,
                            source: SubjectSource::Auto,
                            verified: false,
                        },
                        // 与人工改判 s1 IoU = 1.0 → 必须被丢弃
                        SubjectRecognition {
                            index: 1,
                            bbox: BBox::new(0.25, 0.25, 0.45, 0.45),
                            taxon: Some(taxon(Some(902), "误认物种B", "Wrongus beta")),
                            class_index: Some(902),
                            confidence: Some(77.0),
                            candidates: vec![],
                            failure: RecognitionFailureStage::None,
                            source: SubjectSource::Auto,
                            verified: false,
                        },
                        // 全新非重叠框 → 应保留并追加为第 4 只 Auto 主体
                        SubjectRecognition {
                            index: 2,
                            bbox: BBox::new(0.02, 0.78, 0.18, 0.95),
                            taxon: Some(taxon(Some(903), "白头鹎", "Pycnonotus sinensis")),
                            class_index: Some(903),
                            confidence: Some(65.0),
                            candidates: vec![],
                            failure: RecognitionFailureStage::None,
                            source: SubjectSource::Auto,
                            verified: false,
                        },
                    ],
                };
                // 确认不走 merge 时新结果确实不含人工结论（防空断言）
                check!(
                    "对照检查：裸重认结果确实不含人工手定/改判物种",
                    new_auto_rec
                        .subjects
                        .iter()
                        .all(|s| s.source == SubjectSource::Auto && !s.verified)
                );

                let merged = merge_recognition(old_rec.as_ref(), new_auto_rec);
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        if let Some(db) = s.folder_db.as_ref() {
                            db.upsert_recognition("flock_multi.jpg", &merged)
                                .expect("写入合并识别记录失败");
                        }
                        if let (Some(gdb), Some(dir)) = (s.global_db.as_ref(), s.current_dir.as_ref()) {
                            let folder = dir.to_string_lossy().to_string();
                            let rows = SpeciesRow::from_recognition(
                                &folder,
                                "flock_multi.jpg",
                                &merged,
                                None,
                            );
                            let _ = gdb.replace_photo_rows(&folder, "flock_multi.jpg", &rows);
                        }
                        let ix = find_item_idx(s, "flock_multi.jpg");
                        s.items[ix].enrich_with_recognition(&merged);
                        cx.notify();
                    });
                });
                pump(async_cx, 150).await;

                let merged_summary = read_state!(|s: &AppState| {
                    s.items[find_item_idx(s, "flock_multi.jpg")].subjects.clone()
                });
                let preserved_ok = merged_summary.len() == 4
                    && merged_summary[0].source == SubjectSource::Manual
                    && merged_summary[0].verified
                    && merged_summary[0].display_name == expected_manual_name
                    && merged_summary[1].source == SubjectSource::Picked
                    && merged_summary[1].verified
                    && merged_summary[1].display_name == "夜鹭"
                    && merged_summary[2].source == SubjectSource::Picked
                    && merged_summary[2].verified
                    && merged_summary[2].display_name == "草鹭"
                    && merged_summary[3].source == SubjectSource::Auto
                    && merged_summary[3].display_name == "白头鹎"
                    && merged_summary
                        .iter()
                        .all(|sub| !sub.display_name.starts_with("误认物种"));
                check!(
                    format!(
                        "模拟重认走 merge_recognition 后全部人工主体保留且新框并入（共 {} 只：{:?}）",
                        merged_summary.len(),
                        merged_summary
                            .iter()
                            .map(|sub| (&sub.display_name, sub.source, sub.verified))
                            .collect::<Vec<_>>()
                    ),
                    preserved_ok
                );

                // 清理临时目录
                let _ = std::fs::remove_dir_all(&root);

                if failures == 0 {
                    println!("全部通过");
                    std::process::exit(0);
                } else {
                    eprintln!("{failures} 项失败");
                    std::process::exit(1);
                }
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
