//! 系统剪贴板写入（文本路径 + 常规图原字节 / RAW 内嵌 JPG + RGBA 回退）。

use gpui_kit::{App, Entity};
use photo_domain::{AdjustParams, ImageFormat, SourceFile};

use crate::image::ImageManager;

use super::super::app_state::AppState;

/// 常驻的剪贴板持有者（X11 选择所有权必须由进程活到退出时持续应答）。
static CLIPBOARD_OWNER: std::sync::OnceLock<std::sync::Mutex<Option<arboard::Clipboard>>> =
    std::sync::OnceLock::new();

fn with_system_clipboard<T>(
    f: impl FnOnce(&mut arboard::Clipboard) -> Result<T, String>,
) -> Result<T, String> {
    let slot = CLIPBOARD_OWNER.get_or_init(|| std::sync::Mutex::new(None));
    let mut guard = slot.lock().map_err(|_| "剪贴板状态锁失效".to_string())?;
    if guard.is_none() {
        *guard = Some(arboard::Clipboard::new().map_err(|e| e.to_string())?);
    }
    let clipboard = guard.as_mut().ok_or_else(|| "剪贴板初始化失败".to_string())?;
    f(clipboard)
}

/// 把文本写进系统剪贴板（右键菜单「复制文件路径」）。
pub fn copy_text_to_system_clipboard(text: &str) -> Result<(), String> {
    with_system_clipboard(|clipboard| {
        clipboard
            .set_text(text.to_string())
            .map_err(|e| e.to_string())
    })
}

/// 剪贴板写入结果（只用于状态栏文案）。
enum ClipboardWriteOutcome {
    /// 常规图源文件原字节 + 文件路径（快路径）
    RawFile(&'static str),
    /// RAW 提取的内嵌 JPG 原字节（无 `.RW2` 文件 URI，零解码）
    RawEmbeddedJpeg {
        dims: Option<(u32, u32)>,
        bytes: usize,
    },
    /// RAW 无内嵌 JPG 时回退预览 JPG 字节
    RawPreviewJpeg {
        dims: Option<(u32, u32)>,
        bytes: usize,
    },
    /// 带裁切或调色时烘焙成品 JPEG 字节（不附带未裁原文件 URI）
    BakedAdjustedJpeg { w: u32, h: u32, bytes: usize },
    /// 回退路径：解码成 RGBA 后由 arboard 编码 PNG
    Png { w: u32, h: u32, mb: f64 },
}

/// 复制图片到系统剪贴板：
/// - 无调整/无裁切：常规图优先源文件原字节 + 文件路径；RAW 优先相机内嵌 JPG / 预览 JPG；
/// - 有裁切或色调调整：全尺寸烘焙裁切与调色后输出 JPEG 95（不挂未裁源文件的 `text/uri-list`）；
/// - 非 Linux 或强制旧路径时回退 `arboard` RGBA→PNG。
pub fn copy_image_to_clipboard(
    state_entity: Entity<AppState>,
    manager: ImageManager,
    source: SourceFile,
    params: AdjustParams,
    cx: &mut App,
) {
    let name = source
        .path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| source.path.to_string_lossy().to_string());

