//! 三栏极简暗房导入真实窗口冒烟：
//! 覆盖 RAW+JPG+XMP 折叠、日期分桶、2..=6 列无框正方形适配与长文件名防破行、
//! 筛选/仅已选/反选/Shift 连选、单张竖图预览 bounds 校验与四层 Esc 退出、
//! 按拍摄日期子目录复制、全成功无空失败标题、移动确认、非法目标拦截、添加浏览及可选截图捕获。
//!
//! 用法：
//! `XDG_CONFIG_HOME=/tmp/pt-import-smoke xvfb-run -a cargo run -p photo-ui --example import_smoke`
//! 可选环境变量：
//! - `PHOTO_SMOKE_DARK=1`（深色主题）
//! - `PHOTO_SMOKE_WINDOW=1366x768`（窗口尺寸）
//! - `PHOTO_SMOKE_SCREENSHOT_DIR=/path/to/dir`（输出暗房目检 PNG 截图）

use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Bounds, Point, WindowBounds, WindowOptions, px, size};
use photo_ui::{
    actions::OpenImport,
    state::{AppState, engine_ops, import_session::ImportPhase},
};

async fn pump(cx: &mut gpui_kit::AsyncApp, ms: u64) {
    cx.background_executor()
        .timer(Duration::from_millis(ms))
        .await;
}

fn click(cx: &mut gpui_kit::AsyncApp, handle: gpui_kit::AnyWindowHandle, id: &str) {
    let id = id.to_string();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let snap = window.find(id.clone());
        if !snap.visible() {
            eprintln!(
                "{id} bounds={:?} workspace={:?} overlay={:?}",
                snap.bounds(),
                window.find("import-workspace").bounds(),
                window.find("import-modal-overlay").bounds()
            );
            let _ = std::process::Command::new("import")
                .args(["-window", "root", "/tmp/pt-import-failed.png"])
                .status();
        }
        assert!(snap.visible(), "{id} 不可见");
        window.click(id.clone(), cx);
    })
    .unwrap();
}

fn set_file_mtime_utc(path: &Path, unix_secs: u64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    let ts = UNIX_EPOCH + Duration::from_secs(unix_secs);
    file.set_modified(ts).unwrap();
}

fn capture_screenshot(tag: &str, dark: bool) {
    let Ok(dir) = std::env::var("PHOTO_SMOKE_SCREENSHOT_DIR") else {
        return;
    };
    let theme = if dark { "dark" } else { "light" };
    let out = Path::new(&dir).join(format!("import-{theme}-{tag}.png"));
    let status = std::process::Command::new("import")
        .args(["-window", "root", out.to_string_lossy().as_ref()])
        .status();
    match status {
        Ok(s) if s.success() => println!("SCREENSHOT_SAVED: {}", out.display()),
        other => eprintln!("WARN: 截图失败 ({tag}): {other:?}"),
    }
}

