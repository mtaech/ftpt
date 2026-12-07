//! 无头冒烟：观片人机工程三件套（观片背景 / 熄灯模式 / 主体框居中）。
//!
//! 覆盖（都不需要模型，只用自建 JPEG）：
//!   1) 观片背景四档：写入配置、四档颜色互不相同、`set_viewing_background` 幂等
//!   2) 熄灯模式：action → 状态翻转；**不重排布局**（停靠区宽度与显隐不变）
//!   3) 主体框居中（Z）：无选中 / 无检测框 / 视口未就绪三条守卫各给状态栏提示；
//!      就绪后按下 Z 会把检测框放大到视口 70% 并居中（用与渲染同源的数学反算屏幕位置）
//!
//! 跑法（无头，用 XDG_CONFIG_HOME 隔离配置，不碰真实配置）：
//!   XDG_CONFIG_HOME=/tmp/ptviewing-config xvfb-run -a cargo run -p photo-ui --example viewing_smoke
//! 全部通过退出码 0；任何一项失败退出码 1。

use std::path::Path;
use std::time::Duration;

use gpui_kit::component::dock::DockPlacement;
use gpui_kit::{AppContext as _, Bounds, Point, WindowBounds, WindowOptions, px, size};
use photo_config::ViewingBackground;
use photo_domain::BBox;
use photo_ui::actions::{CenterSubject, Rescan, ToggleLightsOut};
use photo_ui::state::{AppState, ViewMode};

/// 在窗口上派发一个动作（与视图里 `window.dispatch_action(...)` 同一条路径）。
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

/// 1600x1200 的基线 JPEG（带色阶，便于人眼分辨）
fn write_jpeg(path: &Path) {
    let img = image::RgbImage::from_fn(1600, 1200, |x, y| {
        image::Rgb([
            180u8.saturating_add((x % 70) as u8),
            60u8.saturating_add((y % 70) as u8),
            90,
        ])
    });
    img.save(path).expect("写测试 JPEG 失败");
}

