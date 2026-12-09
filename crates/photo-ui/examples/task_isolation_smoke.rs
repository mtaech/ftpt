//! 任务隔离冒烟：旧缩略图入口、重复识别入口、换目录取消及扫描结果归属。
//! 自建素材并隔离配置；不需要识别模型。
//! 用法：xvfb-run -a cargo run -p photo-ui --example task_isolation_smoke

use gpui_kit::{AppContext as _, WindowOptions};
use photo_ui::state::{AppState, engine_ops};
use std::sync::atomic::Ordering;
use std::time::Duration;

async fn pump(cx: &mut gpui_kit::AsyncApp, ms: u64) {
    cx.background_executor()
        .timer(Duration::from_millis(ms))
        .await;
}

fn main() {
    photo_ui::app::prepare_headless_smoke();
    let root = std::env::temp_dir().join(format!("pt_task_isolation_{}", std::process::id()));
    let a = root.join("a");
    let b = root.join("b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    // 配置只写本次测试的目录，不读用户的最近目录或全局索引。
    unsafe {
        std::env::set_var("PHOTO_CONFIG_DIR", root.join("config"));
        std::env::set_var("PHOTO_DATA_DIR", root.join("missing-assets"));
    }
    image::RgbImage::new(64, 48).save(a.join("a.jpg")).unwrap();
    image::RgbImage::new(64, 48).save(b.join("b.jpg")).unwrap();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::component::init(cx);
            photo_ui::theme::apply(None, false, None, None, cx);
            let open_task = cx.open_window(WindowOptions::default(), move |window, cx| {
                let state = cx.new(|cx| AppState::build(window, cx));
                state.update(cx, |s, _| s.global_db = None);
                let task = state.clone();
                cx.spawn(async move |cx: &mut gpui_kit::AsyncApp| {
                    let mut failures = 0;
                    macro_rules! check {
                        ($name:expr, $value:expr) => {
                            if $value {
                                println!("OK: {}", $name);
                            } else {
                                eprintln!("FAIL: {}", $name);
                                failures += 1;
                            }
                        };
                    }
                    cx.update(|cx| engine_ops::start_scan(task.clone(), b.clone(), false, cx));
                    for _ in 0..100 {
                        pump(cx, 25).await;
                        if cx.update(|cx| {
                            !task.read(cx).is_scanning && task.read(cx).items.len() == 1
                        }) {
                            break;
                        }
                    }
                    check!(
                        "素材目录扫描成功",
                        cx.update(|cx| task.read(cx).items.len() == 1)
                    );

                    // 旧扫描结束后仍会调用缩略图入口；入口本身必须拒绝旧代际。
                    let old = cx.update(|cx| task.read(cx).scan_generation.wrapping_sub(1));
                    cx.update(|cx| {
                        task.update(cx, |s, _| {
                            s.thumb_done = 41;
                            s.thumb_total = 42;
                        });
                        engine_ops::start_thumb_pipeline(task.clone(), old, cx);
                    });
                    check!(
                        "旧缩略图入口不改新任务计数",
                        cx.update(|cx| {
                            let s = task.read(cx);
                            s.thumb_done == 41 && s.thumb_total == 42
                        })
                    );

                    // 第二次启动应当是 no-op，不能把第一批的 busy 标记清掉。
                    cx.update(|cx| {
                        task.update(cx, |s, _| {
                            s.is_recognizing = true;
                            s.recognize_done = 7;
                            s.recognize_total = 9;
                        });
                        engine_ops::start_recognition(task.clone(), false, false, cx);
                    });
                    check!(
                        "重复识别入口保留原任务",
                        cx.update(|cx| {
                            let s = task.read(cx);
                            s.is_recognizing && s.recognize_done == 7 && s.recognize_total == 9
                        })
                    );

                    let token = cx.update(|cx| {
                        task.update(cx, |s, _| {
                            s.is_recognizing = true;
                            s.region_recognizing = true;
                            s.recognize_cancel.clone()
                        })
                    });
                    cx.update(|cx| engine_ops::start_scan(task.clone(), a.clone(), false, cx));
                    check!("新扫描取消旧批量识别", token.load(Ordering::Relaxed));
                    check!(
                        "新扫描清理旧识别状态",
                        cx.update(|cx| {
                            let s = task.read(cx);
                            !s.is_recognizing && !s.region_recognizing && s.recognize_total == 0
                        })
                    );
                    // 同一轮连续打开 A/B，最终结果只能属于 B。
                    cx.update(|cx| engine_ops::start_scan(task.clone(), b.clone(), false, cx));
                    for _ in 0..100 {
                        pump(cx, 25).await;
                        if cx.update(|cx| !task.read(cx).is_scanning) {
                            break;
                        }
                    }
                    check!(
                        "连续切目录最终只显示 B",
                        cx.update(|cx| {
                            let s = task.read(cx);
                            s.current_dir.as_ref() == Some(&b)
                                && s.items.len() == 1
                                && s.items[0].primary_path == b.join("b.jpg").to_string_lossy()
                        })
                    );
                    // 把识别器槽位锁住，确定性地延迟模型装配失败；随后重扫同一个目录。
                    // 路径未变也必须拒绝旧代际的错误，否则会覆盖新任务提示。
                    let slot = cx.update(|cx| task.read(cx).recognizer.clone());
                    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
                    let (release_tx, release_rx) = std::sync::mpsc::channel();
                    let holder = std::thread::spawn(move || {
                        let _guard = slot.lock();
                        ready_tx.send(()).unwrap();
                        let _ = release_rx.recv();
                    });
                    ready_rx.recv().unwrap();
                    cx.update(|cx| {
                        task.update(cx, |s, _| s.is_recognizing = false);
                        engine_ops::start_recognition(task.clone(), false, true, cx);
                    });
                    // 让真实 worker 进入装配入口，而不是只在测试中伪造完成事件。
                    pump(cx, 30).await;
                    cx.update(|cx| engine_ops::start_scan(task.clone(), b.clone(), false, cx));
                    for _ in 0..100 {
                        pump(cx, 25).await;
                        if cx.update(|cx| !task.read(cx).is_scanning) {
                            break;
                        }
                    }
                    cx.update(|cx| task.update(cx, |s, _| s.set_status_message("新代际提示")));
                    release_tx.send(()).unwrap();
                    holder.join().unwrap();
                    pump(cx, 600).await;
                    check!(
                        "旧识别失败不覆盖同目录新代际提示",
                        cx.update(|cx| {
                            task.read(cx)
                                .status_message
                                .as_ref()
                                .map(|(m, _)| m.as_str())
                                == Some("新代际提示")
                        })
                    );
                    println!(
                        "任务隔离冒烟：{failures} 项失败；素材保留在 {}",
                        root.display()
                    );
                    std::process::exit(if failures == 0 { 0 } else { 1 });
                })
                .detach();
                cx.new(|cx| gpui_kit::component::Root::new(state, window, cx))
            });
            cx.spawn(async move |_: &mut gpui_kit::AsyncApp| {
                open_task.await.expect("打开窗口失败");
            })
            .detach();
        });
}
