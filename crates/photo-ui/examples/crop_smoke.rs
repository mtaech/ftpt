//! 无头冒烟：Lightroom 级无损裁切与拉直全链路回归（不碰真实照片与配置）。
//!
//! 跑法：
//!   XDG_CONFIG_HOME=/tmp/pt-crop-smoke xvfb-run -a \
//!     cargo run -p photo-ui --example crop_smoke
//! 全部通过退出码 0；失败退出码 1。

use std::path::Path;
use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, Bounds, MouseButton, Point, WindowBounds, WindowOptions, point, px, size,
};

use photo_domain::CropParams;
use photo_engine::crop::{constrain_crop_to_image, crop_corners_inside_image, rotate_crop_preserving_frame};
use photo_ui::actions::{
    CycleCropGuide, CycleCropOverlayVisibility, FlipCropGuideOrientation, FlipCropOrientation,
    FlipHorizontal, FlipVertical, ResetCrop, Rotate90Ccw, Rotate90Cw, ToggleCompare,
    ToggleCropAspectLock, Undo,
};
use photo_ui::image::source_file_of;
use photo_ui::model::crop::{CropGuideMode, CropOverlayVisibility, CropStageLayout};
use photo_ui::model::rel_path_of;
use photo_ui::state::{AppState, ViewMode, engine_ops};

async fn pump(async_cx: &mut gpui_kit::AsyncApp, ms: u64) {
    async_cx
        .background_executor()
        .timer(Duration::from_millis(ms))
        .await;
}