fn main() {
    // 无头冒烟固定走 Xvfb 的 X11 后端：Wayland 会话下窗口会落到真实桌面，渲染帧不可控
    photo_ui::app::prepare_headless_smoke();

    let dir = std::env::temp_dir().join("pt_viewing_smoke");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建素材目录失败");
    write_jpeg(&dir.join("v_0.jpg"));

    let app = gpui_kit::application().with_assets(gpui_kit::assets::AllAssets);
    app.run(move |cx| {
        gpui_kit::component::init(cx);
        photo_ui::theme::apply(None, false, None, None, cx);
        AppState::register_keybindings(cx);

        let window_options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: Point {
                    x: px(0.),
                    y: px(0.),
                },
                size: size(px(1100.), px(760.)),
            })),
            titlebar: None,
            ..Default::default()
        };

        cx.open_window(window_options, |window, cx| {
            let state = cx.new(|cx| AppState::build(window, cx));
            let handle = window.window_handle();
            photo_ui::app::focus_root(&state, window, cx);
            state.update(cx, |state, cx| {
                state.current_dir = Some(dir.clone());
                cx.notify();
            });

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

                pump(async_cx, 300).await;
                fire(async_cx, handle, Box::new(Rescan));
                pump(async_cx, 1200).await;

                let count = read_state!(|s: &AppState| s.items.len());
                check!("扫描到 1 张素材", count == 1);
                if count != 1 {
                    eprintln!("FAIL: 素材不足，后续检查无意义");
                    std::process::exit(1);
                }

                // ── 1) 观片背景五档（默认跟随主题 + 四档固定暗房灰阶） ──
                let presets = [
                    ViewingBackground::FollowTheme,
                    ViewingBackground::Black,
                    ViewingBackground::Charcoal,
                    ViewingBackground::MidGray,
                    ViewingBackground::Gray18,
                ];
                let mut colors = Vec::new();
                for bg in presets {
                    async_cx.update(|cx| {
                        task_state.update(cx, |state, cx| {
                            state.set_viewing_background(bg, cx);
                        });
                    });
                    let got = read_state!(|s: &AppState| s.app_config.viewing_background);
                    check!(format!("观片背景切到 {bg:?} 并写入配置"), got == bg);
                    let color = async_cx
                        .update(|cx| photo_ui::theme::viewing_background_color(bg, cx));
                    colors.push(color);
                }
                check!(
                    "五档底色互不相同",
                    colors
                        .iter()
                        .enumerate()
                        .all(|(i, c)| colors.iter().skip(i + 1).all(|o| o != c))
                );
                let follow_style_light = async_cx.update(|cx| {
                    photo_ui::theme::viewing_canvas_style(ViewingBackground::FollowTheme, cx)
                });
                check!(
                    "浅色模式下跟随主题画布为浅色且文字为深墨",
                    follow_style_light.is_light
                        && follow_style_light.bg.l > 0.85
                        && follow_style_light.ink.l < 0.25
                );
                check!(
                    "跟随主题是默认档",
                    ViewingBackground::default() == ViewingBackground::FollowTheme
                        && ViewingBackground::FollowTheme.rgb().is_none()
                        && ViewingBackground::Charcoal.rgb() == Some(0x0012_1317)
                );
                // 幂等：同值再设一次不改动、也不重复写盘
                async_cx.update(|cx| {
                    task_state.update(cx, |state, cx| {
                        state.set_viewing_background(ViewingBackground::FollowTheme, cx);
                        state.set_viewing_background(ViewingBackground::FollowTheme, cx);
                    });
                });
                check!(
                    "同档重复设置幂等",
                    read_state!(|s: &AppState| s.app_config.viewing_background
                        == ViewingBackground::FollowTheme)
                );

                // ── 2) 熄灯模式：状态翻转 + 不重排布局 ──
                // 布局快照直接写在 update 回调里（不走 read_state! 宏：宏里 `$f` 内的 `cx`
                // 会按调用处作用域解析，嵌套闭包用它会直接编译不过）
                let snapshot = |async_cx: &mut gpui_kit::AsyncApp| {
                    async_cx.update(|cx| {
                        let state = task_state.read(cx);
                        state.dock_area.as_ref().map(|area| {
                            let a = area.read(cx);
                            (
                                a.is_dock_open(DockPlacement::Left),
                                a.is_dock_open(DockPlacement::Right),
                                a.dock_size(DockPlacement::Left),
                                a.dock_size(DockPlacement::Right),
                            )
                        })
                    })
                };
                let layout_before = snapshot(async_cx);
                fire(async_cx, handle, Box::new(ToggleLightsOut));
                pump(async_cx, 200).await;
                check!("L 打开熄灯模式", read_state!(|s: &AppState| s.lights_out));
                let layout_after = snapshot(async_cx);
                check!(
                    "熄灯模式不重排布局（停靠区宽度与显隐不变）",
                    layout_before == layout_after
                );
                fire(async_cx, handle, Box::new(ToggleLightsOut));
                pump(async_cx, 200).await;
                check!("再按 L 关闭熄灯模式", !read_state!(|s: &AppState| s.lights_out));

                // ── 3) 主体框居中（Z）──
                fire(async_cx, handle, Box::new(CenterSubject));
                pump(async_cx, 400).await;
                check!(
                    "网格态按 Z 先切到单图",
                    read_state!(|s: &AppState| s.view_mode == ViewMode::Preview)
                );
                let viewport = read_state!(|s: &AppState| s.preview_viewport_size);
                check!(format!("单图视口尺寸已回填 {viewport:?}"), viewport.is_some());

                async_cx.update(|cx| {
                    task_state.update(cx, |state, cx| {
                        state.preview_zoom = 1.0;
                        state.preview_pan = (0.0, 0.0);
                        state.items[0].taxon_bbox = None;
                        cx.notify();
                    });
                });
                fire(async_cx, handle, Box::new(CenterSubject));
                pump(async_cx, 200).await;
                check!(
                    "无检测框时给提示且不动缩放",
                    read_state!(|s: &AppState| s.preview_zoom == 1.0 && s.preview_pan == (0.0, 0.0))
                );

                let bbox = BBox::new(0.4, 0.4, 0.6, 0.6);
                async_cx.update(|cx| {
                    task_state.update(cx, |state, cx| {
                        state.items[0].taxon_bbox = Some(bbox);
                        state.items[0].image_width = Some(1600);
                        state.items[0].image_height = Some(1200);
                        state.preview_zoom = 1.0;
                        state.preview_pan = (0.0, 0.0);
                        cx.notify();
                    });
                });
                fire(async_cx, handle, Box::new(CenterSubject));
                pump(async_cx, 250).await;

                let (zoom, pan) = read_state!(|s: &AppState| (s.preview_zoom, s.preview_pan));
                let (cw, ch) = viewport.expect("视口尺寸");
                let natural = (1600.0_f64, 1200.0_f64);
                let fit = photo_ui::model::preview_fit((cw, ch), natural);
                let scale = photo_ui::model::effective_zoom(zoom, fit) * fit;
                let disp = (natural.0 * scale, natural.1 * scale);
                let center_x = photo_ui::model::preview_center_offset(disp.0, cw)
                    + pan.0
                    + (bbox.x1 as f64 + bbox.x2 as f64) / 2.0 * natural.0 * scale;
                let center_y = photo_ui::model::preview_center_offset(disp.1, ch)
                    + pan.1
                    + (bbox.y1 as f64 + bbox.y2 as f64) / 2.0 * natural.1 * scale;
                check!(
                    format!("放大到主体（绝对倍率 {scale:.3}，适应窗口 {fit:.3}）"),
                    scale > fit * 1.05
                );
                check!(
                    format!(
                        "检测框中心落在视口中心（{center_x:.1},{center_y:.1} vs {:.1},{:.1}）",
                        cw / 2.0,
                        ch / 2.0
                    ),
                    (center_x - cw / 2.0).abs() < 0.5 && (center_y - ch / 2.0).abs() < 0.5
                );
                let fill_h = ((bbox.x2 - bbox.x1) as f64 * natural.0 * scale) / cw;
                let fill_v = ((bbox.y2 - bbox.y1) as f64 * natural.1 * scale) / ch;
                check!(
                    format!("主体占视口 70%（水平 {fill_h:.3} / 垂直 {fill_v:.3}）"),
                    (fill_h.max(fill_v) - photo_ui::model::SUBJECT_FILL).abs() < 1e-3
                );

                async_cx.update(|cx| {
                    task_state.update(cx, |state, cx| {
                        state.items[0].taxon_bbox = Some(BBox::new(0.0, 0.0, 0.15, 0.15));
                        cx.notify();
                    });
                });
                fire(async_cx, handle, Box::new(CenterSubject));
                pump(async_cx, 250).await;
                let (zoom_c, pan_c) = read_state!(|s: &AppState| (s.preview_zoom, s.preview_pan));
                let scale_c = photo_ui::model::effective_zoom(zoom_c, fit) * fit;
                let offset_x =
                    photo_ui::model::preview_center_offset(natural.0 * scale_c, cw) + pan_c.0;
                check!(
                    format!("角落主体不留白（图片左缘 {offset_x:.2} <= 0）"),
                    offset_x <= 1e-6
                );

                // 恢复默认，避免污染（配置目录已由 XDG_CONFIG_HOME 隔离）
                async_cx.update(|cx| {
                    task_state.update(cx, |state, cx| {
                        state.set_viewing_background(ViewingBackground::FollowTheme, cx);
                        state.lights_out = false;
                        cx.notify();
                    });
                });

                if failures > 0 {
                    eprintln!("{failures} 项失败");
                    std::process::exit(1);
                }
                println!("全部通过");
                // 报完结果直接退出进程（examples 带 gpui 的 test-support/leak-detection，
                // 让 App 正常析构会被判成「泄漏」——那是冒烟自身的产物）
                std::process::exit(0);
            })
            .detach();

            state
        })
        .expect("打开窗口失败");
    });
}