    cx.spawn(async move |async_cx| {
        let _ = async_cx.update(|cx| {
            let _ = state_entity.update(cx, |state, cx| {
                state.set_status_message(format!("正在复制图片到剪贴板：{name}…"));
                cx.notify();
            });
        });

        let copied = async_cx
            .background_executor()
            .spawn(async move {
                if !params.is_neutral() {
                    let rgb8 = photo_engine::convert::bake_rgb8(&source, &params, None)
                        .map_err(|e| e.to_string())?;
                    let (w, h) = rgb8.dimensions();
                    if !crate::state::clipboard_file::legacy_png_forced() {
                        let mut buf = std::io::Cursor::new(Vec::new());
                        let mut encoder =
                            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 95);
                        if encoder
                            .encode(
                                rgb8.as_raw(),
                                w,
                                h,
                                image::ExtendedColorType::Rgb8,
                            )
                            .is_ok()
                        {
                            let jpeg_bytes = buf.into_inner();
                            let byte_len = jpeg_bytes.len();
                            match crate::state::clipboard_file::copy_image_bytes(
                                jpeg_bytes,
                                "image/jpeg",
                            ) {
                                Ok(()) => {
                                    return Ok::<ClipboardWriteOutcome, String>(
                                        ClipboardWriteOutcome::BakedAdjustedJpeg {
                                            w,
                                            h,
                                            bytes: byte_len,
                                        },
                                    );
                                }
                                Err(err) => {
                                    tracing::warn!("已裁切/调色成品挂剪贴板失败，回退 RGBA：{err}");
                                }
                            }
                        }
                    }
                    let rgba = image::DynamicImage::ImageRgb8(rgb8).to_rgba8();
                    let raw = rgba.into_raw();
                    let mb = raw.len() as f64 / (1024.0 * 1024.0);
                    write_image_to_system_clipboard(w, h, raw)?;
                    return Ok(ClipboardWriteOutcome::Png { w, h, mb });
                }

                if !crate::state::clipboard_file::legacy_png_forced() {
                    if let Some(mime) = crate::state::clipboard_file::image_mime_for(&source.format)
                    {
                        match crate::state::clipboard_file::copy_file_as_image(&source.path, mime) {
                            Ok(()) => {
                                return Ok::<ClipboardWriteOutcome, String>(
                                    ClipboardWriteOutcome::RawFile(mime),
                                );
                            }
                            Err(err) => {
                                tracing::warn!("原字节挂剪贴板失败，回退解码 PNG：{err}");
                            }
                        }
                    } else if matches!(source.format, ImageFormat::Raw(_)) {
                        match extract_raw_jpeg_for_clipboard(&source.path) {
                            Ok((jpeg_bytes, is_embedded)) => {
                                let dims = photo_engine::thumbnail::jpeg_dimensions(&jpeg_bytes);
                                let byte_len = jpeg_bytes.len();
                                match crate::state::clipboard_file::copy_image_bytes(
                                    jpeg_bytes,
                                    "image/jpeg",
                                ) {
                                    Ok(()) => {
                                        return Ok(if is_embedded {
                                            ClipboardWriteOutcome::RawEmbeddedJpeg {
                                                dims,
                                                bytes: byte_len,
                                            }
                                        } else {
                                            ClipboardWriteOutcome::RawPreviewJpeg {
                                                dims,
                                                bytes: byte_len,
                                            }
                                        });
                                    }
                                    Err(err) => {
                                        tracing::warn!(
                                            "RAW 内嵌 JPG 挂剪贴板失败，回退解码 PNG：{err}"
                                        );
                                    }
                                }
                            }
                            Err(err) => {
                                tracing::warn!("提取 RAW 内嵌/预览 JPG 失败，回退全尺寸：{err}");
                            }
                        }
                    }
                }

                let (w, h, rgba) = decode_full_rgba(&manager, &source)?;
                let mb = rgba.len() as f64 / (1024.0 * 1024.0);
                write_image_to_system_clipboard(w, h, rgba)?;
                Ok(ClipboardWriteOutcome::Png { w, h, mb })
            })
            .await;

        let _ = async_cx.update(|cx| {
            let _ = state_entity.update(cx, |state, cx| {
                match copied {
                    Ok(ClipboardWriteOutcome::RawFile(mime)) => state.set_status_message(format!(
                        "已复制 {name}（{mime} 原文件 + 文件路径，未重编码）"
                    )),
                    Ok(ClipboardWriteOutcome::RawEmbeddedJpeg { dims, bytes }) => {
                        let kb = bytes as f64 / 1024.0;
                        let detail = match dims {
                            Some((w, h)) => format!("内嵌 JPG，{w}×{h}，{kb:.0} KB"),
                            None => format!("内嵌 JPG，{kb:.0} KB"),
                        };
                        state.set_status_message(format!("已复制 {name}（{detail}）"));
                    }
                    Ok(ClipboardWriteOutcome::RawPreviewJpeg { dims, bytes }) => {
                        let kb = bytes as f64 / 1024.0;
                        let detail = match dims {
                            Some((w, h)) => format!("RAW 预览 JPG，{w}×{h}，{kb:.0} KB"),
                            None => format!("RAW 预览 JPG，{kb:.0} KB"),
                        };
                        state.set_status_message(format!("已复制 {name}（{detail}）"));
                    }
                    Ok(ClipboardWriteOutcome::BakedAdjustedJpeg { w, h, bytes }) => {
                        let kb = bytes as f64 / 1024.0;
                        state.set_status_message(format!(
                            "已复制成品图片：{name}（{w}×{h}，{kb:.0} KB）"
                        ));
                    }
                    Ok(ClipboardWriteOutcome::Png { w, h, mb }) => state.set_status_message(format!(
                        "已复制图片到剪贴板：{name}（{w}×{h}，RGBA {mb:.1} MB）"
                    )),
                    Err(e) => state.set_status_message(format!("复制图片失败：{e}")),
                }
                cx.notify();
            });
        });
    })
    .detach();
}