fn render_now(cx: &mut gpui_kit::AsyncApp, handle: gpui_kit::AnyWindowHandle) {
    let _ = cx.update(|cx| {
        let _ = handle.update(cx, |_view, window, cx| {
            window.render_frame(cx);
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
            .unwrap();
    });
}

fn fire(
    cx: &mut gpui_kit::AsyncApp,
    handle: gpui_kit::AnyWindowHandle,
    action: Box<dyn gpui_kit::Action>,
) {
    let _ = cx.update(|cx| {
        let _ = handle.update(cx, |_view, window, cx| {
            window.render_frame(cx);
            window.dispatch_action(action, cx);
            window.render_frame(cx);
        });
    });
}

fn has_rendered_box(cx: &mut gpui_kit::AsyncApp, handle: gpui_kit::AnyWindowHandle, id: &str) -> bool {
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

fn element_bounds(
    cx: &mut gpui_kit::AsyncApp,
    handle: gpui_kit::AnyWindowHandle,
    id: &str,
) -> Bounds<gpui_kit::Pixels> {
    cx.update(|cx| {
        handle
            .update(cx, |_view, window, cx| {
                window.render_frame(cx);
                window.find(id.to_string()).bounds()
            })
            .unwrap()
    })
}

fn drag_mouse(
    cx: &mut gpui_kit::AsyncApp,
    handle: gpui_kit::AnyWindowHandle,
    start: Point<gpui_kit::Pixels>,
    end: Point<gpui_kit::Pixels>,
    modifiers: gpui_kit::Modifiers,
    release: bool,
) {
    cx.update(|cx| {
        handle
            .update(cx, |_view, window, cx| {
                window.render_frame(cx);
                window.dispatch_event(
                    gpui_kit::PlatformInput::MouseMove(gpui_kit::MouseMoveEvent {
                        position: start,
                        pressed_button: None,
                        modifiers,
                    }),
                    cx,
                );
                window.dispatch_event(
                    gpui_kit::PlatformInput::MouseDown(gpui_kit::MouseDownEvent {
                        button: MouseButton::Left,
                        position: start,
                        modifiers,
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                let mid = point(
                    px((f32::from(start.x) + f32::from(end.x)) * 0.5),
                    px((f32::from(start.y) + f32::from(end.y)) * 0.5),
                );
                window.dispatch_event(
                    gpui_kit::PlatformInput::MouseMove(gpui_kit::MouseMoveEvent {
                        position: mid,
                        pressed_button: Some(MouseButton::Left),
                        modifiers,
                    }),
                    cx,
                );
                window.dispatch_event(
                    gpui_kit::PlatformInput::MouseMove(gpui_kit::MouseMoveEvent {
                        position: end,
                        pressed_button: Some(MouseButton::Left),
                        modifiers,
                    }),
                    cx,
                );
                if release {
                    window.dispatch_event(
                        gpui_kit::PlatformInput::MouseUp(gpui_kit::MouseUpEvent {
                            button: MouseButton::Left,
                            position: end,
                            modifiers,
                            click_count: 1,
                        }),
                        cx,
                    );
                }
                window.render_frame(cx);
            })
            .unwrap();
    });
}

fn write_bright_test_jpeg(path: &Path, w: u32, h: u32, tint: (u8, u8, u8)) {
    // 刻意保证全图每像素至少 >= 45，方便检测旋转/导出是否出现纯黑缺角
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        let wave = (((x / 8) + (y / 8)) % 45) as u8;
        image::Rgb([
            tint.0.saturating_add(wave).max(50),
            tint.1.saturating_add(wave).max(50),
            tint.2.saturating_add(wave).max(50),
        ])
    });
    img.save(path).expect("写裁切冒烟测试 JPEG 失败");
}

fn corners_non_black(img: &image::RgbImage) -> bool {
    let w = img.width();
    let h = img.height();
    let pts = [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)];
    pts.iter().all(|&(x, y)| {
        let p = img.get_pixel(x, y);
        p[0] > 15 || p[1] > 15 || p[2] > 15
    })
}

fn main() {
    photo_ui::app::prepare_headless_smoke();

    let root = std::env::temp_dir().join(format!("pt_crop_smoke_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let photos_dir = root.join("photos");
    let export_dir = root.join("export");
    let config_dir = root.join("config");
    std::fs::create_dir_all(&photos_dir).expect("建照片夹具目录失败");
    std::fs::create_dir_all(&export_dir).expect("建导出目录失败");

    // SAFETY: 进程初始化单线程阶段写入配置隔离目录
    unsafe {
        std::env::set_var("PHOTO_CONFIG_DIR", &config_dir);
    }

    let land_path = photos_dir.join("01_land.jpg");
    let port_path = photos_dir.join("02_port.jpg");
    write_bright_test_jpeg(&land_path, 1200, 800, (180, 110, 60));
    write_bright_test_jpeg(&port_path, 800, 1200, (60, 120, 180));

    let app = gpui_kit::application().with_assets(gpui_kit::assets::AllAssets);
    app.run(move |cx| {
        gpui_kit::component::init(cx);
        photo_ui::theme::apply(None, true, None, None, cx);
        AppState::register_keybindings(cx);

        let window_options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(1366.), px(820.)),
            })),
            titlebar: None,
            ..Default::default()
        };

        let photos_scan = photos_dir.clone();
        let export_out_dir = export_dir.clone();
        let open_task = cx.open_window(window_options, move |window, cx| {
            let state = cx.new(|cx| AppState::build(window, cx));
            let root_view = cx.new(|cx| gpui_kit::component::Root::new(state.clone(), window, cx));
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
                async_cx.update(|cx| {
                    engine_ops::start_scan(task_state.clone(), photos_scan.clone(), false, cx);
                });
                for _ in 0..200 {
                    pump(async_cx, 25).await;
                    if !read_state!(|s: &AppState| s.is_scanning) {
                        break;
                    }
                }
                pump(async_cx, 400).await;

                let count = read_state!(|s: &AppState| s.items.len());
                check!(format!("扫描夹具 2 张照片（实际 {count}）"), count == 2);
                if count != 2 {
                    std::process::exit(1);
                }

                // 选中第 0 张 1200×800 横图并确保预览/调整控件初始化
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.select_single(0);
                        s.view_mode = ViewMode::Preview;
                        cx.notify();
                    });
                });
                pump(async_cx, 400).await;
                render_now(async_cx, handle);

                // ── 1. R 键进裁切、Esc 退出、Shift+R 进主体校核 ──
                key(async_cx, handle, "r");
                pump(async_cx, 120).await;
                check!("R 键进入 CropOverlay", read_state!(|s: &AppState| s.crop_mode));
                check!(
                    "裁切舞台 / 左上角读数 / 底部 HUD 已渲染",
                    has_rendered_box(async_cx, handle, "crop-stage-viewport")
                        && has_rendered_box(async_cx, handle, "crop-hud-readout")
                        && has_rendered_box(async_cx, handle, "crop-bottom-hud")
                );

                // 测试 O / Shift+O / H / X / A 快捷键
                fire(async_cx, handle, Box::new(CycleCropGuide));
                check!(
                    "O 键切换构图参考线",
                    read_state!(|s: &AppState| s.crop_guide == CropGuideMode::Grid)
                );
                fire(async_cx, handle, Box::new(FlipCropGuideOrientation));
                check!(
                    "Shift+O 切换参考线方向",
                    read_state!(|s: &AppState| s.crop_guide_orientation == 1)
                );
                fire(async_cx, handle, Box::new(CycleCropOverlayVisibility));
                check!(
                    "H 键循环参考线显隐策略",
                    read_state!(|s: &AppState| s.crop_guide_visibility == CropOverlayVisibility::Auto)
                );
                fire(async_cx, handle, Box::new(CycleCropOverlayVisibility));
                fire(async_cx, handle, Box::new(CycleCropOverlayVisibility));

                fire(async_cx, handle, Box::new(FlipCropOrientation));
                let after_flip_dim = read_state!(|s: &AppState| s.crop_draft.output_dimensions(1200, 800));
                check!(
                    format!("X 键互换裁切框横竖方向（{after_flip_dim:?}）"),
                    after_flip_dim.1 > after_flip_dim.0
                );
                fire(async_cx, handle, Box::new(ResetCrop));
                pump(async_cx, 100).await;

                // 退出裁切并测试 Shift+R 进主体校核不冲突
                key(async_cx, handle, "escape");
                pump(async_cx, 100).await;
                check!("Esc 退出裁切模式", !read_state!(|s: &AppState| s.crop_mode));

                key(async_cx, handle, "shift-r");
                pump(async_cx, 150).await;
                check!(
                    "Shift+R 打开主体校核而非进入裁切",
                    !read_state!(|s: &AppState| s.crop_mode)
                        && read_state!(|s: &AppState| s.subject_review_focus)
                );
                key(async_cx, handle, "escape");
                pump(async_cx, 150).await;

                // ── 2. 8 手柄拖拽（自由 / Alt 对称 / 角翻横竖 / 平移 / 框外旋转 / 拉直 / 90°翻转）──
                key(async_cx, handle, "r");
                pump(async_cx, 150).await;
                render_now(async_cx, handle);

                let vp = element_bounds(async_cx, handle, "crop-stage-viewport");
                let vw = f32::from(vp.size.width) as f64;
                let vh = f32::from(vp.size.height) as f64;
                let ox = f32::from(vp.origin.x) as f64;
                let oy = f32::from(vp.origin.y) as f64;

                let layout = CropStageLayout::compute((vw, vh), (1200, 800), &CropParams::default());
                let (rx, ry, rw, rh) = layout.crop_rect_px(&CropParams::default());

                // 解锁比例并拖右下角向内缩小
                fire(async_cx, handle, Box::new(ToggleCropAspectLock));
                drag_mouse(
                    async_cx,
                    handle,
                    point(px((ox + rx + rw) as f32), px((oy + ry + rh) as f32)),
                    point(
                        px((ox + rx + rw * 0.7) as f32),
                        px((oy + ry + rh * 0.7) as f32),
                    ),
                    Default::default(),
                    true,
                );
                let after_handle = read_state!(|s: &AppState| s.crop_draft);
                check!(
                    "右下角手柄拖拽成功缩小裁切框",
                    after_handle.right < 0.92 && after_handle.bottom < 0.92
                );

                // Alt 中心对称缩放右上角
                let l2 = CropStageLayout::compute((vw, vh), (1200, 800), &after_handle);
                let (r2x, r2y, r2w, _r2h) = l2.crop_rect_px(&after_handle);
                drag_mouse(
                    async_cx,
                    handle,
                    point(px((ox + r2x + r2w) as f32), px((oy + r2y) as f32)),
                    point(
                        px((ox + r2x + r2w - 40.0) as f32),
                        px((oy + r2y + 30.0) as f32),
                    ),
                    gpui_kit::Modifiers {
                        alt: true,
                        ..Default::default()
                    },
                    true,
                );
                let after_alt = read_state!(|s: &AppState| s.crop_draft);
                let center_before = (after_handle.left + after_handle.right) * 0.5;
                let center_after = (after_alt.left + after_alt.right) * 0.5;
                check!(
                    "Alt 拖拽保持中心对称锚定",
                    (center_after - center_before).abs() < 0.02
                );

                // 框内平移
                let l3 = CropStageLayout::compute((vw, vh), (1200, 800), &after_alt);
                let (r3x, r3y, r3w, r3h) = l3.crop_rect_px(&after_alt);
                drag_mouse(
                    async_cx,
                    handle,
                    point(px((ox + r3x + r3w * 0.5) as f32), px((oy + r3y + r3h * 0.5) as f32)),
                    point(
                        px((ox + r3x + r3w * 0.5 + 30.0) as f32),
                        px((oy + r3y + r3h * 0.5 + 20.0) as f32),
                    ),
                    Default::default(),
                    true,
                );
                let after_move = read_state!(|s: &AppState| s.crop_draft);
                check!(
                    "框内拖拽平移裁切框",
                    after_move.left > after_alt.left && after_move.top > after_alt.top
                );

                // Esc 优先取消未松手的拖拽，而不直接退出裁切模式
                let l4 = CropStageLayout::compute((vw, vh), (1200, 800), &after_move);
                drag_mouse(
                    async_cx,
                    handle,
                    point(px((ox + l4.center_x + 260.0) as f32), px((oy + l4.center_y) as f32)),
                    point(
                        px((ox + l4.center_x + 240.0) as f32),
                        px((oy + l4.center_y + 70.0) as f32),
                    ),
                    Default::default(),
                    false, // 故意不松手
                );
                check!(
                    "框外拖拽激活 Rotate 状态",
                    read_state!(|s: &AppState| s.crop_drag.is_rotating())
                );
                key(async_cx, handle, "escape");
                pump(async_cx, 120).await;
                check!(
                    "Esc 优先取消进行中旋转拖拽且保留在裁切模式",
                    read_state!(|s: &AppState| s.crop_mode && !s.crop_drag.is_active())
                );

                // 拉直尺：按住 Ctrl 划一条斜线并松手
                drag_mouse(
                    async_cx,
                    handle,
                    point(px((ox + l4.center_x - 100.0) as f32), px((oy + l4.center_y - 20.0) as f32)),
                    point(px((ox + l4.center_x + 100.0) as f32), px((oy + l4.center_y + 20.0) as f32)),
                    gpui_kit::Modifiers {
                        control: true,
                        ..Default::default()
                    },
                    true,
                );
                pump(async_cx, 450).await;
                let straightened = read_state!(|s: &AppState| s.crop_draft);
                check!(
                    format!("拉直尺划斜线生成非零角度 ({:.2}°)", straightened.angle),
                    straightened.angle.abs() > 5.0
                        && crop_corners_inside_image(&straightened, 1200, 800)
                );
                let has_render_canvas =
                    read_state!(|s: &AppState| s.crop_canvas_image.is_some());
                check!("旋转状态实时渲染出 BGRA RenderImage 画布", has_render_canvas);

                // Ctrl+Z 在裁切模式内只还原草稿
                key(async_cx, handle, "ctrl-z");
                pump(async_cx, 150).await;
                check!(
                    "裁切模式内 Ctrl+Z 还原草稿到会话初始值",
                    read_state!(|s: &AppState| s.crop_mode && s.crop_draft == CropParams::default())
                );

                // 测试 90° 旋转与翻转
                fire(async_cx, handle, Box::new(Rotate90Cw));
                fire(async_cx, handle, Box::new(FlipHorizontal));
                fire(async_cx, handle, Box::new(FlipVertical));
                let xform = read_state!(|s: &AppState| s.crop_draft);
                check!(
                    "90°旋转与水平/垂直翻转生效",
                    xform.quarter_turns == 1 && xform.flip_h && xform.flip_v
                );
                fire(async_cx, handle, Box::new(Rotate90Ccw));
                fire(async_cx, handle, Box::new(ResetCrop));
                pump(async_cx, 100).await;

                // ── 3. 应用斜角+画幅裁切并 Enter 确认 → DB/缩略图/导出/剪贴板/对比全链路 ──
                let target_crop = rotate_crop_preserving_frame(
                    &CropParams {
                        left: 0.10,
                        top: 0.08,
                        right: 0.85,
                        bottom: 0.88,
                        angle: 0.0,
                        quarter_turns: 0,
                        flip_h: false,
                        flip_v: false,
                        aspect_locked: true,
                        aspect_ratio: Some(0.8),
                    },
                    -8.5,
                    1200,
                    800,
                );
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.apply_crop_edit(target_crop, false, true, None, cx);
                    });
                });
                pump(async_cx, 250).await;
                render_now(async_cx, handle);

                // Enter 确认裁切并落库
                key(async_cx, handle, "enter");
                pump(async_cx, 600).await;
                render_now(async_cx, handle);

                check!("Enter 确认并退出裁切模式", !read_state!(|s: &AppState| s.crop_mode));
                let db_crop_0 = async_cx.update(|cx| {
                    let s = task_state.read(cx);
                    let db = s.folder_db.as_ref()?;
                    let dir = s.current_dir.as_ref()?;
                    let rel = rel_path_of(dir, Path::new(&s.items[0].primary_path))?;
                    db.get_adjustments(&rel).ok().flatten().map(|p| p.crop)
                });
                check!(
                    "确认裁切持久化进 folder_db",
                    db_crop_0 == Some(target_crop)
                );
                let (meta_has_crop, meta_hash, cached_thumb) = read_state!(|s: &AppState| {
                    let m = &s.items[0];
                    (
                        m.has_crop,
                        m.crop_hash,
                        s.cropped_thumbs.get(&m.primary_path).cloned(),
                    )
                });
                check!(
                    "确认后 items[0].has_crop 与 cropped_thumbs 缩略图就绪",
                    meta_has_crop
                        && meta_hash != 0
                        && cached_thumb
                            .as_ref()
                            .is_some_and(|(h, p, _)| *h == meta_hash && p.is_file())
                );

                // 切换网格 / 双图对比视图无 panic 渲染
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.view_mode = ViewMode::Grid;
                        cx.notify();
                    });
                });
                render_now(async_cx, handle);
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.view_mode = ViewMode::Preview;
                        cx.notify();
                    });
                });
                fire(async_cx, handle, Box::new(ToggleCompare));
                pump(async_cx, 200).await;
                render_now(async_cx, handle);
                fire(async_cx, handle, Box::new(ToggleCompare));

                // 验证导出渲染精确尺寸且四角非黑
                let (exp_w, exp_h) = target_crop.output_dimensions(1200, 800);
                let src0 = read_state!(|s: &AppState| source_file_of(&s.items[0])).unwrap();
                let params0 = read_state!(|s: &AppState| s.adjust);
                let export_file = export_out_dir.join("cropped_out.jpg");
                photo_engine::convert::export_adjusted(&src0, &params0, &export_file)
                    .expect("导出裁切图失败");
                let exported_rgb = image::open(&export_file).expect("读取导出图失败").to_rgb8();
                check!(
                    format!(
                        "导出裁切成品尺寸精确（预期 {}×{}, 实际 {}×{}）且四角无黑边",
                        exp_w,
                        exp_h,
                        exported_rgb.width(),
                        exported_rgb.height()
                    ),
                    exported_rgb.width() == exp_w
                        && exported_rgb.height() == exp_h
                        && corners_non_black(&exported_rgb)
                );

                // 验证非中性裁切剪贴板烘焙路径
                let baked_clip =
                    photo_engine::convert::bake_rgb8(&src0, &params0, None).expect("剪贴板烘焙失败");
                check!(
                    "剪贴板烘焙输出精确裁切尺寸且四角无黑边",
                    baked_clip.width() == exp_w
                        && baked_clip.height() == exp_h
                        && corners_non_black(&baked_clip)
                );

                // ── 4. 决策 A4：色调与裁切彻底分离 ──
                // 给第 0 张叠加 +0.9 EV 色调，给第 1 张设 -0.6 EV 色调和 1:1 裁切
                let crop_1 = CropParams {
                    left: 0.10,
                    top: 0.25,
                    right: 0.90,
                    bottom: 0.78,
                    angle: 0.0,
                    quarter_turns: 0,
                    flip_h: false,
                    flip_v: false,
                    aspect_locked: true,
                    aspect_ratio: Some(1.0),
                }
                .sanitized();
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        let p0 = s.items[0].primary_path.clone();
                        let p1 = s.items[1].primary_path.clone();
                        let mut a0 = s.adjust.with_crop(target_crop);
                        a0.exposure = 0.9;
                        engine_ops::persist_adjustments(s, &p0, &a0);
                        s.adjust = a0;

                        let mut a1 = photo_domain::AdjustParams::default().with_crop(crop_1);
                        a1.exposure = -0.6;
                        engine_ops::persist_adjustments(s, &p1, &a1);
                        s.items[1].has_adjustments = true;
                        s.items[1].has_crop = true;
                        s.items[1].crop_hash = crop_1.cache_hash();

                        // 选中 0 复制调整（色调）、再切 1 粘贴调整
                        s.copy_adjustments();
                        s.select_single(1);
                        cx.notify();
                    });
                });
                pump(async_cx, 120).await;
                render_now(async_cx, handle);
                async_cx.update(|cx| {
                    let _ = handle.update(cx, |_view, window, cx| {
                        task_state.update(cx, |s, cx| {
                            s.paste_adjustments(window, cx);
                        });
                    });
                });
                pump(async_cx, 250).await;

                let (exp_after_tone_paste, crop_after_tone_paste) = read_state!(|s: &AppState| {
                    (s.adjust.exposure, s.adjust.crop)
                });
                check!(
                    "Ctrl+Shift+C/V 仅粘贴色调且完整保留目标图自身裁切",
                    (exp_after_tone_paste - 0.9).abs() < 0.05 && crop_after_tone_paste == crop_1
                );

                // 复制 0 的裁切 → 粘贴到 1：只替换裁切且按 800×1200 无黑边约束，保留 1 的曝光
                async_cx.update(|cx| {
                    task_state.update(cx, |s, _| {
                        s.select_single(0);
                    });
                });
                pump(async_cx, 120).await;
                render_now(async_cx, handle);
                async_cx.update(|cx| {
                    task_state.update(cx, |s, cx| {
                        s.copy_crop();
                        s.select_single(1);
                        cx.notify();
                    });
                });
                pump(async_cx, 120).await;
                render_now(async_cx, handle);
                async_cx.update(|cx| {
                    let _ = handle.update(cx, |_view, window, cx| {
                        task_state.update(cx, |s, cx| {
                            s.paste_crop(Some(window), cx);
                        });
                    });
                });
                pump(async_cx, 300).await;

                let expected_constrained_1 = constrain_crop_to_image(&target_crop, 800, 1200);
                let (exp_after_crop_paste, crop_after_crop_paste) = read_state!(|s: &AppState| {
                    (s.adjust.exposure, s.adjust.crop)
                });
                check!(
                    "复制/粘贴裁切仅覆盖裁切且按目标画幅施加无黑边约束（保留目标色调）",
                    (exp_after_crop_paste - 0.9).abs() < 0.05
                        && crop_after_crop_paste == expected_constrained_1
                        && crop_corners_inside_image(&crop_after_crop_paste, 800, 1200)
                );

                // Ctrl+Z 撤销粘贴裁切 → 回到 crop_1，不触发重扫
                fire(async_cx, handle, Box::new(Undo));
                pump(async_cx, 250).await;
                check!(
                    "Ctrl+Z 撤销裁切恢复原裁切且不重扫",
                    read_state!(|s: &AppState| s.items.len() == 2 && s.adjust.crop == crop_1)
                );

                // ── 5. 浅色主题下验证裁切舞台与右栏面板渲染零异常 ──
                async_cx.update(|cx| {
                    photo_ui::theme::apply(None, false, None, None, cx);
                });
                key(async_cx, handle, "r");
                pump(async_cx, 150).await;
                check!(
                    "浅色主题进入裁切并渲染舞台与面板区块",
                    has_rendered_box(async_cx, handle, "crop-stage-viewport")
                        && has_rendered_box(async_cx, handle, "crop-panel-section")
                );

                let _ = std::fs::remove_dir_all(&root);
                if failures == 0 {
                    println!("PASS: crop_smoke 全部检查通过");
                    std::process::exit(0);
                } else {
                    eprintln!("FAIL: crop_smoke 共 {failures} 项失败");
                    std::process::exit(1);
                }
            })
            .detach();

            root_view
        });
        cx.spawn(async move |_: &mut gpui_kit::AsyncApp| {
            open_task.await.expect("打开窗口失败");
        })
        .detach();
    });
}
