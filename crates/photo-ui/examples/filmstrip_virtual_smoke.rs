//! 胶片条虚拟化回归：1000 张的真实窗口、有限元素、键盘定位、滚轮和点击。
//! 用法：xvfb-run -a cargo run -p photo-ui --example filmstrip_virtual_smoke
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Bounds, Role, WindowBounds, WindowOptions, point, px, size};
use photo_domain::CaptureMeta;
use photo_ui::state::{AppState, ViewMode};
use std::time::Duration;

async fn pump(cx: &mut gpui_kit::AsyncApp) {
    cx.background_executor()
        .timer(Duration::from_millis(250))
        .await;
}
fn main() {
    photo_ui::app::prepare_headless_smoke();
    let root = std::env::temp_dir().join(format!("pt_filmstrip_virtual_{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    unsafe {
        std::env::set_var("PHOTO_CONFIG_DIR", root.join("config"));
        // AppState::build 会先打开全局索引，必须在构造前隔离数据根，而不是事后设 None。
        std::env::set_var("PHOTO_DATA_DIR", root.join("isolated-data-root"));
    }
    let template = root.join("photo_0000.jpg");
    image::RgbImage::new(48, 36).save(&template).unwrap();
    for i in 1..1000 {
        std::fs::copy(&template, root.join(format!("photo_{i:04}.jpg"))).unwrap();
    }
    let captures = photo_engine::scanner::scan_directory(&root, &Default::default(), None).unwrap();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::component::init(cx);
            photo_ui::theme::apply(None, false, None, None, cx);
            AppState::register_keybindings(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: point(px(0.), px(0.)),
                    size: size(px(1280.), px(800.)),
                })),
                ..Default::default()
            };
            let open_task = cx.open_window(options, move |window, cx| {
                let state = cx.new(|cx| AppState::build(window, cx));
                state.update(cx, |s, _| {
                    s.global_db = None;
                    s.current_dir = Some(root.clone());
                    s.items = captures
                        .iter()
                        .enumerate()
                        .map(|(i, c)| CaptureMeta::from_capture(c, i))
                        .collect();
                    s.image_manager.set_cache_dir(Some(root.join("cache")));
                    s.recompute_pipeline();
                    s.select_single(0);
                    s.view_mode = ViewMode::Preview;
                });
                photo_ui::app::focus_root(&state, window, cx);
                let task = state.clone();
                let handle = window.window_handle();
                cx.spawn(async move |cx: &mut gpui_kit::AsyncApp| {
                    let mut failures = 0;
                    macro_rules! check {
                        ($name:expr, $value:expr) => {
                            if $value {
                                println!("OK: {}", $name);
                            } else {
                                failures += 1;
                                eprintln!("FAIL: {}", $name);
                            }
                        };
                    }
                    pump(cx).await;
                    let facts = cx.update(|cx| {
                        handle
                            .update(cx, |_view, window, _cx| {
                                let nodes = gpui_kit::base::test_support::snapshots(window)
                                    .iter()
                                    .filter(|s| s.role() == Some(Role::ListItem))
                                    .count();
                                (
                                    nodes,
                                    window.try_find(("filmstrip-thumb", 999usize)).is_none(),
                                    window
                                        .find("filmstrip-list")
                                        .label()
                                        .unwrap_or_default()
                                        .to_string(),
                                )
                            })
                            .unwrap()
                    });
                    check!(
                        format!("1000 张只渲染有限胶片项（{} 项）", facts.0),
                        facts.0 > 0 && facts.0 < 40
                    );
                    check!("远处第 1000 项未创建", facts.1);
                    check!(
                        "列表仍报告完整照片数量",
                        facts.2 == photo_ui::model::filmstrip_label(1000)
                    );
                    cx.update(|cx| {
                        handle
                            .update(cx, |_view, window, cx| window.press("right", cx))
                            .unwrap()
                    });
                    pump(cx).await;
                    check!(
                        "真实方向键切到下一张",
                        cx.update(|cx| task.read(cx).primary_selected_index() == Some(1))
                    );
                    cx.update(|cx| {
                        task.update(cx, |s, cx| {
                            s.select_single(999);
                            cx.notify();
                        })
                    });
                    pump(cx).await;
                    let last = cx.update(|cx| {
                        handle
                            .update(cx, |_view, window, _cx| {
                                window
                                    .try_find(("filmstrip-thumb", 999usize))
                                    .is_some_and(|s| s.visible() && s.selected() == Some(true))
                            })
                            .unwrap()
                    });
                    check!("切到末尾后虚拟项出现且可见", last);
                    let before = cx.update(|cx| task.read(cx).filmstrip_scroll.offset().x);
                    cx.update(|cx| {
                        handle
                            .update(cx, |_view, window, cx| {
                                window.scroll(
                                    "filmstrip-list",
                                    gpui_kit::ScrollDelta::Pixels(point(px(350.), px(0.))),
                                    cx,
                                );
                            })
                            .unwrap()
                    });
                    pump(cx).await;
                    let after = cx.update(|cx| task.read(cx).filmstrip_scroll.offset().x);
                    check!("真实横向滚轮能回滚且不被当前选择拉回", after > before);

                    // ── 普通滚轮（不按 Shift）：只有纵向增量，也要滚得动胶片条 ──
                    // 用户报「单张视图底部的缩略图列表，我希望能鼠标滚轮滚动，不要加 shift」：
                    // h_virtual_list 内部 lock_scroll_axis() 锁死滚动轴，纵向增量被丢掉，
                    // 只有平台把 Shift+滚轮换成 delta.x 时才动。视图在外层容器上补了映射。
                    cx.update(|cx| {
                        task.update(cx, |s, _cx| {
                            s.filmstrip_scroll.set_offset(point(px(0.), px(0.)));
                        })
                    });
                    pump(cx).await;
                    let vertical_before =
                        cx.update(|cx| f32::from(task.read(cx).filmstrip_scroll.offset().x));
                    cx.update(|cx| {
                        handle
                            .update(cx, |_view, window, cx| {
                                window.scroll(
                                    "filmstrip-list",
                                    gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-300.))),
                                    cx,
                                );
                            })
                            .unwrap()
                    });
                    pump(cx).await;
                    let vertical_after =
                        cx.update(|cx| f32::from(task.read(cx).filmstrip_scroll.offset().x));
                    check!(
                        format!(
                            "不加 Shift 的纵向滚轮滚胶片条（{vertical_before:.0} → {vertical_after:.0}）"
                        ),
                        (vertical_after - (vertical_before - 300.0)).abs() < 2.0
                    );

                    // 滚到两端要钳住（set_offset 自己不钳，得由我们钳）
                    cx.update(|cx| {
                        handle
                            .update(cx, |_view, window, cx| {
                                window.scroll(
                                    "filmstrip-list",
                                    gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-1_000_000.))),
                                    cx,
                                );
                            })
                            .unwrap()
                    });
                    pump(cx).await;
                    let (right_edge, max_x) = cx.update(|cx| {
                        let s = task.read(cx);
                        (
                            f32::from(s.filmstrip_scroll.offset().x),
                            f32::from(s.filmstrip_scroll.max_offset().x),
                        )
                    });
                    check!(
                        format!("滚轮滚到最右被钳在 max_offset（{right_edge:.0} / -{max_x:.0}）"),
                        max_x > 0.0 && (right_edge + max_x).abs() < 1.0
                    );
                    cx.update(|cx| {
                        handle
                            .update(cx, |_view, window, cx| {
                                window.scroll(
                                    "filmstrip-list",
                                    gpui_kit::ScrollDelta::Pixels(point(px(0.), px(1_000_000.))),
                                    cx,
                                );
                            })
                            .unwrap()
                    });
                    pump(cx).await;
                    let left_edge =
                        cx.update(|cx| f32::from(task.read(cx).filmstrip_scroll.offset().x));
                    check!(
                        format!("滚轮滚回最左被钳在 0（{left_edge:.0}）"),
                        left_edge.abs() < 1.0
                    );

                    cx.update(|cx| {
                        task.update(cx, |s, cx| {
                            s.select_single(0);
                            cx.notify();
                        })
                    });
                    pump(cx).await;
                    cx.update(|cx| {
                        handle
                            .update(cx, |_view, window, cx| {
                                window.click(("filmstrip-thumb", 1usize), cx)
                            })
                            .unwrap()
                    });
                    pump(cx).await;
                    check!(
                        "真实点击胶片项切图",
                        cx.update(|cx| task.read(cx).primary_selected_index() == Some(1))
                    );
                    println!("胶片条虚拟化：{failures} 项失败");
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