/// 为 RAW 提取待复制的 JPEG 字节：优先直接取相机内嵌 JPG（`true`），
/// 若容器无内嵌 JPEG 则回退 FlashRaw 2560px 预览 JPG（`false`）。
fn extract_raw_jpeg_for_clipboard(path: &std::path::Path) -> Result<(Vec<u8>, bool), String> {
    if let Ok(embedded) = photo_engine::thumbnail::extract_raw_embedded_jpeg(path) {
        return Ok((embedded, true));
    }
    let preview = photo_engine::thumbnail::decode_raw_preview(path, 2560)
        .map_err(|e| format!("解码 RAW 预览失败：{e}"))?;
    Ok((preview, false))
}

/// 把 RGBA8 像素写进系统剪贴板。
fn write_image_to_system_clipboard(width: u32, height: u32, rgba: Vec<u8>) -> Result<(), String> {
    with_system_clipboard(|clipboard| {
        clipboard
            .set_image(arboard::ImageData {
                width: width as usize,
                height: height as usize,
                bytes: std::borrow::Cow::Owned(rgba),
            })
            .map_err(|e| e.to_string())
    })
}

/// 取待写入 `arboard` 的 RGBA8 像素（回退路径用）：
/// - RAW：优先解相机内嵌 JPG（按 EXIF Orientation 旋正），避免 44MP 爆内存/超限；无内嵌再退预览图。
/// - 常规图：优先解码原文件（按 EXIF Orientation 旋正），失败回退母版。
fn decode_full_rgba(
    manager: &ImageManager,
    source: &SourceFile,
) -> Result<(u32, u32, Vec<u8>), String> {
    let is_raw = matches!(source.format, ImageFormat::Raw(_));
    let mut errors: Vec<String> = Vec::new();

    if is_raw {
        match extract_raw_jpeg_for_clipboard(&source.path) {
            Ok((jpeg_bytes, _)) => match decode_rgba_oriented(&jpeg_bytes) {
                Ok(v) => return Ok(v),
                Err(e) => errors.push(format!("RAW 内嵌/预览 JPG 解码失败：{e}")),
            },
            Err(e) => errors.push(e),
        }
    } else {
        match std::fs::read(&source.path) {
            Ok(bytes) => match decode_rgba_oriented(&bytes) {
                Ok(v) => return Ok(v),
                Err(e) => errors.push(format!("原文件解码失败：{e}")),
            },
            Err(e) => errors.push(format!("读取原文件失败：{e}")),
        }
    }

    match manager.load_full_image(source, None) {
        Ok(img) => match decode_rgba_oriented(&img.bytes) {
            Ok(v) => return Ok(v),
            Err(e) => errors.push(format!("全尺寸母版解码失败：{e}")),
        },
        Err(e) => errors.push(format!("全尺寸母版生成失败：{e}")),
    }

    Err(errors.join("；"))
}

/// 解码内存图片字节为 RGBA8，并应用 EXIF Orientation 旋正（防止竖拍图粘贴后倒置）。
fn decode_rgba_oriented(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    use image::ImageDecoder;
    use image::metadata::Orientation;
    use std::io::Cursor;

    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    img.apply_orientation(orientation);
    let rgba = img.to_rgba8();
    Ok((rgba.width(), rgba.height(), rgba.into_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ftpt-clip-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时目录");
        dir
    }

    #[test]
    fn decode_full_rgba_reads_original_file_for_regular_formats() {
        let dir = temp_dir("png");
        let path = dir.join("clip.png");
        image::RgbaImage::from_fn(3, 2, |x, y| image::Rgba([x as u8, y as u8, 0, 255]))
            .save(&path)
            .expect("写测试 PNG");

        let manager = ImageManager::new(None);
        let source = SourceFile {
            path: path.clone(),
            format: ImageFormat::Png,
            file_size: std::fs::metadata(&path).ok().map(|m| m.len()),
        };

        let (w, h, rgba) = decode_full_rgba(&manager, &source).expect("应从原文件解码");
        assert_eq!((w, h), (3, 2));
        assert_eq!(rgba.len(), 3 * 2 * 4);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decode_full_rgba_reports_error_when_nothing_decodes() {
        let dir = temp_dir("broken");
        let path = dir.join("broken.jpg");
        std::fs::write(&path, b"not an image").expect("写坏文件");

        let manager = ImageManager::new(None);
        let source = SourceFile {
            path: path.clone(),
            format: ImageFormat::Jpeg,
            file_size: Some(12),
        };

        let err = decode_full_rgba(&manager, &source).expect_err("应报错");
        assert!(
            err.contains("解码失败") || err.contains("读取原文件失败"),
            "错误信息应说明失败原因：{err}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
