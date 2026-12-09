//! 手动冒烟：快速识图弹窗（纯内存临时识图、临时地区、手动框选、历史回收与拖放分流）。
//!
//! 跑法（无头，用 XDG_CONFIG_HOME 隔离配置，不碰真实配置与图库）：
//!   XDG_CONFIG_HOME=/tmp/pt-quick-id-config xvfb-run -a \
//!     cargo run -p photo-ui --example quick_identify_smoke
//! 全部通过退出码 0；任何一项失败退出码 1。

use std::path::Path;
use std::time::Duration;

use gpui_kit::{AppContext as _, Bounds, Point, WindowBounds, WindowOptions, px, size};
use photo_domain::{BBox, SubjectSource};
use photo_recognize::ClassifierMode;

use photo_ui::actions::{
    Escape, OpenQuickIdentify, QuickIdentifyCenterSubject, QuickIdentifyZoomIn,
    QuickIdentifyZoomReset,
};
use photo_ui::model::quick_identify::QuickIdentifySource;
use photo_ui::state::engine_ops::{
    handle_external_drop, handle_quick_identify_drop, identify_file_in_quick_identify,
    recognize_manual_region,
};
use photo_ui::state::{ActiveDialog, AppState};

fn fire(
    async_cx: &mut gpui_kit::AsyncApp,
    handle: gpui_kit::AnyWindowHandle,
    action: Box<dyn gpui_kit::Action>,
) {
    let _ = async_cx.update(|cx| {
        let _ = handle.update(cx, |_view, window, cx| {
            window.dispatch_action(action, cx);
        });
    });
}

async fn pump(async_cx: &mut gpui_kit::AsyncApp, ms: u64) {
    async_cx
        .background_executor()
        .timer(Duration::from_millis(ms))
        .await;
}

fn write_test_jpeg(path: &Path, rgb: (u8, u8, u8)) {
    let (r, g, b) = rgb;
    let img = image::RgbImage::from_fn(800, 600, |x, y| {
        image::Rgb([
            r.saturating_add((x % 60) as u8),
            g.saturating_add((y % 60) as u8),
            b,
        ])
    });
    img.save(path).expect("写测试 JPEG 失败");
}

fn has_recognition_models() -> bool {
    photo_ui::state::app_state::data_root().is_some_and(|root| {
        root.join("models/org_det.onnx").exists()
            && root.join("models/bioclip2_model_int8.onnx").exists()
            && root.join("data/bird_catalog.db").exists()
    })
}

