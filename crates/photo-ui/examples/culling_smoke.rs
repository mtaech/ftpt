//! 筛片与浏览恢复端到端：真实设置点击/快捷键、去抖落盘、独立进程重开、失踪与统计跳转。
//! 用法：xvfb-run -a cargo run -p photo-ui --example culling_smoke（自建素材，配置/索引隔离）
use gpui_kit::InputEvent as _;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Bounds, Entity, WindowBounds, WindowOptions, point, px, size};
use photo_config::{BrowsePosition, BrowseView, StackMode};
use photo_domain::{BBox, ColorLabel, ImageFormat, Rating};
use photo_ui::state::{AppState, ViewMode, engine_ops};
use std::path::{Path, PathBuf};
use std::time::Duration;

async fn pump(cx: &mut gpui_kit::AsyncApp, ms: u64) {
    cx.background_executor()
        .timer(Duration::from_millis(ms))
        .await;
}
fn key(cx: &mut gpui_kit::AsyncApp, handle: gpui_kit::AnyWindowHandle, key: &'static str) {
    cx.update(|cx| {
        handle
            .update(cx, |_view, window, cx| {
                // dispatch_keystroke / TestWindowExt::press 只发 key-down；原生控件在 key-up 才激活。
                let stroke = gpui_kit::Keystroke::parse(key).unwrap();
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
            .update(cx, |_view, window, cx| window.click(id.to_string(), cx))
            .unwrap()
    });
}

/// 在元素上派发一次滚轮（指针先移到元素中心）——与 `TestWindowExt::scroll` 同一条平台输入路径。
fn wheel(
    cx: &mut gpui_kit::AsyncApp,
    handle: gpui_kit::AnyWindowHandle,
    id: &str,
    delta: gpui_kit::Point<gpui_kit::Pixels>,
) {
    cx.update(|cx| {
        handle
            .update(cx, |_view, window, cx| {
                window.scroll(id.to_string(), gpui_kit::ScrollDelta::Pixels(delta), cx)
            })
            .unwrap()
    })
}

/// 在**指定窗口坐标**派发滚轮（先移指针、再发事件，走真实 hit-test）——验证「以光标为锚点」。
fn wheel_at(
    cx: &mut gpui_kit::AsyncApp,
    handle: gpui_kit::AnyWindowHandle,
    position: gpui_kit::Point<gpui_kit::Pixels>,
    dy: f32,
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
                    gpui_kit::ScrollEvent {
                        position,
                        delta: gpui_kit::ScrollDelta::Pixels(point(px(0.), px(dy))),
                        ..Default::default()
                    }
                    .to_platform_input(),
                    cx,
                );
                window.render_frame(cx);
            })
            .unwrap()
    })
}
fn select(cx: &mut gpui_kit::AsyncApp, state: &Entity<AppState>, name: &str) {
    cx.update(|cx| {
        state.update(cx, |s, cx| {
            let index = s
                .items
                .iter()
                .position(|m| m.primary_path.ends_with(name))
                .expect("素材不存在");
            s.select_single(index);
            cx.notify();
        })
    });
}
fn primary(cx: &mut gpui_kit::AsyncApp, state: &Entity<AppState>) -> String {
    cx.update(|cx| {
        state
            .read(cx)
            .primary_selected_meta()
            .map(|m| m.display_name())
            .unwrap_or_default()
    })
}
async fn scan(cx: &mut gpui_kit::AsyncApp, state: &Entity<AppState>, dir: &Path, recursive: bool) {
    cx.update(|cx| engine_ops::start_scan(state.clone(), dir.into(), recursive, cx));
    for _ in 0..200 {
        pump(cx, 25).await;
        if cx.update(|cx| !state.read(cx).is_scanning) {
            break;
        }
    }
    pump(cx, 250).await;
}
fn fixture(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // 1600×1200：够大到「放大后溢出视口」，滚轮滚动才有意义（也是真实照片的量级）。
    image::RgbImage::from_fn(1600, 1200, |x, y| {
        image::Rgb([(x % 251) as u8, (y % 241) as u8, ((x ^ y) % 256) as u8])
    })
        .save(path)
        .unwrap();
}
fn main() {
    photo_ui::app::prepare_headless_smoke();
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let cold = args.first().is_some_and(|s| s == "--cold-check");
    let root = if cold {
        PathBuf::from(&args[1])
    } else {
        std::env::temp_dir().join(format!("pt_culling_{}", std::process::id()))
    };
    let photos = root.join("photos");
    let other = root.join("other");
    if !cold {
        for name in [
            "a.jpg",
            "a.png",
            "b.jpg",
            "b.png",
            "c.jpg",
            "sub/nested.jpg",
        ] {
            fixture(&photos.join(name));
        }
        fixture(&other.join("other.jpg"));
        fixture(&other.join("z_last.jpg"));
    }
    unsafe {
        std::env::set_var("PHOTO_CONFIG_DIR", root.join("config"));
        std::env::set_var("PHOTO_DATA_DIR", root.join("isolated-data-root"));
    }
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
                state.update(cx, |s, _| s.global_db = None);
                photo_ui::app::focus_root(&state, window, cx);
                let task = state.clone();
                let handle = window.window_handle();
                cx.spawn(async move |cx: &mut gpui_kit::AsyncApp| {
                    let mut failures = 0;
                    macro_rules! check {
                        ($name:expr,$condition:expr) => {
                            if $condition {
                                println!("OK: {}", $name);
                            } else {
                                eprintln!("FAIL: {}", $name);
                                failures += 1;
                            }
                        };
                    }
                    scan(cx, &task, &photos, false).await;
                    if cold {
                        check!("独立进程恢复嵌套照片", primary(cx, &task) == "nested.jpg");
                        check!(
                            "独立进程恢复 Preview 与递归范围",
                            cx.update(|cx| {
                                let s = task.read(cx);
                                s.view_mode == ViewMode::Preview && s.scan_recursive
                            })
                        );
                        std::process::exit(if failures == 0 { 0 } else { 1 });
                    }
                    check!(
                        "顶层扫描到五张素材",
                        cx.update(|cx| task.read(cx).items.len() == 5)
                    );
                    if cx.update(|cx| task.read(cx).items.len() != 5) {
                        std::process::exit(1);
                    }
                    select(cx, &task, "a.jpg");
                    cx.update(|cx| {
                        task.update(cx, |s, cx| {
                            s.view_mode = ViewMode::Preview;
                            cx.notify();
                        })
                    });
                    key(cx, handle, "3");
                    pump(cx, 150).await;
                    check!("默认关闭自动前进", primary(cx, &task) == "a.jpg");
                    key(cx, handle, "ctrl-,");
                    pump(cx, 250).await;
                    if let Some(path) = std::env::var_os("PHOTO_CULLING_SCREENSHOT") {
                        let status = std::process::Command::new("import")
                            .args(["-window", "root"])
                            .arg(path)
                            .status()
                            .unwrap();
                        assert!(status.success(), "窗口截图失败");
                    }
                    click(cx, handle, "auto-advance-after-mark");
                    pump(cx, 150).await;
                    check!(
                        "真实设置点击开启自动前进",
                        cx.update(|cx| task.read(cx).app_config.auto_advance_after_mark)
                    );
                    let config_path = root.join("config/config.toml");
                    check!(
                        "自动前进开关已落盘",
                        photo_config::load_config(&config_path)
                            .unwrap()
                            .auto_advance_after_mark
                    );
                    click(cx, handle, "close-settings");
                    pump(cx, 150).await;
                    key(cx, handle, "3");
                    pump(cx, 150).await;
                    check!(
                        "关闭设置后真实评分键仍有效并前进",
                        primary(cx, &task) == "a.png"
                            && cx.update(|cx| task
                                .read(cx)
                                .items
                                .iter()
                                .any(|m| m.primary_path.ends_with("a.jpg")
                                    && m.rating == Rating::Three))
                    );
                    select(cx, &task, "c.jpg");
                    key(cx, handle, "5");
                    pump(cx, 100).await;
                    check!("末尾不循环", primary(cx, &task) == "c.jpg");
                    select(cx, &task, "b.jpg");
                    key(cx, handle, "0");
                    pump(cx, 100).await;
                    check!("清除评分不前进", primary(cx, &task) == "b.jpg");
                    cx.update(|cx| {
                        task.update(cx, |s, cx| {
                            s.app_config.stack_mode = StackMode::ByFileName;
                            s.recompute_pipeline();
                            cx.notify();
                        })
                    });
                    cx.update(|cx| {
                        task.update(cx, |s, cx| {
                            s.view_mode = ViewMode::Grid;
                            cx.notify();
                        })
                    });
                    select(cx, &task, "b.jpg");
                    key(cx, handle, "e");
                    pump(cx, 100).await;
                    key(cx, handle, "left");
                    key(cx, handle, "g");
                    key(cx, handle, "5");
                    pump(cx, 150).await;
                    check!(
                        "自动前进保留下一组的非主格式且显示作用域一致",
                        cx.update(|cx| {
                            let s = task.read(cx);
                            let active = s.primary_selected_index();
                            s.primary_selected_meta()
                                .is_some_and(|m| m.primary_path.ends_with("b.png"))
                                && s.stack_groups
                                    .iter()
                                    .find(|g| g.members.contains(&active.unwrap_or(usize::MAX)))
                                    .is_some_and(|g| Some(g.active) == active)
                        })
                    );
                    cx.update(|cx| {
                        task.update(cx, |s, cx| {
                            s.recompute_pipeline();
                            s.view_mode = ViewMode::Preview;
                            cx.notify();
                        })
                    });
                    select(cx, &task, "a.png");
                    key(cx, handle, "4");
                    pump(cx, 150).await;
                    check!("堆叠内标记后跳到下一组", primary(cx, &task) == "b.jpg");
                    let a = cx.update(|cx| {
                        task.read(cx)
                            .items
                            .iter()
                            .position(|m| m.primary_path.ends_with("a.jpg"))
                            .unwrap()
                    });
                    cx.update(|cx| {
                        task.update(cx, |s, cx| {
                            s.toggle_select(a);
                            cx.notify();
                        })
                    });
                    key(cx, handle, "5");
                    pump(cx, 100).await;
                    check!(
                        "多选批量标记不前进、不丢选中",
                        cx.update(|cx| task.read(cx).selected_indices.len() == 2)
                            && primary(cx, &task) == "a.jpg"
                    );
                    check!(
                        "多选两张均标记五分并写入数据库",
                        cx.update(|cx| {
                            let s = task.read(cx);
                            let Some(db) = s.folder_db.as_ref() else {
                                return false;
                            };
                            ["a.jpg", "b.jpg"].iter().all(|name| {
                                s.items
                                    .iter()
                                    .find(|m| m.primary_path.ends_with(name))
                                    .is_some_and(|m| {
                                        m.rating == Rating::Five
                                            && db
                                                .get_xmp(Path::new(&m.primary_path))
                                                .ok()
                                                .flatten()
                                                .is_some_and(|x| x.rating() == Rating::Five)
                                    })
                            })
                        })
                    );
                    cx.update(|cx| {
                        task.update(cx, |s, cx| {
                            s.view_mode = ViewMode::Grid;
                            cx.notify();
                        })
                    });
                    select(cx, &task, "b.jpg");
                    key(cx, handle, "4");
                    pump(cx, 100).await;
                    check!("网格标记不自动前进", primary(cx, &task) == "b.jpg");
                    cx.update(|cx| {
                        task.update(cx, |s, cx| {
                            s.view_mode = ViewMode::Preview;
                            s.criteria = Default::default();
                            s.criteria.unflagged_filter = true;
                            for m in &mut s.items {
                                m.flag = None;
                            }
                            s.recompute_pipeline();
                            cx.notify();
                        })
                    });
                    select(cx, &task, "a.jpg");
                    key(cx, handle, "p");
                    pump(cx, 150).await;
                    check!(
                        "当前项被筛掉后仍从原下一组继续",
                        primary(cx, &task) == "b.jpg"
                    );
                    // 用户报：手动切图后，手动拖拽画出来的框还留在画面上。
                    select(cx, &task, "a.jpg");
                    cx.update(|cx| {
                        task.update(cx, |s, cx| {
                            s.view_mode = ViewMode::Preview;
                            s.region_bbox = Some(BBox::new(0.1, 0.1, 0.5, 0.5));
                            cx.notify();
                        })
                    });
                    key(cx, handle, "right");
                    pump(cx, 150).await;
                    check!(
                        "手动切图后框选叠加层消失",
                        cx.update(|cx| task.read(cx).region_bbox.is_none())
                            && primary(cx, &task) != "a.jpg"
                    );
                    // 单张视图的滚轮（用户两轮反馈的合并口径）：
                    //   ① 「不能用滚轮滚动图片」→ 当时把「有得滚就滚动」做成了优先平移；
                    //   ② 「放在图片上滚动不能舒畅放大缩小」→ 放大一格后图片必然溢出视口，
                    //      旧口径立刻改去平移，纯滚轮再也缩放不了（从 1:1 按 + 还会因哨兵
                    //      值算错反而缩小）。现在：**纵向滚轮 = 以光标为锚点连续缩放**，
                    //      横向分量（Shift+滚轮 / 触控板横向）= 平移。
                    select(cx, &task, "a.jpg");
                    cx.update(|cx| {
                        task.update(cx, |s, cx| {
                            s.view_mode = ViewMode::Preview;
                            s.preview_zoom = 1.0; // 适应窗口起步
                            s.preview_pan = (0.0, 0.0);
                            cx.notify();
                        })
                    });
                    pump(cx, 250).await;
                    let fit = cx.update(|cx| task.read(cx).preview_fit());
                    check!(
                        format!("预览视口与适应系数就绪（fit {fit:?}）"),
                        fit.is_some_and(|f| f > 0.0 && f <= 1.0)
                    );

                    // ── 普通纵向滚轮 = 缩放（不用按 Ctrl）：一格 ≈ +20% ──
                    wheel(cx, handle, "photo-preview-viewport", point(px(0.), px(150.)));
                    pump(cx, 150).await;
                    let (zoomed, pan_after_zoom) = cx.update(|cx| {
                        let s = task.read(cx);
                        (s.preview_zoom, s.preview_pan)
                    });
                    check!(
                        format!(
                            "普通滚轮（不按 Ctrl）放大：1.000 → {zoomed:.3}（光标在视口中心，平移 {:.1},{:.1}）",
                            pan_after_zoom.0, pan_after_zoom.1
                        ),
                        (zoomed - 1.2).abs() < 0.02
                            && pan_after_zoom.0.abs() < 1.0
                            && pan_after_zoom.1.abs() < 1.0
                    );
                    // 连续步进：触控板式小增量只涨几个百分点（旧口径一格固定 25%）
                    wheel(cx, handle, "photo-preview-viewport", point(px(0.), px(30.)));
                    pump(cx, 150).await;
                    let fine = cx.update(|cx| task.read(cx).preview_zoom);
                    check!(
                        format!("滚轮增量连续折算（{zoomed:.3} → {fine:.3}）"),
                        fine > zoomed + 0.02 && fine < zoomed + 0.06
                    );
                    // 反向滚轮缩回「适应窗口」：哨兵值吸附回 1.0，且不是硬跳
                    wheel(cx, handle, "photo-preview-viewport", point(px(0.), px(-180.)));
                    pump(cx, 150).await;
                    let back = cx.update(|cx| task.read(cx).preview_zoom);
                    check!(
                        format!("反向滚轮缩回适应窗口（{back:.3}）"),
                        (back - 1.0).abs() < 1e-9
                    );

                    // ── 光标锚点：非中心处滚轮，光标下的那个图像点不动 ──
                    for _ in 0..4 {
                        wheel(cx, handle, "photo-preview-viewport", point(px(0.), px(150.)));
                        pump(cx, 80).await;
                    }
                    let anchor_pos = cx.update(|cx| {
                        handle
                            .update(cx, |_view, window, _cx| {
                                let b = window.find("photo-preview-viewport").bounds();
                                point(
                                    b.origin.x + b.size.width * 0.28,
                                    b.origin.y + b.size.height * 0.30,
                                )
                            })
                            .unwrap()
                    });
                    let rect_before =
                        cx.update(|cx| task.read(cx).preview_image_rect.unwrap_or_default());
                    wheel_at(cx, handle, anchor_pos, 150.0);
                    pump(cx, 150).await;
                    let rect_after = cx.update(|cx| task.read(cx).preview_image_rect.unwrap_or_default());
                    let cursor_x = f32::from(anchor_pos.x) as f64;
                    let cursor_y = f32::from(anchor_pos.y) as f64;
                    let (before_u, after_u) = (
                        (
                            (cursor_x - rect_before.0) / rect_before.2,
                            (cursor_y - rect_before.1) / rect_before.3,
                        ),
                        (
                            (cursor_x - rect_after.0) / rect_after.2,
                            (cursor_y - rect_after.1) / rect_after.3,
                        ),
                    );
                    check!(
                        format!(
                            "滚轮以光标为锚点（图内归一化坐标 {:.3},{:.3} → {:.3},{:.3}）",
                            before_u.0, before_u.1, after_u.0, after_u.1
                        ),
                        rect_after.2 > rect_before.2 + 0.5
                            && (before_u.0 - after_u.0).abs() < 0.01
                            && (before_u.1 - after_u.1).abs() < 0.01
                    );

                    // ── 横向分量（Shift+滚轮 / 触控板横向）= 平移，不缩放 ──
                    let (zoom_before_pan, pan_before) = cx.update(|cx| {
                        let s = task.read(cx);
                        (s.preview_zoom, s.preview_pan)
                    });
                    wheel(cx, handle, "photo-preview-viewport", point(px(150.), px(0.)));
                    pump(cx, 150).await;
                    let (zoom_after_pan, pan_after) = cx.update(|cx| {
                        let s = task.read(cx);
                        (s.preview_zoom, s.preview_pan)
                    });
                    check!(
                        format!(
                            "横向滚轮仍然是平移（x {:.0} → {:.0}，缩放不变）",
                            pan_before.0, pan_after.0
                        ),
                        (pan_after.0 - pan_before.0).abs() > 1.0
                            && (zoom_after_pan - zoom_before_pan).abs() < 1e-9
                    );

                    // ── 1:1 哨兵：按 + 不再「越放越小」（旧实现落到 fit×1.25，大图反而缩）──
                    cx.update(|cx| {
                        task.update(cx, |s, cx| {
                            s.preview_zoom = 0.0; // 1:1
                            s.preview_pan = (0.0, 0.0);
                            cx.notify();
                        })
                    });
                    pump(cx, 200).await;
                    let fit_now = cx.update(|cx| task.read(cx).preview_fit().unwrap_or(1.0));
                    key(cx, handle, "=");
                    pump(cx, 150).await;
                    let after_plus = cx.update(|cx| task.read(cx).preview_zoom);
                    let abs_after = fit_now * photo_ui::model::effective_zoom(after_plus, fit_now);
                    check!(
                        format!(
                            "1:1 按 + 真的放大（绝对倍率 {abs_after:.3}，旧实现是 {:.3}）",
                            fit_now * 1.25
                        ),
                        (abs_after - 1.25).abs() < 0.01
                    );
                    // ── 白屏回归网：真原图是**另一张图源**，gpui 还要解一次码，这期间 img 什么都不画 ──
                    // 用户报「放大到一定程度白屏，过 2 秒才出 RAW 的解析图」。母版底座必须在：
                    // 适应窗口（画的就是母版）不该有底座；1:1（画原文件）必须有。
                    cx.update(|cx| {
                        task.update(cx, |s, cx| {
                            s.preview_zoom = 1.0; // 适应窗口：显示源就是母版
                            s.preview_pan = (0.0, 0.0);
                            cx.notify();
                        })
                    });
                    pump(cx, 250).await;
                    let backdrop_at_fit = cx.update(|cx| {
                        handle
                            .update(cx, |_view, window, _cx| {
                                window
                                    .try_find("preview-image-backdrop")
                                    .is_some_and(|s| s.visible())
                            })
                            .unwrap()
                    });
                    cx.update(|cx| {
                        task.update(cx, |s, cx| {
                            s.preview_zoom = 0.0; // 1:1：显示源换成原文件（要先解码）
                            s.preview_pan = (0.0, 0.0);
                            cx.notify();
                        })
                    });
                    pump(cx, 250).await;
                    let backdrop_at_one_to_one = cx.update(|cx| {
                        handle
                            .update(cx, |_view, window, _cx| {
                                window
                                    .try_find("preview-image-backdrop")
                                    .is_some_and(|s| s.visible())
                            })
                            .unwrap()
                    });
                    check!(
                        format!(
                            "原图/全分辨率帧下面垫着母版底座（适应 {backdrop_at_fit}，1:1 {backdrop_at_one_to_one}）"
                        ),
                        !backdrop_at_fit && backdrop_at_one_to_one
                    );
                    // ── JPG 的全分辨率回归网（用户报「你的 jpg 的解码不是全分辨率解码」）──
                    // 旧实现只有**正好**落在 1:1 哨兵（preview_zoom == 0.0）才切原文件，
                    // 而滚轮是 1.2× 一格的连续缩放，几乎不可能命中哨兵 → 2560 母版之上到
                    // 100% 之间的每一档看到的都是「放大的母版」（糊）。现在按**显示像素**
                    // 判断：超过 MASTER_SIZE(2560) 就切原文件。6×（≈4000px 显示宽）既不是
                    // 哨兵也超过母版，底座必须在（底座 ⟺ 显示源换成了另一张图）。
                    cx.update(|cx| {
                        task.update(cx, |s, cx| {
                            s.preview_zoom = 6.0;
                            s.preview_pan = (0.0, 0.0);
                            cx.notify();
                        })
                    });
                    pump(cx, 250).await;
                    let backdrop_over_master = cx.update(|cx| {
                        handle
                            .update(cx, |_view, window, _cx| {
                                window
                                    .try_find("preview-image-backdrop")
                                    .is_some_and(|s| s.visible())
                            })
                            .unwrap()
                    });
                    // 前提校验：显示宽真的超过母版了（不然这条是假绿）
                    let (zoom_now, disp_now) = cx.update(|cx| {
                        let s = task.read(cx);
                        (s.preview_zoom, s.preview_image_rect.map(|r| r.2).unwrap_or(0.0))
                    });
                    check!(
                        format!(
                            "JPG 放大超过母版（zoom={zoom_now:.1}，显示宽 {disp_now:.0} > 2560，且不是 1:1 哨兵）也切全分辨率原图：底座 {backdrop_over_master}"
                        ),
                        backdrop_over_master && disp_now > 2560.0 && zoom_now != 0.0
                    );
                    // 底座是带 id 的叠加层：滚轮 / 拖拽仍要落到视口（否则等于盖了层挡板的玻璃）
                    let disp_before = cx.update(|cx| {
                        task.read(cx).preview_image_rect.unwrap_or_default().2
                    });
                    wheel(cx, handle, "photo-preview-viewport", point(px(0.), px(-150.)));
                    pump(cx, 150).await;
                    let disp_after = cx.update(|cx| {
                        task.read(cx).preview_image_rect.unwrap_or_default().2
                    });
                    check!(
                        format!(
                            "底座在场时滚轮仍能缩放（显示宽 {disp_before:.0} → {disp_after:.0}）"
                        ),
                        disp_before > 0.0 && disp_after < disp_before - 1.0
                    );
                    cx.update(|cx| {
                        task.update(cx, |s, cx| {
                            s.criteria = Default::default();
                            s.recompute_pipeline();
                            cx.notify();
                        })
                    });
                    select(cx, &task, "c.jpg");
                    pump(cx, 650).await;
                    let cfg = photo_config::load_config(&config_path).unwrap();
                    check!(
                        "去抖后保存照片与预览模式",
                        cfg.browse_positions
                            .iter()
                            .any(|p| p.directory == photos.to_string_lossy()
                                && p.relative_path == "c.jpg"
                                && p.view == BrowseView::Preview)
                    );
                    key(cx, handle, "f5");
                    pump(cx, 800).await;
                    check!("F5 保持当前照片", primary(cx, &task) == "c.jpg");
                    std::fs::remove_file(photos.join("c.jpg")).unwrap();
                    key(cx, handle, "f5");
                    pump(cx, 800).await;
                    check!(
                        "保存路径失踪后回退可见首项",
                        cx.update(|cx| {
                            let s = task.read(cx);
                            s.primary_selected_index() == s.display_order.first().copied()
                        })
                    );
                    scan(cx, &task, &photos, true).await;
                    select(cx, &task, "nested.jpg");
                    pump(cx, 650).await;
                    scan(cx, &task, &other, false).await;
                    scan(cx, &task, &photos, false).await;
                    check!(
                        "重开目录恢复嵌套照片与视图范围",
                        primary(cx, &task) == "nested.jpg"
                            && cx.update(|cx| task.read(cx).scan_recursive)
                    );
                    let child = std::process::Command::new(std::env::current_exe().unwrap())
                        .arg("--cold-check")
                        .arg(&root)
                        .status()
                        .unwrap();
                    check!("独立冷启动进程真实恢复成功", child.success());
                    scan(cx, &task, &other, false).await;
                    cx.update(|cx| {
                        task.update(cx, |s, _| {
                            s.app_config
                                .browse_positions
                                .retain(|p| p.directory != photos.to_string_lossy());
                            s.app_config.browse_positions.insert(
                                0,
                                BrowsePosition::new(
                                    photos.to_string_lossy().into(),
                                    "a.jpg".into(),
                                    false,
                                    BrowseView::Grid,
                                ),
                            );
                            s.pending_select_path =
                                Some(photos.join("sub/nested.jpg").to_string_lossy().into());
                            s.view_mode = ViewMode::Preview;
                            s.criteria.format_filter = Some(ImageFormat::Png);
                        })
                    });
                    scan(cx, &task, &photos, false).await;
                    check!(
                        "统计跳转优先于旧位置和旧过滤",
                        primary(cx, &task) == "nested.jpg"
                            && cx.update(|cx| task.read(cx).view_mode == ViewMode::Preview)
                    );
                    cx.update(|cx| {
                        task.update(cx, |s, cx| {
                            s.criteria = Default::default();
                            s.recompute_pipeline();
                            cx.notify();
                        })
                    });
                    key(cx, handle, "ctrl-,");
                    pump(cx, 250).await;
                    click(cx, handle, "remember-browse-position");
                    pump(cx, 500).await;
                    let cfg = photo_config::load_config(&config_path).unwrap();
                    check!(
                        "关闭位置记忆清除内存和磁盘记录",
                        !cfg.remember_browse_position
                            && cfg.browse_positions.is_empty()
                            && cx.update(|cx| task.read(cx).app_config.browse_positions.is_empty())
                    );
                    let rating_before =
                        cx.update(|cx| task.read(cx).primary_selected_meta().map(|m| m.rating));
                    key(cx, handle, "3");
                    pump(cx, 100).await;
                    check!(
                        "设置中的数字键不修改背后照片",
                        cx.update(|cx| task.read(cx).primary_selected_meta().map(|m| m.rating))
                            == rating_before
                    );
                    key(cx, handle, "space");
                    pump(cx, 150).await;
                    check!(
                        "原生开关可用键盘重新开启记忆",
                        cx.update(|cx| task.read(cx).app_config.remember_browse_position)
                    );
                    key(cx, handle, "escape");
                    pump(cx, 150).await;
                    key(cx, handle, "6");
                    pump(cx, 100).await;
                    check!(
                        "Esc 关闭设置后色标快捷键回到照片",
                        cx.update(|cx| task
                            .read(cx)
                            .primary_selected_meta()
                            .is_some_and(|m| m.color_label == ColorLabel::Red))
                    );
                    scan(cx, &task, &photos, false).await;
                    cx.update(|cx| {
                        engine_ops::open_stats_photo(
                            task.clone(),
                            photos.to_string_lossy().into(),
                            "sub/nested.jpg".into(),
                            cx,
                        )
                    });
                    pump(cx, 650).await;
                    check!(
                        "真实统计入口同目录也能扫描并定位范围外照片",
                        primary(cx, &task) == "nested.jpg"
                            && cx.update(|cx| task.read(cx).scan_recursive)
                    );
                    scan(cx, &task, &photos, false).await;
                    cx.update(|cx| {
                        engine_ops::open_stats_photo(
                            task.clone(),
                            photos.to_string_lossy().into(),
                            "sub/nested.jpg".into(),
                            cx,
                        );
                        engine_ops::open_stats_photo(
                            task.clone(),
                            photos.to_string_lossy().into(),
                            "a.jpg".into(),
                            cx,
                        );
                    });
                    pump(cx, 650).await;
                    check!(
                        "真实统计入口连续同目录跳转保留最后一次选择",
                        primary(cx, &task) == "a.jpg"
                    );
                    // 同一 effect 内连续开 A/B，确定性验证旧跳转不能抢占 B 的保存位置。
                    cx.update(|cx| {
                        task.update(cx, |s, _| {
                            s.app_config
                                .browse_positions
                                .retain(|p| p.directory != other.to_string_lossy());
                            s.app_config.browse_positions.insert(
                                0,
                                BrowsePosition::new(
                                    other.to_string_lossy().into(),
                                    "z_last.jpg".into(),
                                    false,
                                    BrowseView::Grid,
                                ),
                            );
                            s.pending_select_path =
                                Some(photos.join("sub/nested.jpg").to_string_lossy().into());
                        });
                        engine_ops::start_scan(task.clone(), photos.clone(), false, cx);
                        engine_ops::start_scan(task.clone(), other.clone(), false, cx);
                    });
                    pump(cx, 650).await;
                    check!(
                        "改开目录取消旧跳转并恢复新目录记忆",
                        primary(cx, &task) == "z_last.jpg"
                    );
                    key(cx, handle, "ctrl-,");
                    pump(cx, 250).await;
                    cx.update(|cx| {
                        task.update(cx, |s, _| {
                            s.app_config
                                .browse_positions
                                .retain(|p| p.directory != photos.to_string_lossy());
                            s.app_config.browse_positions.insert(
                                0,
                                BrowsePosition::new(
                                    photos.to_string_lossy().into(),
                                    "b.jpg".into(),
                                    false,
                                    BrowseView::Grid,
                                ),
                            );
                        });
                        engine_ops::start_scan(task.clone(), photos.clone(), false, cx);
                        handle
                            .update(cx, |_view, window, cx| {
                                window.click("remember-browse-position", cx)
                            })
                            .unwrap();
                    });
                    pump(cx, 650).await;
                    check!(
                        "扫描途中关闭记忆不再恢复旧照片",
                        cx.update(|cx| {
                            let s = task.read(cx);
                            !s.app_config.remember_browse_position
                                && s.primary_selected_index() == s.display_order.first().copied()
                        })
                    );
                    click(cx, handle, "remember-browse-position");
                    click(cx, handle, "close-settings");
                    pump(cx, 200).await;
                    // 保存失败使用隔离配置路径的目录占位，不碰照片；随后恢复并验证可继续写入。
                    std::fs::rename(&config_path, root.join("config.previous.toml")).unwrap();
                    std::fs::create_dir(&config_path).unwrap();
                    select(cx, &task, "a.png");
                    pump(cx, 650).await;
                    check!(
                        "配置不可写时给真实保存错误",
                        cx.update(|cx| task
                            .read(cx)
                            .status_message
                            .as_ref()
                            .is_some_and(|(m, _)| m.starts_with("保存浏览设置失败")))
                    );
                    std::fs::remove_dir(&config_path).unwrap();
                    std::fs::rename(root.join("config.previous.toml"), &config_path).unwrap();
                    select(cx, &task, "b.jpg");
                    pump(cx, 650).await;
                    check!(
                        "恢复配置路径后能继续保存",
                        photo_config::load_config(&config_path)
                            .unwrap()
                            .browse_positions
                            .iter()
                            .any(|p| p.directory == photos.to_string_lossy()
                                && p.relative_path == "b.jpg")
                    );
                    println!("筛片与位置恢复：{failures} 项失败，素材 {}", root.display());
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
