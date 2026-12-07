//! 系统剪贴板写入（文本路径 + 源文件原字节 / RGBA 回退）。

use gpui_kit::{App, Entity};
use photo_domain::{ImageFormat, SourceFile};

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
    /// 源文件原字节 + 文件路径（快路径），MIME 是它自己的
    RawFile(&'static str),
    /// 回退路径：解码成 RGBA 后由 arboard 编码 PNG
    Png { w: u32, h: u32, mb: f64 },
}

/// 复制图片到系统剪贴板（优先源文件原字节，RAW/异常回退全尺寸 RGBA）。
pub fn copy_image_to_clipboard(
    state_entity: Entity<AppState>,
    manager: ImageManager,
    source: SourceFile,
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
                if !crate::state::clipboard_file::legacy_png_forced()
                    && let Some(mime) = crate::state::clipboard_file::image_mime_for(&source.format)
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

/// 取全尺寸 RGBA：返回（宽、高、RGBA8 字节）。
fn decode_full_rgba(
    manager: &ImageManager,
    source: &SourceFile,
) -> Result<(u32, u32, Vec<u8>), String> {
    let is_raw = matches!(source.format, ImageFormat::Raw(_));
    let mut errors: Vec<String> = Vec::new();

    if !is_raw {
        match std::fs::read(&source.path) {
            Ok(bytes) => match decode_rgba(&bytes) {
                Ok(v) => return Ok(v),
                Err(e) => errors.push(format!("原文件解码失败：{e}")),
            },
            Err(e) => errors.push(format!("读取原文件失败：{e}")),
        }
    }

    match manager.load_full_image(source, None) {
        Ok(img) => match decode_rgba(&img.bytes) {
            Ok(v) => return Ok(v),
            Err(e) => errors.push(format!("全尺寸母版解码失败：{e}")),
        },
        Err(e) => errors.push(format!("全尺寸母版生成失败：{e}")),
    }

    Err(errors.join("；"))
}

fn decode_rgba(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let img = image::load_from_memory(bytes)
        .map_err(|e| e.to_string())?
        .to_rgba8();
    Ok((img.width(), img.height(), img.into_raw()))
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