fn main() {
    photo_ui::app::prepare_headless_smoke();
    let app = gpui_kit::application().with_assets(gpui_kit::assets::AllAssets);
    app.run(|cx| {
        gpui_kit::component::init(cx);
        photo_ui::theme::apply(None, false, None, None, cx);
        AppState::register_keybindings(cx);

        let base = std::env::temp_dir().join(format!("pt_quick_id_smoke_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let photo_dir = base.join("wechat_downloads");
        std::fs::create_dir_all(&photo_dir).expect("建测试目录失败");
        let img1 = photo_dir.join("bird_wechat_01.jpg");
        let img2 = photo_dir.join("bird_drop_02.jpg");
        write_test_jpeg(&img1, (40, 110, 180));
        write_test_jpeg(&img2, (140, 80, 50));

        let window_options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: Point {
                    x: px(0.),
                    y: px(0.),
                },
                size: size(px(1366.), px(768.)),
            })),
            titlebar: None,
            ..Default::default()
        };

        let models_available = has_recognition_models();

        let open_task = cx.open_window(window_options, move |window, cx| {
            let state = cx.new(|cx| AppState::build(window, cx));
            let handle = window.window_handle();
            photo_ui::app::focus_root(&state, window, cx);

            let task_state = state.clone();
            let photo_dir_c = photo_dir.clone();
            let base_c = base.clone();
            cx.spawn(async move |async_cx: &mut gpui_kit::AsyncApp| {
                let mut failures = 0usize;
                macro_rules! check {
                    ($cond:expr, $msg:expr) => {
                        if $cond {
                            println!("  [OK] {}", $msg);
                        } else {
                            eprintln!("  [FAIL] {}", $msg);
                            failures += 1;
                        }
                    };
                }

                pump(async_cx, 250).await;

                // 1. 派发 OpenQuickIdentify -> 打开快速识图弹窗并建 session
                fire(async_cx, handle, Box::new(OpenQuickIdentify));
                pump(async_cx, 200).await;

                let (is_open, has_session, global_species_before, orig_global_region) =
                    async_cx.update(|cx| {
                        let s = task_state.read(cx);
                        let species_n = s
                            .global_db
                            .as_ref()
                            .and_then(|g| g.species_stats().ok())
                            .map(|v| v.len())
                            .unwrap_or(0);
                        (
                            s.active_dialog == Some(ActiveDialog::QuickIdentify),
                            s.quick_identify_session.is_some(),
                            species_n,
                            s.app_config.recognition_region.clone(),
                        )
                    });
                check!(
                    is_open && has_session,
                    "OpenQuickIdentify 打开独立模态弹窗并初始化 QuickIdentifySession"
                );

                // 2. 载入本地单张图片并启动纯内存识别
                let _ = async_cx.update(|cx| {
                    if let Some(session) = task_state.read(cx).quick_identify_session.clone() {
                        identify_file_in_quick_identify(
                            session,
                            img1.clone(),
                            QuickIdentifySource::LocalFile(img1.clone()),
                            cx,
                        );
                    }
                });

                for _ in 0..80 {
                    pump(async_cx, 100).await;
                    let done = async_cx.update(|cx| {
                        task_state
                            .read(cx)
                            .quick_identify_session
                            .as_ref()
                            .is_some_and(|sess| {
                                let s = sess.read(cx);
                                !s.entries.is_empty() && !s.is_recognizing()
                            })
                    });
                    if done {
                        break;
                    }
                }

                let (entry_count, first_id, dims_ok, finished, has_pt_dir, global_species_after) =
                    async_cx.update(|cx| {
                        let app = task_state.read(cx);
                        let species_n = app
                            .global_db
                            .as_ref()
                            .and_then(|g| g.species_stats().ok())
                            .map(|v| v.len())
                            .unwrap_or(0);
                        let (cnt, fid, dok, fin) = app
                            .quick_identify_session
                            .as_ref()
                            .map(|sess| {
                                let s = sess.read(cx);
                                let first = s.entries.first();
                                (
                                    s.entries.len(),
                                    first.map(|e| e.id).unwrap_or(0),
                                    first.is_some_and(|e| {
                                        e.orig_dims == (800, 600)
                                            && u32::from(e.preview_image.size(0).width) > 0
                                            && u32::from(e.thumb_image.size(0).width) > 0
                                    }),
                                    first.is_some_and(|e| !e.recognizing),
                                )
                            })
                            .unwrap_or((0, 0, false, false));
                        (
                            cnt,
                            fid,
                            dok,
                            fin,
                            photo_dir_c.join(".pt").exists(),
                            species_n,
                        )
                    });
                check!(
                    entry_count == 1 && dims_ok && finished,
                    "载入图片并生成预览/缩略 RenderImage 且识别结束"
                );
                check!(
                    !has_pt_dir && global_species_after == global_species_before,
                    "零副作用：未在源目录生成 .pt/ 且未写入 global.db"
                );

                // 3. 切换临时地区为「江苏省」，验证不改全局 AppConfig
                let _ = async_cx.update(|cx| {
                    let _ = handle.update(cx, |_view, window, cx| {
                        if let Some(session) = task_state.read(cx).quick_identify_session.clone() {
                            session.update(cx, |s, cx| {
                                s.set_region("江苏省", window, cx);
                            });
                        }
                    });
                });
                pump(async_cx, 120).await;

                let (sess_region, global_region_after) = async_cx.update(|cx| {
                    let app = task_state.read(cx);
                    let sr = app
                        .quick_identify_session
                        .as_ref()
                        .map(|sess| sess.read(cx).region.clone())
                        .unwrap_or_default();
                    (sr, app.app_config.recognition_region.clone())
                });
                check!(
                    sess_region == "江苏省" && global_region_after == orig_global_region,
                    "临时切换地区为江苏省且不修改全局 recognition_region"
                );

                // 4. 手动框选识别（有模型时验证追加 ManualRegion 主体）
                if models_available && first_id > 0 {
                    let _ = async_cx.update(|cx| {
                        if let Some(session) = task_state.read(cx).quick_identify_session.clone() {
                            recognize_manual_region(
                                session,
                                first_id,
                                BBox::new(0.2, 0.2, 0.6, 0.6),
                                cx,
                            );
                        }
                    });
                    for _ in 0..80 {
                        pump(async_cx, 100).await;
                        let done = async_cx.update(|cx| {
                            task_state
                                .read(cx)
                                .quick_identify_session
                                .as_ref()
                                .is_some_and(|sess| !sess.read(cx).is_recognizing())
                        });
                        if done {
                            break;
                        }
                    }
                    let has_manual = async_cx.update(|cx| {
                        task_state
                            .read(cx)
                            .quick_identify_session
                            .as_ref()
                            .and_then(|sess| {
                                sess.read(cx)
                                    .entries
                                    .iter()
                                    .find(|e| e.id == first_id)
                                    .and_then(|e| e.recognition.as_ref())
                                    .map(|r| {
                                        r.subjects
                                            .iter()
                                            .any(|sub| sub.source == SubjectSource::ManualRegion)
                                    })
                            })
                            .unwrap_or(false)
                    });
                    check!(has_manual, "手动框选在内存中追加 SubjectSource::ManualRegion 主体");
                } else {
                    println!("  [SKIP] 本地缺少完整识别模型，跳过手动框选真实模型推理检查");
                }

                // 4b. 舞台缩放、聚焦主体与模型切换（BioCLIP 2 / BirdTrace / 自动）
                fire(async_cx, handle, Box::new(QuickIdentifyZoomIn));
                pump(async_cx, 120).await;
                let zoomed_in = async_cx.update(|cx| {
                    task_state
                        .read(cx)
                        .quick_identify_session
                        .as_ref()
                        .is_some_and(|sess| (sess.read(cx).zoom - 1.0).abs() > 1e-2)
                });
                check!(zoomed_in, "QuickIdentifyZoomIn 放大舞台图像");

                fire(async_cx, handle, Box::new(QuickIdentifyCenterSubject));
                pump(async_cx, 120).await;
                fire(async_cx, handle, Box::new(QuickIdentifyZoomReset));
                pump(async_cx, 120).await;
                let reset_ok = async_cx.update(|cx| {
                    task_state
                        .read(cx)
                        .quick_identify_session
                        .as_ref()
                        .is_some_and(|sess| {
                            let s = sess.read(cx);
                            (s.zoom - 1.0).abs() < 1e-3 && s.pan == (0.0, 0.0)
                        })
                });
                check!(reset_ok, "QuickIdentifyZoomReset 复位适应窗口与零平移");

                let _ = async_cx.update(|cx| {
                    if let Some(session) = task_state.read(cx).quick_identify_session.clone() {
                        session.update(cx, |s, cx| {
                            s.set_classifier_mode(ClassifierMode::BioClipOnly, cx);
                        });
                    }
                });
                for _ in 0..80 {
                    pump(async_cx, 100).await;
                    let done = async_cx.update(|cx| {
                        task_state
                            .read(cx)
                            .quick_identify_session
                            .as_ref()
                            .is_some_and(|sess| !sess.read(cx).is_recognizing())
                    });
                    if done {
                        break;
                    }
                }
                let (mode_updated, mode_used_ok) = async_cx.update(|cx| {
                    let app = task_state.read(cx);
                    app.quick_identify_session
                        .as_ref()
                        .map(|sess| {
                            let s = sess.read(cx);
                            let used = s
                                .entries
                                .iter()
                                .find(|e| e.id == first_id)
                                .map(|e| e.classifier_mode_used);
                            (
                                s.classifier_mode == ClassifierMode::BioClipOnly,
                                used == Some(ClassifierMode::BioClipOnly),
                            )
                        })
                        .unwrap_or((false, false))
                });
                check!(
                    mode_updated && mode_used_ok,
                    "切换分类器模式为 BioClipOnly 并回写 classifier_mode_used"
                );

                // 5. 弹窗打开时拖入图片 -> 走快速识图，不切到导入窗
                let _ = async_cx.update(|cx| {
                    let _ = handle.update(cx, |_view, window, cx| {
                        handle_quick_identify_drop(
                            task_state.clone(),
                            vec![img2.clone()],
                            window,
                            cx,
                        );
                    });
                });
                pump(async_cx, 350).await;

                let (still_quick_dialog, count_after_drop) = async_cx.update(|cx| {
                    let app = task_state.read(cx);
                    let cnt = app
                        .quick_identify_session
                        .as_ref()
                        .map(|sess| sess.read(cx).entries.len())
                        .unwrap_or(0);
                    (app.active_dialog == Some(ActiveDialog::QuickIdentify), cnt)
                });
                check!(
                    still_quick_dialog && count_after_drop == 2,
                    "快速识图弹窗打开时拖入图片直接加入识图历史且未切入导入窗"
                );

                // 等待后台识别收敛
                for _ in 0..80 {
                    pump(async_cx, 100).await;
                    let idle = async_cx.update(|cx| {
                        task_state
                            .read(cx)
                            .quick_identify_session
                            .as_ref()
                            .is_some_and(|sess| !sess.read(cx).is_recognizing())
                    });
                    if idle {
                        break;
                    }
                }

                // 6. 单项移除与清空历史 -> 入队 pending_drop_images 并在下一帧清空释放
                let queued_after_remove = async_cx.update(|cx| {
                    let sess = task_state.read(cx).quick_identify_session.clone().unwrap();
                    sess.update(cx, |s, cx| {
                        s.remove_entry(first_id);
                        cx.notify();
                        s.pending_drop_images.len()
                    })
                });
                check!(
                    queued_after_remove == 2,
                    "移除条目将 preview/thumb 两个 RenderImage 入队待释放"
                );
                pump(async_cx, 120).await;
                let (flushed_empty, remaining_after_remove) = async_cx.update(|cx| {
                    let sess = task_state.read(cx).quick_identify_session.clone().unwrap();
                    let s = sess.read(cx);
                    (s.pending_drop_images.is_empty(), s.entries.len())
                });
                check!(
                    flushed_empty && remaining_after_remove == 1,
                    "渲染帧自动刷新并清空 pending_drop_images"
                );

                // 7. Esc 关闭弹窗后历史仍保留，且主界面拖放走导入
                fire(async_cx, handle, Box::new(Escape));
                pump(async_cx, 200).await;

                let (closed_ok, hist_kept) = async_cx.update(|cx| {
                    let app = task_state.read(cx);
                    let cnt = app
                        .quick_identify_session
                        .as_ref()
                        .map(|sess| sess.read(cx).entries.len())
                        .unwrap_or(0);
                    (app.active_dialog.is_none(), cnt == 1)
                });
                check!(closed_ok && hist_kept, "Esc 关闭弹窗后临时历史仍保留");

                // 清空剩余历史并推进一帧验证 flush
                let _ = async_cx.update(|cx| {
                    let sess = task_state.read(cx).quick_identify_session.clone().unwrap();
                    sess.update(cx, |s, cx| {
                        s.clear_history();
                        cx.notify();
                    });
                });
                pump(async_cx, 100).await;

                // 主界面拖放走导入
                let _ = async_cx.update(|cx| {
                    let _ = handle.update(cx, |_view, window, cx| {
                        handle_external_drop(task_state.clone(), vec![img1.clone()], window, cx);
                    });
                });
                pump(async_cx, 250).await;
                let opened_import = async_cx.update(|cx| {
                    task_state.read(cx).active_dialog == Some(ActiveDialog::Import)
                });
                check!(opened_import, "主界面关闭快速识图时拖放保持走导入工作区");

                let _ = std::fs::remove_dir_all(&base_c);
                let _ = async_cx.update(|cx| cx.quit());
                if failures > 0 {
                    eprintln!("quick_identify_smoke: {failures} 项失败");
                    std::process::exit(1);
                }
                println!("quick_identify_smoke: 全部通过");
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