fn main() {
    photo_ui::app::prepare_headless_smoke();
    let dark = std::env::var_os("PHOTO_SMOKE_DARK").is_some();
    let base = std::env::temp_dir().join(format!("pt-import-smoke-{}", std::process::id()));
    let source = base.join("card");
    let browser = base.join("browser");
    let destination = base.join("saved");
    for dir in [source.join("DCIM"), browser.clone()] {
        std::fs::create_dir_all(dir).unwrap();
    }

    // 两个拍摄日期（2026-10-12 10:00 UTC 与 2026-10-13 10:00 UTC），便于验证日期分桶与按日分目录。
    let day1_secs: u64 = 1_791_799_200; // 2026-10-12T10:00:00Z
    let day2_secs: u64 = 1_791_885_600; // 2026-10-13T10:00:00Z
    let long_name = "photo_05_WIDE_HDR_Enhanced_SuperLongFileNameForNarrowGridCheck.jpg";

    for ix in 0..18u8 {
        let (width, height) = [(320, 240), (240, 320), (480, 240)][ix as usize % 3];
        let name = if ix == 5 {
            long_name.to_string()
        } else {
            format!("photo_{ix:02}.jpg")
        };
        let file_path = source.join("DCIM").join(name);
        image::RgbImage::from_fn(width, height, |x, y| {
            // 完整黄框用于目检裁切，白圆环用于目检拉伸；覆盖横图、竖图和宽幅。
            let dx = x as f32 - width as f32 / 2.0;
            let dy = y as f32 - height as f32 / 2.0;
            if x < 8 || y < 8 || x + 8 >= width || y + 8 >= height {
                image::Rgb([240, 180, 20])
            } else if ((dx * dx + dy * dy).sqrt() - width.min(height) as f32 * 0.3).abs() < 3.0 {
                image::Rgb([255, 255, 255])
            } else {
                image::Rgb([(x * 255 / width) as u8, (y * 255 / height) as u8, ix * 12])
            }
        })
        .save(&file_path)
        .unwrap();
        set_file_mtime_utc(&file_path, if ix < 9 { day1_secs } else { day2_secs });
    }

    // 为 photo_00 增加配对 RAW 与 XMP sidecar，验证 JPG+RAW 画面组折叠与整组序号/搬运。
    let paired_raw = source.join("DCIM/photo_00.nef");
    let paired_xmp = source.join("DCIM/photo_00.xmp");
    std::fs::write(&paired_raw, vec![0x4Du8, 0x4D, 0x00, 0x2A, 0x01, 0x02, 0x03, 0x04]).unwrap();
    std::fs::write(&paired_xmp, b"<x:xmpmeta>smoke</x:xmpmeta>").unwrap();
    set_file_mtime_utc(&paired_raw, day1_secs);
    set_file_mtime_utc(&paired_xmp, day1_secs);

    // 1 个视频占位样本（排在 photo_* 之后），验证视频筛选与暗房视频占位渲染。
    let video_path = source.join("DCIM/video_01.mp4");
    std::fs::write(&video_path, b"fake-mp4-video-stream").unwrap();
    set_file_mtime_utc(&video_path, day2_secs);

    image::RgbImage::new(64, 48)
        .save(browser.join("keep.jpg"))
        .unwrap();

    unsafe {
        std::env::set_var("PHOTO_CONFIG_DIR", base.join("config"));
        std::env::set_var("PHOTO_DATA_DIR", base.join("no-models"));
    }

    let window_size = std::env::var("PHOTO_SMOKE_WINDOW")
        .ok()
        .and_then(|v| {
            v.split_once('x')
                .and_then(|(w, h)| Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?)))
        })
        .unwrap_or((1200., 820.));

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::component::init(cx);
            AppState::register_keybindings(cx);
            photo_ui::theme::apply(None, dark, None, None, cx);
            let open_task = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        Point::default(),
                        size(px(window_size.0), px(window_size.1)),
                    ))),
                    ..Default::default()
                },
                move |window, cx| {
                    let app = cx.new(|cx| AppState::build(window, cx));
                    app.update(cx, |s, _| s.global_db = None);
                    photo_ui::app::focus_root(&app, window, cx);
                    let handle = window.window_handle();
                    let task = app.clone();
                    cx.spawn(async move |cx: &mut gpui_kit::AsyncApp| {
                        // 1. 扫描浏览目录
                        cx.update(|cx| {
                            engine_ops::start_scan(task.clone(), browser.clone(), false, cx)
                        });
                        for _ in 0..150 {
                            pump(cx, 30).await;
                            if cx.update(|cx| {
                                !task.read(cx).is_scanning && task.read(cx).items.len() == 1
                            }) {
                                break;
                            }
                        }

                        // 2. 通过真实 Action 打开导入弹窗
                        cx.update_window(handle, |_, w, cx| {
                            w.dispatch_action(Box::new(OpenImport), cx)
                        })
                        .unwrap();
                        pump(cx, 350).await;
                        let session = cx.update(|cx| {
                            task.read(cx)
                                .import_session
                                .clone()
                                .expect("OpenImport 没有打开窗口")
                        });
                        cx.update_window(handle, |_, w, cx| {
                            w.render_frame(cx);
                            assert_eq!(
                                w.find("import-workspace").role(),
                                Some(gpui_kit::Role::Dialog)
                            );
                            let s = session.read(cx);
                            assert!(s.source.is_none(), "打开导入默认不应自动选中现有目录");
                            assert!(s.photos.is_empty(), "打开导入默认不应自动展示图片");
                            assert!(matches!(s.phase, ImportPhase::Idle));
                            assert!(
                                w.find("import-empty-pick-source").visible(),
                                "打开导入默认应停留在选源空态"
                            );
                        })
                        .unwrap();
                        println!("OK: 真实 action 打开独立三栏极简暗房导入窗口（默认未选目录空态）");

                        // 3. 扫描测试卡源（18 图组 + 1 视频 = 19 项；photo_00 折叠 JPG+RAW+XMP）
                        cx.update(|cx| {
                            session.update(cx, |s, cx| s.set_auto_open_destination(false, cx));
                            engine_ops::scan_import(session.clone(), source.clone(), cx);
                        });
                        for _ in 0..240 {
                            pump(cx, 30).await;
                            if cx.update(|cx| {
                                let s = session.read(cx);
                                !s.scan_in_progress && !s.thumbnails_loading
                            }) {
                                break;
                            }
                        }
                        let (id_photo0, id_photo1, id_photo2, id_long, date1, date2) =
                            cx.update(|cx| {
                                let s = session.read(cx);
                                assert_eq!(
                                    s.photos.len(),
                                    19,
                                    "18 图组(含 JPG+RAW 折叠) + 1 视频应为 19 项"
                                );
                                assert!(
                                    s.selected.is_empty(),
                                    "选目录扫描完成后默认不应自动勾选"
                                );
                                assert_eq!(s.selected_file_count, 0);
                                assert_eq!(s.selected_bytes, 0);
                                let p0 = s
                                    .photos
                                    .iter()
                                    .find(|p| p.display_name.as_ref() == "photo_00.jpg")
                                    .expect("应存在 photo_00.jpg");
                                assert!(p0.paired_raw.is_some(), "photo_00 应折叠配对 NEF");
                                assert!(p0.xmp_sidecar.is_some(), "photo_00 应挂接 XMP");
                                assert_eq!(p0.format_badge.as_ref(), "JPG+RAW");
                                let p1 = s
                                    .photos
                                    .iter()
                                    .find(|p| p.display_name.as_ref() == "photo_01.jpg")
                                    .expect("应存在 photo_01.jpg");
                                let p2 = s
                                    .photos
                                    .iter()
                                    .find(|p| p.display_name.as_ref() == "photo_02.jpg")
                                    .expect("应存在 photo_02.jpg");
                                let pl = s
                                    .photos
                                    .iter()
                                    .find(|p| p.display_name.as_ref() == long_name)
                                    .expect("应存在长文件名照片");
                                assert!(
                                    s.photos
                                        .iter()
                                        .filter(|p| !p.primary.format.is_other())
                                        .all(|p| p.thumb.is_some()),
                                    "所有图片均应完成缩略图生成"
                                );
                                assert_eq!(
                                    s.date_buckets.len(),
                                    2,
                                    "应生成 2 个拍摄日期分桶: {:?}",
                                    s.date_buckets
                                );
                                assert_eq!(task.read(cx).current_dir.as_ref(), Some(&browser));
                                (
                                    p0.id,
                                    p1.id,
                                    p2.id,
                                    pl.id,
                                    p0.capture_date.clone().expect("photo_00 应有拍摄日期"),
                                    s.date_buckets[0].date.clone(),
                                )
                            });
                        assert!(!source.join(".pt").exists(), "导入预览不得向存储卡写缓存");
                        println!(
                            "OK: 流式扫描 19 项（JPG+RAW+XMP 折叠 + 2 日期分桶 + 零写卡）"
                        );

                        // 4. 验证 2/3/4/5/6 列正方形无裁切适配 + 5 列长文件名无换行破行
                        for cols in [2, 3, 4, 5, 6] {
                            cx.update(|cx| session.update(cx, |s, cx| s.set_columns(cols, cx)));
                            pump(cx, 120).await;
                            cx.update_window(handle, |_, window, cx| {
                                window.render_frame(cx);
                                let first_row_ids: Vec<(u64, bool)> = {
                                    let s = session.read(cx);
                                    (0..cols.min(s.visible_len()))
                                        .filter_map(|vis| {
                                            s.photo_at_visible(vis).map(|(_, p)| {
                                                (p.id, p.primary.format.is_other())
                                            })
                                        })
                                        .collect()
                                };
                                for (pid, is_video) in first_row_ids {
                                    let bounds =
                                        window.find(format!("import-activate-{pid}")).bounds();
                                    let width = f32::from(bounds.size.width);
                                    let height = f32::from(bounds.size.height);
                                    assert!(
                                        (width - height).abs() <= 1.0,
                                        "导入缩略图区应为正方形：{cols} 列，实测 {width}×{height}"
                                    );
                                    if !is_video {
                                        let image = window
                                            .find(format!("import-thumbnail-{pid}"))
                                            .bounds();
                                        let image_w = f32::from(image.size.width);
                                        let image_h = f32::from(image.size.height);
                                        assert!(
                                            image_w <= width + 1.0 && image_h <= height + 1.0,
                                            "图片层不能超出预览区：{image:?} vs {width}×{height}"
                                        );
                                        assert!(
                                            (image_w - width).abs() <= 1.0
                                                || (image_h - height).abs() <= 1.0,
                                            "图片层至少一边贴满预览区：{image:?} vs {width}×{height}"
                                        );
                                    }
                                }
                                // 5/6 列下检查长文件名格与普通格高度严格一致（无换行破行）
                                if cols >= 5 {
                                    let h_normal = f32::from(
                                        window
                                            .find(format!("import-photo-{id_photo0}"))
                                            .bounds()
                                            .size
                                            .height,
                                    );
                                    let h_long = f32::from(
                                        window
                                            .find(format!("import-photo-{id_long}"))
                                            .bounds()
                                            .size
                                            .height,
                                    );
                                    if h_long > 1.0 {
                                        assert!(
                                            (h_long - h_normal).abs() <= 1.0,
                                            "长文件名格不应换行撑高：{cols} 列 normal={h_normal} long={h_long}"
                                        );
                                    }
                                }
                            })
                            .unwrap();
                        }
                        cx.update(|cx| session.update(cx, |s, cx| s.set_columns(4, cx)));
                        pump(cx, 120).await;
                        println!("OK: 2/3/4/5/6 列无框正方形适配与长文件名固定行高验证通过");

                        // 5. 密度按钮直觉语义：− 缩小（增列）、＋ 放大（减列）
                        click(cx, handle, "import-thumbs-smaller");
                        assert_eq!(cx.update(|cx| session.read(cx).columns), 5);
                        click(cx, handle, "import-thumbs-larger");
                        assert_eq!(cx.update(|cx| session.read(cx).columns), 4);
                        println!("OK: 缩略图缩放按钮语义正确（− 增列缩小 / ＋ 减列放大）");

                        // 6. 窗口宽度变化自动重算正方形边长
                        let first_id = format!("import-activate-{id_photo0}");
                        let before = cx
                            .update_window(handle, |_, w, cx| {
                                w.render_frame(cx);
                                f32::from(w.find(first_id.clone()).bounds().size.height)
                            })
                            .unwrap();
                        cx.update_window(handle, |_, w, _| {
                            w.resize(size(px(window_size.0 + 120.0), px(window_size.1)))
                        })
                        .unwrap();
                        pump(cx, 250).await;
                        let after = cx
                            .update_window(handle, |_, w, cx| {
                                w.render_frame(cx);
                                let b = w.find(first_id.clone()).bounds();
                                assert!(
                                    (f32::from(b.size.width) - f32::from(b.size.height)).abs()
                                        <= 1.0
                                );
                                f32::from(b.size.height)
                            })
                            .unwrap();
                        assert!(
                            after > before + 15.0,
                            "窗口拉宽后缩略图应随实际视口变大：{before}→{after}"
                        );
                        cx.update_window(handle, |_, w, _| {
                            w.resize(size(px(window_size.0), px(window_size.1)))
                        })
                        .unwrap();
                        pump(cx, 250).await;
                        println!("OK: 调整窗口宽度后缩略图保持正方并自动重算 {before}→{after}");

                        // 7. 格式筛选、日期筛选、仅已选、反选与 Shift 连选
                        click(cx, handle, "import-filter-raw");
                        assert_eq!(cx.update(|cx| session.read(cx).visible_len()), 1);
                        click(cx, handle, "import-filter-video");
                        assert_eq!(cx.update(|cx| session.read(cx).visible_len()), 1);
                        click(cx, handle, "import-filter-all");
                        assert_eq!(cx.update(|cx| session.read(cx).visible_len()), 19);

                        click(cx, handle, &format!("import-date-{date2}"));
                        let day_vis = cx.update(|cx| session.read(cx).visible_len());
                        assert!(day_vis > 0 && day_vis < 19, "日期筛选应缩小列表");
                        click(cx, handle, &format!("import-date-{date2}"));
                        assert_eq!(cx.update(|cx| session.read(cx).visible_len()), 19);

                        click(cx, handle, "import-select-all");
                        pump(cx, 80).await;
                        cx.update(|cx| {
                            let s = session.read(cx);
                            assert_eq!(s.selected.len(), 19);
                            assert_eq!(
                                s.selected_file_count, 21,
                                "全选后应包含 19 主文件 + 1 配对 RAW + 1 XMP = 21 物理文件"
                            );
                        });
                        click(cx, handle, "import-select-none");
                        pump(cx, 80).await;
                        assert!(cx.update(|cx| session.read(cx).selected.is_empty()));
                        click(cx, handle, &format!("import-check-{id_photo0}"));
                        assert_eq!(cx.update(|cx| session.read(cx).selected.len()), 1);
                        click(cx, handle, &format!("import-activate-{id_photo0}"));
                        let expected_next_vis = cx.update(|cx| {
                            session
                                .read(cx)
                                .active_visible_pos
                                .expect("点击 photo_00 后应聚焦")
                                + 1
                        });
                        cx.update_window(handle, |_, w, cx| {
                            w.press("right", cx);
                        })
                        .unwrap();
                        assert_eq!(
                            cx.update(|cx| session.read(cx).active_visible_pos),
                            Some(expected_next_vis)
                        );
                        cx.update_window(handle, |_, w, cx| {
                            w.press("space", cx);
                        })
                        .unwrap();
                        assert_eq!(cx.update(|cx| session.read(cx).selected.len()), 2);
                        // Shift+方向键连选到第 3 张
                        cx.update_window(handle, |_, w, cx| {
                            w.press("shift-right", cx);
                        })
                        .unwrap();
                        assert_eq!(cx.update(|cx| session.read(cx).selected.len()), 3);

                        click(cx, handle, "import-invert-selection");
                        assert_eq!(cx.update(|cx| session.read(cx).selected.len()), 16);
                        click(cx, handle, "import-only-selected");
                        assert_eq!(cx.update(|cx| session.read(cx).visible_len()), 16);
                        click(cx, handle, "import-only-selected");
                        assert_eq!(cx.update(|cx| session.read(cx).visible_len()), 19);
                        println!("OK: 格式/日期筛选、仅已选、反选、方向键、空格与 Shift 连选全通");

                        // 8. 竖图单张高清预览 bounds 严控 + Esc 退回网格不关窗
                        click(cx, handle, &format!("import-activate-{id_photo1}"));
                        cx.update_window(handle, |_, w, cx| {
                            w.press("enter", cx);
                        })
                        .unwrap();
                        for _ in 0..120 {
                            pump(cx, 30).await;
                            if cx.update(|cx| {
                                let s = session.read(cx);
                                s.preview_mode && s.preview.is_some()
                            }) {
                                break;
                            }
                        }
                        pump(cx, 120).await;
                        cx.update_window(handle, |_, window, cx| {
                            window.render_frame(cx);
                            let stage = window.find("import-preview-stage").bounds();
                            let img_b = window.find("import-preview-image").bounds();
                            let bar = window.find("import-preview-bar").bounds();
                            let sw = f32::from(stage.size.width);
                            let sh = f32::from(stage.size.height);
                            let iw = f32::from(img_b.size.width);
                            let ih = f32::from(img_b.size.height);
                            assert!(iw > 10.0 && ih > 10.0, "单张预览图应可见：{img_b:?}");
                            assert!(
                                iw <= sw + 1.5 && ih <= sh + 1.5,
                                "单张预览图超出舞台：{img_b:?} vs {stage:?}"
                            );
                            let img_bottom = f32::from(img_b.origin.y) + ih;
                            let bar_top = f32::from(bar.origin.y);
                            assert!(
                                img_bottom <= bar_top + 1.5,
                                "单张预览图不得遮挡底部控制条：bottom={img_bottom} bar_top={bar_top}"
                            );
                            // photo_01 为 240×320 竖图（0.75）
                            assert!(
                                (iw / ih - 0.75).abs() < 0.03,
                                "单张竖图比例应保真 0.75，实测 {}",
                                iw / ih
                            );
                        })
                        .unwrap();
                        capture_screenshot("preview", dark);
                        // 按 Esc 应退回网格，绝不关闭导入弹窗
                        cx.update_window(handle, |_, w, cx| {
                            w.press("escape", cx);
                        })
                        .unwrap();
                        pump(cx, 100).await;
                        cx.update(|cx| {
                            assert!(
                                task.read(cx).active_dialog.is_some(),
                                "单张预览态按 Esc 不得关闭整个导入窗口"
                            );
                            assert!(!session.read(cx).preview_mode, "Esc 应退出单张预览回网格");
                        });
                        println!("OK: Enter 进竖图单张预览、bounds 不溢出不遮控制栏且 Esc 逐层回网格");

                        // 9. 输入框按 Esc 仅失焦回网格，不关闭弹窗
                        click(cx, handle, "import-destination");
                        pump(cx, 60).await;
                        cx.update_window(handle, |_, w, cx| {
                            w.press("escape", cx);
                        })
                        .unwrap();
                        pump(cx, 80).await;
                        assert!(
                            cx.update(|cx| task.read(cx).active_dialog.is_some()),
                            "输入框聚焦按 Esc 应先失焦回网格而非关窗"
                        );
                        println!("OK: 输入框 Esc 第 1 层仅失焦回网格");

                        // 10. 勾选 photo_00(JPG+RAW+XMP) + photo_01(JPG)，按拍摄日期子目录 + 模板复制
                        cx.update_window(handle, |_, window, cx| {
                            session.update(cx, |s, cx| {
                                s.clear_selection(cx);
                                let vis0 = s
                                    .filtered_indices
                                    .iter()
                                    .position(|&ix| s.photos[ix].id == id_photo0)
                                    .unwrap();
                                let vis1 = s
                                    .filtered_indices
                                    .iter()
                                    .position(|&ix| s.photos[ix].id == id_photo1)
                                    .unwrap();
                                s.toggle_select_visible(vis0, false, window, cx);
                                s.toggle_select_visible(vis1, false, window, cx);
                                s.dest_input.update(cx, |i, cx| {
                                    i.set_value(
                                        destination.to_string_lossy().to_string(),
                                        window,
                                        cx,
                                    )
                                });
                                s.template_input.update(cx, |i, cx| {
                                    i.set_value("trip_{seq}_{name}", window, cx)
                                });
                                cx.notify();
                            });
                        })
                        .unwrap();
                        click(cx, handle, "import-subdir-rule-date_flat");
                        // 等待 150ms 去抖计划生成 sample_destination 与可用空间
                        for _ in 0..80 {
                            pump(cx, 40).await;
                            if cx.update(|cx| {
                                let s = session.read(cx);
                                !s.plan.computing
                                    && s.plan.sample_destination.is_some()
                                    && s.plan.available_bytes.is_some()
                            }) {
                                break;
                            }
                        }
                        cx.update_window(handle, |_, w, cx| {
                            w.render_frame(cx);
                            assert!(
                                w.find("import-sample-destination").visible(),
                                "完整目标路径预览应可见"
                            );
                        })
                        .unwrap();
                        println!("IMPORT_SCREENSHOT_READY");
                        capture_screenshot("grid", dark);
                        if let Ok(ms) = std::env::var("PHOTO_SMOKE_HOLD_MS") {
                            pump(cx, ms.parse().unwrap_or(1000)).await;
                        }

                        click(cx, handle, "import-submit");
                        for _ in 0..180 {
                            pump(cx, 30).await;
                            if cx.update(|cx| {
                                matches!(
                                    &session.read(cx).phase,
                                    ImportPhase::Finished(sum) if sum.succeeded_files == 4
                                )
                            }) {
                                break;
                            }
                        }
                        cx.update_window(handle, |_, w, cx| {
                            w.render_frame(cx);
                            let s = session.read(cx);
                            match &s.phase {
                                ImportPhase::Finished(sum) => {
                                    assert_eq!(sum.succeeded_files, 4, "JPG+NEF+XMP + JPG = 4 文件");
                                    assert!(!sum.has_failures());
                                }
                                other => panic!("期望 Finished，实际 {other:?}"),
                            }
                            assert!(s.selected.is_empty());
                            assert!(w.find("import-results-summary").visible(), "应展示完成摘要卡");
                            assert!(
                                w.try_find("import-failures-section").is_none(),
                                "全成功时不得出现空失败明细标题"
                            );
                            assert!(w.find("import-open-target").visible(), "成功后应显示打开目标");
                            assert_eq!(task.read(cx).current_dir.as_ref(), Some(&browser));
                        })
                        .unwrap();
                        if dark {
                            pump(cx, 120).await;
                            capture_screenshot("finished", dark);
                        }
                        let day_dir = destination.join(&date1);
                        assert_eq!(
                            std::fs::read(day_dir.join("trip_001_photo_00.jpg")).unwrap(),
                            std::fs::read(source.join("DCIM/photo_00.jpg")).unwrap()
                        );
                        assert_eq!(
                            std::fs::read(day_dir.join("trip_001_photo_00.nef")).unwrap(),
                            std::fs::read(source.join("DCIM/photo_00.nef")).unwrap()
                        );
                        assert_eq!(
                            std::fs::read(day_dir.join("trip_001_photo_00.xmp")).unwrap(),
                            std::fs::read(source.join("DCIM/photo_00.xmp")).unwrap()
                        );
                        assert!(day_dir.join("trip_002_photo_01.jpg").is_file());
                        assert!(!day_dir.join("photo_02.jpg").exists());
                        println!(
                            "OK: 按拍摄日期子目录复制 + RAW/JPG/XMP 同组统编 001 + 全成功无空失败标题"
                        );

                        // 11. 移动二次确认、确认落地并从列表物理清除
                        click(cx, handle, "import-mode-Move");
                        click(cx, handle, "import-subdir-rule-preserve");
                        cx.update_window(handle, |_, window, cx| {
                            session.update(cx, |s, cx| {
                                let vis2 = s
                                    .filtered_indices
                                    .iter()
                                    .position(|&ix| s.photos[ix].id == id_photo2)
                                    .unwrap();
                                s.toggle_select_visible(vis2, false, window, cx);
                                s.template_input
                                    .update(cx, |i, cx| i.set_value("{name}", window, cx));
                                cx.notify();
                            })
                        })
                        .unwrap();
                        pump(cx, 250).await;
                        click(cx, handle, "import-submit");
                        pump(cx, 150).await;
                        assert!(cx.update(|cx| matches!(
                            session.read(cx).phase,
                            ImportPhase::ConfirmMove
                        )));
                        assert!(source.join("DCIM/photo_02.jpg").exists());
                        println!("OK: 移动先确认，确认前文件不动");

                        click(cx, handle, "import-confirm-move");
                        for _ in 0..150 {
                            pump(cx, 30).await;
                            if cx.update(|cx| {
                                matches!(
                                    &session.read(cx).phase,
                                    ImportPhase::Finished(sum) if sum.succeeded_files == 1
                                )
                            }) {
                                break;
                            }
                        }
                        assert!(!source.join("DCIM/photo_02.jpg").exists());
                        assert!(destination.join("DCIM/photo_02.jpg").exists());
                        assert!(cx.update(|cx| {
                            let s = session.read(cx);
                            s.photos.len() == 18
                                && !s
                                    .photos
                                    .iter()
                                    .any(|p| p.primary.path.ends_with("photo_02.jpg"))
                        }));
                        println!("OK: 确认后移动真实落地且已移走照片从列表清除");

                        // 12. 更改参数自动撤回移动确认 + 非法子目录目标实时拦截
                        cx.update_window(handle, |_, window, cx| {
                            session.update(cx, |s, cx| {
                                let vis3 = s
                                    .filtered_indices
                                    .iter()
                                    .position(|&ix| {
                                        s.photos[ix].display_name.as_ref() == "photo_03.jpg"
                                    })
                                    .unwrap();
                                s.toggle_select_visible(vis3, false, window, cx);
                                s.phase = ImportPhase::ConfirmMove;
                                cx.notify();
                            })
                        })
                        .unwrap();
                        pump(cx, 120).await;
                        cx.update_window(handle, |_, window, cx| {
                            window.click("import-destination", cx);
                            window.press("secondary-a", cx);
                            window.input(source.join("bad").to_string_lossy().as_ref(), cx);
                        })
                        .unwrap();
                        pump(cx, 220).await;
                        assert!(cx.update(|cx| !matches!(
                            session.read(cx).phase,
                            ImportPhase::ConfirmMove
                        )));
                        println!("OK: 更改参数自动撤回移动确认");

                        click(cx, handle, "import-mode-Copy");
                        pump(cx, 180).await;
                        assert!(cx.update(|cx| {
                            let s = session.read(cx);
                            !s.can_submit(cx)
                                && s.footer_notice(cx).text.contains("来源目录或其子目录")
                        }));
                        assert!(!source.join("bad").exists());
                        assert!(source.join("DCIM/photo_03.jpg").exists());
                        println!("OK: 来源子目录作为目标在提交前即被实时拦截且不改文件");

                        // 13. 添加模式仅打开原目录并保留勾选集
                        click(cx, handle, "import-mode-Add");
                        click(cx, handle, "import-submit");
                        for _ in 0..150 {
                            pump(cx, 30).await;
                            if cx.update(|cx| {
                                task.read(cx).active_dialog.is_none()
                                    && !task.read(cx).is_scanning
                                    && task.read(cx).current_dir.as_ref() == Some(&source)
                            }) {
                                break;
                            }
                        }
                        pump(cx, 150).await;
                        cx.update(|cx| {
                            let s = task.read(cx);
                            assert_eq!(s.current_dir.as_ref(), Some(&source));
                            assert_eq!(s.selected_indices.len(), 1);
                            assert!(
                                s.items[*s.selected_indices.first().unwrap()]
                                    .primary_path
                                    .ends_with("photo_03.jpg")
                            );
                        });
                        println!("OK: 添加只打开原目录，保留勾选集，无额外复制或移动");
                        println!("IMPORT_SMOKE_ALL_PASS {}", base.display());
                        std::process::exit(0);
                    })
                    .detach();
                    cx.new(|cx| gpui_kit::component::Root::new(app, window, cx))
                },
            );
            cx.spawn(async move |_: &mut gpui_kit::AsyncApp| {
                open_task.await.expect("打开窗口失败");
            })
            .detach();
        });
}
