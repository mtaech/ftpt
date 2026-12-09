//! 把图片**原字节**挂上系统剪贴板（不预先解码、不预先重编码 PNG）。
//!
//! 为什么不用 arboard：它的公开 API 只有 `set_image`（RGBA → **同步 PNG 编码**）、
//! `set_file_list`、文本 / HTML，既没有「按任意 MIME 塞原始字节」的入口，其 X11 服务端
//! 也未实现 ICCCM `INCR` 分块传输——在 GNOME Wayland（Mutter 不支持 `wlr-data-control`，
//! 走 Xwayland 桥接）下复制高像素照片时，会直接触发 `Maximum request length exceeded`。
//!
//! 本模块提供两类入口：
//! - [`copy_file_as_image`]：常规图（JPEG/PNG/WebP/…），挂原字节 + `text/uri-list`（文件路径）
//! - [`copy_image_bytes`]：内存图片字节（如 RAW 提取的相机内嵌 JPG），只挂图片不挂 `.RW2` 等
//!   源文件 `text/uri-list`，避免粘贴端把 RAW 原文件当附件发出
//!
//! 后端策略（Linux）：
//! 1. 若 `WAYLAND_DISPLAY` 非空，先试 `wl-clipboard-rs`（KDE/Hyprland/Sway 等支持
//!    `ext-data-control` / `wlr-data-control` 的合成器原生走这里）；
//! 2. 若 Wayland data-control 不可用（如 **GNOME Mutter**），且 `DISPLAY` 非空，自动回退
//!    X11 selection 服务器（经 Xwayland 桥接至桌面剪贴板）；
//! 3. X11 selection 服务器完整实现 **ICCCM `INCR` 分块传输**（任意大小图片不再触发
//!    `Maximum request length exceeded`），并对非 PNG 图片（如 `image/jpeg`）在 `TARGETS`
//!    中同时声明 `image/png`——仅当只支持 PNG 的粘贴端真正请求 `image/png` 时才惰性转码
//!    一次（并应用 EXIF Orientation 旋正）且缓存，复制瞬间零额外耗时。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use gpui_kit::ClipboardEntry;
use photo_domain::ImageFormat;

use crate::model::quick_identify::{
    is_viewable_image_path, parse_clipboard_image_path, parse_uri_list_paths,
};

/// `text/uri-list`（freedesktop 的文件列表 MIME）
pub const URI_LIST_MIME: &str = "text/uri-list";

/// `image/png` MIME（X11 服务端按需懒转码用）
pub const PNG_MIME: &str = "image/png";

/// 强制走旧的「解码 → PNG」路径（冒烟与诊断用；见 [`legacy_png_forced`]）。
static LEGACY_PNG: AtomicBool = AtomicBool::new(false);

/// 测试覆盖 X11 单次直发/分块上限（0 = 使用 X server `maximum_request_bytes` 自动计算）。
static TEST_X11_CHUNK_CAP: AtomicUsize = AtomicUsize::new(0);

/// 冒烟 / 诊断：把「原字节挂剪贴板」关掉，验证回退路径（解码 → PNG）仍然可用。
pub fn set_legacy_png(forced: bool) {
    LEGACY_PNG.store(forced, Ordering::Relaxed);
}

/// 冒烟 / 诊断：覆写 X11 `INCR` 分块大小上限（字节；设 0 恢复默认）。
pub fn set_test_x11_chunk_cap(bytes: usize) {
    TEST_X11_CHUNK_CAP.store(bytes, Ordering::Relaxed);
}

/// 是否走旧的 PNG 路径：程序内开关，或 `PHOTO_CLIPBOARD_LEGACY_PNG=1`。
pub fn legacy_png_forced() -> bool {
    LEGACY_PNG.load(Ordering::Relaxed)
        || std::env::var_os("PHOTO_CLIPBOARD_LEGACY_PNG").is_some_and(|v| v == "1")
}

/// 该格式能否原样放进剪贴板（返回它自己的 MIME）。
///
/// RAW 由调用方提取内嵌 JPEG 后走 [`copy_image_bytes`]，这里返回 `None` 区分常规图。
pub fn image_mime_for(format: &ImageFormat) -> Option<&'static str> {
    match format {
        ImageFormat::Jpeg => Some("image/jpeg"),
        ImageFormat::Png => Some("image/png"),
        ImageFormat::WebP => Some("image/webp"),
        ImageFormat::Gif => Some("image/gif"),
        ImageFormat::Tiff => Some("image/tiff"),
        ImageFormat::Bmp => Some("image/bmp"),
        ImageFormat::Heif => Some("image/heif"),
        ImageFormat::Raw(_) | ImageFormat::Other => None,
    }
}

/// `text/uri-list` 的一行：RFC 8089 的 `file://` URI（CRLF 结尾）。
///
/// 编码规则与 arboard 的 `set_file_list` 对齐（非 ASCII 一并按 UTF-8 百分号编码），
/// 这样「把路径粘进文件管理器 / 文本框」的行为和以前一致。
pub fn uri_list(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let absolute = if raw.starts_with('/') {
        raw.to_string()
    } else {
        format!("/{raw}")
    };
    format!("file://{}\r\n", percent_encode_uri(&absolute))
}

/// 百分号编码：字母数字与 `-._~/!$&()*+,=:@` 原样保留（含 UTF-8 多字节按字节编码）。
///
/// 采用白名单而不是黑名单：路径里任何奇怪的字节都被编码，不会破坏 URI 语法。
fn percent_encode_uri(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.as_bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-'
                    | b'.'
                    | b'_'
                    | b'~'
                    | b'/'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b'='
                    | b':'
                    | b'@'
            );
        if keep {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// 把常规图片文件原字节 + 文件路径挂上剪贴板。
///
/// 失败 / 平台不支持时返回 `Err`，调用方回退到「解码 → PNG」。
pub fn copy_file_as_image(path: &Path, mime: &str) -> Result<(), String> {
    // 应用里的 `source.path` 一定是绝对路径，但探针 / 冒烟可能给相对路径：
    // `std::path::absolute` 只做拼接（不碰文件系统），拼出来的 file URI 才是对的。
    let path = &std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let bytes = std::fs::read(path).map_err(|e| format!("读取源文件失败：{e}"))?;
    let uri = uri_list(path);
    copy_payload(bytes, mime, Some(uri))
}

/// 把内存中的图片字节（如 RAW 提取的内嵌 JPG）挂上剪贴板（不附带原文件路径 URI）。
///
/// 失败 / 平台不支持时返回 `Err`，调用方回退到「解码 → PNG」。
pub fn copy_image_bytes(bytes: Vec<u8>, mime: &str) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("图片字节为空".to_string());
    }
    copy_payload(bytes, mime, None)
}

fn copy_payload(bytes: Vec<u8>, mime: &str, uri: Option<String>) -> Result<(), String> {
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "android", target_os = "emscripten"))
    ))]
    {
        platform::copy(bytes, mime, uri)
    }
    #[cfg(not(all(
        unix,
        not(any(target_os = "macos", target_os = "android", target_os = "emscripten"))
    )))]
    {
        let _ = (bytes, mime, uri);
        Err("此平台没有「原字节挂剪贴板」后端".to_string())
    }
}

/// 把编码后的图片字节（如 JPEG/WebP）按 EXIF Orientation 旋正后转码为 PNG（供 X11 按需懒转码用）。
/// 若传入 `max_bytes` 且在 Wayland/Xwayland 桥接下超出单次直传上限（如 44MP 照片转 PNG 达 50MB+），
/// 自动按长边 2560 缩放重编码，避免触发 GNOME Mutter Xwayland 桥接器对多块 `INCR` 的滞留。
pub(crate) fn transcode_to_png_oriented(
    bytes: &[u8],
    wayland_direct_limit: Option<usize>,
) -> Result<Vec<u8>, String> {
    use image::ImageDecoder;
    use image::metadata::Orientation;
    use std::io::Cursor;

    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("识别图片格式失败：{e}"))?;
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| format!("创建图片解码器失败：{e}"))?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(decoder)
        .map_err(|e| format!("解码图片失败：{e}"))?;
    img.apply_orientation(orientation);

    let encode = |im: &image::DynamicImage| -> Result<Vec<u8>, String> {
        let mut out = Cursor::new(Vec::new());
        im.write_to(&mut out, image::ImageFormat::Png)
            .map_err(|e| format!("编码 PNG 失败：{e}"))?;
        Ok(out.into_inner())
    };

    let png = encode(&img)?;
    if let Some(limit) = wayland_direct_limit
        && png.len() > limit
        && img.width().max(img.height()) > 2560
    {
        let scaled = img.resize(2560, 2560, image::imageops::FilterType::Triangle);
        if let Ok(smaller) = encode(&scaled)
            && smaller.len() < png.len()
        {
            return Ok(smaller);
        }
    }
    Ok(png)
}

#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "android", target_os = "emscripten"))
))]
mod platform {
    use super::{PNG_MIME, TEST_X11_CHUNK_CAP, URI_LIST_MIME, transcode_to_png_oriented};
    use std::collections::HashMap;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::{Duration, Instant};

    /// 决定后端尝试顺序：Wayland 可用时优先试 data-control，失败后若 X11（含 Xwayland）
    /// 可用则自动回退（GNOME Mutter 不支持 wlr-data-control，必须靠此回退才能走 Xwayland）。
    pub(super) fn copy(bytes: Vec<u8>, mime: &str, uri: Option<String>) -> Result<(), String> {
        let has_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        let has_x11 = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());

        if has_wayland {
            match wayland_copy(&bytes, mime, uri.as_deref()) {
                Ok(()) => return Ok(()),
                Err(wl_err) if has_x11 => {
                    tracing::debug!(
                        "Wayland data-control 剪贴板不可用（{wl_err}），自动回退 X11/Xwayland"
                    );
                    return x11_copy(bytes, mime, uri)
                        .map_err(|x11_err| format!("{wl_err}；回退 X11 失败：{x11_err}"));
                }
                Err(wl_err) => return Err(wl_err),
            }
        }

        if has_x11 {
            return x11_copy(bytes, mime, uri);
        }

        Err("没有可用的剪贴板后端（WAYLAND_DISPLAY / DISPLAY 都没设）".to_string())
    }

    // ── Wayland：wl-clipboard-rs 的 data-control ──

    fn wayland_copy(bytes: &[u8], mime: &str, uri: Option<&str>) -> Result<(), String> {
        use wl_clipboard_rs::copy::{ClipboardType, MimeSource, MimeType, Options, Source};

        let mut opts = Options::new();
        opts.clipboard(ClipboardType::Regular);
        let mut sources = vec![MimeSource {
            source: Source::Bytes(bytes.to_vec().into_boxed_slice()),
            mime_type: MimeType::Specific(mime.to_string()),
        }];
        if let Some(uri) = uri {
            sources.push(MimeSource {
                source: Source::Bytes(uri.as_bytes().to_vec().into_boxed_slice()),
                mime_type: MimeType::Specific(URI_LIST_MIME.to_string()),
            });
        }
        // 默认 foreground(false)：库自己起线程服务，这里立即返回；拿不到所有权会同步报错。
        opts.copy_multi(sources)
            .map_err(|e| format!("Wayland 挂剪贴板失败：{e}"))
    }

    // ── X11 / Xwayland：支持 ICCCM INCR 分块传输与按需懒转 image/png 的 selection 服务器 ──

    /// 服务线程句柄。**不能 drop 掉连接**（drop 即失去所有权），所以句柄留到进程退出；
    /// 新一次复制时旧线程会收到 `SelectionClear` 自行退出。
    static X11_OWNER: OnceLock<Mutex<Option<std::thread::JoinHandle<()>>>> = OnceLock::new();

    /// 进行中的 ICCCM `INCR` 增量分块传输状态（以 `(requestor, property)` 唯一标识）。
    struct IncrTransfer {
        target: u32,
        data: Arc<Vec<u8>>,
        offset: usize,
        last_activity: Instant,
    }

    /// 计算安全的 X11 单次直发上限与 INCR 分块大小。
    ///
    /// - `direct_limit`：单次 `ChangeProperty` 可安全直发的最大字节数（`max_request_bytes - 4096`）。
    ///   只有在负载真正超过 X server 请求上限时才启用 `INCR`——实测 GNOME Mutter 的 Xwayland
    ///   桥接器对小图/中图直传完全可靠，而对 `INCR` 多块存在已知滞留（仅转发首块到 Wayland pipe）。
    /// - `incr_chunk`：真正触发 `INCR` 时的单块大小（ICCCM 2.7.2 建议 `<= max_request_bytes / 4`）。
    fn compute_limits(max_request_bytes: usize) -> (usize, usize) {
        let test_cap = TEST_X11_CHUNK_CAP.load(Ordering::Relaxed);
        if test_cap > 0 {
            let cap = test_cap.max(1024);
            return (cap, cap);
        }
        let direct_limit = max_request_bytes.saturating_sub(4096).max(1024);
        let incr_chunk = (direct_limit / 4).clamp(64 * 1024, 1024 * 1024).min(direct_limit);
        (direct_limit, incr_chunk)
    }

    struct ServeAtoms {
        targets: u32,
        timestamp: u32,
        incr: u32,
        primary_mime: u32,
        png_mime: u32,
    }

    fn x11_copy(bytes: Vec<u8>, mime: &str, uri: Option<String>) -> Result<(), String> {
        use x11rb::connection::{Connection, RequestConnection as _};
        use x11rb::protocol::xproto::{
            Atom, ConnectionExt as _, CreateWindowAux, EventMask, WindowClass,
        };
        use x11rb::{COPY_DEPTH_FROM_PARENT, CURRENT_TIME};

        let (conn, screen_num) =
            x11rb::connect(None).map_err(|e| format!("连不上 X 服务器：{e}"))?;
        let max_req = conn.maximum_request_bytes();
        let (direct_limit, chunk_size) = compute_limits(max_req);
        let under_xwayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        let screen = conn.setup().roots[screen_num].clone();
        let win = conn.generate_id().map_err(|e| e.to_string())?;
        conn.create_window(
            COPY_DEPTH_FROM_PARENT,
            win,
            screen.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            screen.root_visual,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .map_err(|e| e.to_string())?
        .check()
        .map_err(|e| e.to_string())?;

        let intern = |name: &str| -> Result<Atom, String> {
            conn.intern_atom(false, name.as_bytes())
                .map_err(|e| e.to_string())?
                .reply()
                .map_err(|e| e.to_string())
                .map(|reply| reply.atom)
        };
        let clipboard = intern("CLIPBOARD")?;
        let targets = intern("TARGETS")?;
        let timestamp = intern("TIMESTAMP")?;
        let incr = intern("INCR")?;
        let mime_atom = intern(mime)?;
        let png_atom = intern(PNG_MIME)?;
        let uri_atom = intern(URI_LIST_MIME)?;
        let utf8_atom = intern("UTF8_STRING")?;

        conn.set_selection_owner(win, clipboard, CURRENT_TIME)
            .map_err(|e| e.to_string())?
            .check()
            .map_err(|e| e.to_string())?;
        let owner = conn
            .get_selection_owner(clipboard)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?
            .owner;
        if owner != win {
            return Err("X11 剪贴板所有权没拿到（被别的客户端占着）".to_string());
        }

        // 保持 TARGETS 顺序确定：原始图片 MIME 在前（优先零转码），非 PNG 时附带惰性 image/png，
        // 仅常规图附带 text/uri-list 与 UTF8_STRING（RAW 内嵌 JPG 不附带 .RW2 路径）。
        let mut target_order: Vec<Atom> = vec![targets, timestamp, mime_atom];
        let offer_lazy_png = mime != PNG_MIME;
        if offer_lazy_png {
            target_order.push(png_atom);
        }

        let mut static_data: HashMap<Atom, Arc<Vec<u8>>> = HashMap::new();
        static_data.insert(mime_atom, Arc::new(bytes));
        if let Some(uri) = uri {
            let uri_bytes = Arc::new(uri.into_bytes());
            static_data.insert(uri_atom, Arc::clone(&uri_bytes));
            // 顺带挂 UTF8 文本：常规文件路径可以直接粘进文本框 / 终端
            static_data.insert(utf8_atom, uri_bytes);
            target_order.push(uri_atom);
            target_order.push(utf8_atom);
        }

        let atoms = ServeAtoms {
            targets,
            timestamp,
            incr,
            primary_mime: mime_atom,
            png_mime: png_atom,
        };

        let handle = std::thread::Builder::new()
            .name("pt-clipboard-x11".to_string())
            .spawn(move || {
                serve(
                    conn,
                    atoms,
                    target_order,
                    static_data,
                    offer_lazy_png,
                    direct_limit,
                    chunk_size,
                    under_xwayland,
                )
            })
            .map_err(|e| format!("启动剪贴板服务线程失败：{e}"))?;
        if let Ok(mut guard) = X11_OWNER.get_or_init(|| Mutex::new(None)).lock() {
            *guard = Some(handle);
        }
        Ok(())
    }

    /// 写入属性：小于等于 `direct_limit` 一次性写入；超出则启动标准 ICCCM `INCR` 增量分块传输。
    #[allow(clippy::too_many_arguments)]
    fn send_bytes<C: x11rb::connection::Connection>(
        conn: &C,
        requestor: u32,
        property: u32,
        target: u32,
        incr_atom: u32,
        bytes: Arc<Vec<u8>>,
        direct_limit: usize,
        active_incr: &mut HashMap<(u32, u32), IncrTransfer>,
    ) -> bool {
        use x11rb::protocol::xproto::{ChangeWindowAttributesAux, ConnectionExt as _, EventMask, PropMode};
        use x11rb::wrapper::ConnectionExt as _;

        if bytes.len() <= direct_limit {
            return conn
                .change_property8(PropMode::REPLACE, requestor, property, target, &bytes)
                .is_ok();
        }

        // 订阅 requestor 窗口的 PropertyChange 事件（按连接隔离，不干扰对方自身事件掩码），
        // 以便监听对方删除属性后发送下一块。
        if conn
            .change_window_attributes(
                requestor,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )
            .is_err()
        {
            return false;
        }
        let lower_bound = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        if conn
            .change_property32(
                PropMode::REPLACE,
                requestor,
                property,
                incr_atom,
                &[lower_bound],
            )
            .is_err()
        {
            return false;
        }
        active_incr.insert(
            (requestor, property),
            IncrTransfer {
                target,
                data: bytes,
                offset: 0,
                last_activity: Instant::now(),
            },
        );
        true
    }

    /// 应答 selection 请求与 INCR 分块事件，直到失去所有权且无活跃 INCR 传输。
    #[allow(clippy::too_many_arguments)]
    fn serve<C: x11rb::connection::Connection>(
        conn: C,
        atoms: ServeAtoms,
        target_order: Vec<u32>,
        static_data: HashMap<u32, Arc<Vec<u8>>>,
        offer_lazy_png: bool,
        direct_limit: usize,
        chunk_size: usize,
        under_xwayland: bool,
    ) {
        use x11rb::NONE;
        use x11rb::protocol::Event;
        use x11rb::protocol::xproto::{
            AtomEnum, ConnectionExt as _, EventMask, PropMode, Property, SELECTION_NOTIFY_EVENT,
            SelectionNotifyEvent,
        };
        use x11rb::wrapper::ConnectionExt as _;

        let mut lazy_png: Option<Option<Arc<Vec<u8>>>> = None;
        let mut active_incr: HashMap<(u32, u32), IncrTransfer> = HashMap::new();
        let mut owned = true;
        const INCR_STALE_TIMEOUT: Duration = Duration::from_secs(30);

        loop {
            let Ok(event) = conn.wait_for_event() else {
                break;
            };
            let now = Instant::now();
            active_incr.retain(|_, tx| now.duration_since(tx.last_activity) < INCR_STALE_TIMEOUT);

            match event {
                Event::SelectionRequest(request) => {
                    // ICCCM：请求方把 property 留空时，用 target 当属性名
                    let property = if request.property == NONE {
                        request.target
                    } else {
                        request.property
                    };
                    let served = if request.target == atoms.targets {
                        conn.change_property32(
                            PropMode::REPLACE,
                            request.requestor,
                            property,
                            AtomEnum::ATOM,
                            &target_order,
                        )
                        .is_ok()
                    } else if request.target == atoms.timestamp {
                        conn.change_property32(
                            PropMode::REPLACE,
                            request.requestor,
                            property,
                            AtomEnum::INTEGER,
                            &[request.time],
                        )
                        .is_ok()
                    } else if let Some(bytes) = static_data.get(&request.target) {
                        send_bytes(
                            &conn,
                            request.requestor,
                            property,
                            request.target,
                            atoms.incr,
                            Arc::clone(bytes),
                            direct_limit,
                            &mut active_incr,
                        )
                    } else if offer_lazy_png && request.target == atoms.png_mime {
                        let png_opt = lazy_png.get_or_insert_with(|| {
                            let src = static_data.get(&atoms.primary_mime)?;
                            let wl_cap = under_xwayland.then_some(direct_limit);
                            match transcode_to_png_oriented(src, wl_cap) {
                                Ok(png) => Some(Arc::new(png)),
                                Err(e) => {
                                    tracing::warn!("剪贴板按需转码 image/png 失败：{e}");
                                    None
                                }
                            }
                        });
                        if let Some(png_bytes) = png_opt {
                            send_bytes(
                                &conn,
                                request.requestor,
                                property,
                                request.target,
                                atoms.incr,
                                Arc::clone(png_bytes),
                                direct_limit,
                                &mut active_incr,
                            )
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    let reply = SelectionNotifyEvent {
                        response_type: SELECTION_NOTIFY_EVENT,
                        sequence: request.sequence,
                        time: request.time,
                        requestor: request.requestor,
                        selection: request.selection,
                        target: request.target,
                        property: if served { property } else { NONE },
                    };
                    let _ = conn.send_event(false, request.requestor, EventMask::NO_EVENT, reply);
                    let _ = conn.flush();
                }
                Event::PropertyNotify(ev) if ev.state == Property::DELETE => {
                    let key = (ev.window, ev.atom);
                    let mut remove = false;
                    if let Some(tx) = active_incr.get_mut(&key) {
                        tx.last_activity = now;
                        if tx.offset < tx.data.len() {
                            let end = (tx.offset + chunk_size).min(tx.data.len());
                            let ok = conn
                                .change_property8(
                                    PropMode::REPLACE,
                                    ev.window,
                                    ev.atom,
                                    tx.target,
                                    &tx.data[tx.offset..end],
                                )
                                .is_ok();
                            let _ = conn.flush();
                            if ok {
                                tx.offset = end;
                            } else {
                                remove = true;
                            }
                        } else {
                            // 所有分块均已被对方取走并删除，发 0 字节属性标志 INCR 结束
                            let _ = conn.change_property8(
                                PropMode::REPLACE,
                                ev.window,
                                ev.atom,
                                tx.target,
                                &[],
                            );
                            let _ = conn.flush();
                            remove = true;
                        }
                    }
                    if remove {
                        active_incr.remove(&key);
                    }
                    if !owned && active_incr.is_empty() {
                        break;
                    }
                }
                Event::SelectionClear(_) => {
                    owned = false;
                    if active_incr.is_empty() {
                        break;
                    }
                }
                _ => {}
            }
        }
    }
}

/// 前台在 UI 线程读取到的 GPUI 剪贴板快照（供后台线程解析与兜底）。
#[derive(Debug, Clone, Default)]
pub struct GpuiClipboardSnapshot {
    pub image_bytes: Option<Vec<u8>>,
    pub paths: Vec<PathBuf>,
    pub text: Option<String>,
}

/// 在 UI 线程抓取一次 GPUI 剪贴板条目快照（不会阻塞后台 IO）。
pub fn snapshot_gpui_clipboard(cx: &gpui_kit::App) -> GpuiClipboardSnapshot {
    let Some(item) = cx.read_from_clipboard() else {
        return GpuiClipboardSnapshot::default();
    };
    let mut snapshot = GpuiClipboardSnapshot {
        text: item.text(),
        ..Default::default()
    };
    for entry in item.entries() {
        match entry {
            ClipboardEntry::Image(img) if snapshot.image_bytes.is_none() => {
                if !img.bytes.is_empty() {
                    snapshot.image_bytes = Some(img.bytes.clone());
                }
            }
            ClipboardEntry::ExternalPaths(ext) => {
                snapshot.paths.extend(ext.paths().iter().cloned());
            }
            _ => {}
        }
    }
    snapshot
}

/// 从系统剪贴板读取到的图片载荷。
#[derive(Debug, Clone)]
pub enum ClipboardImagePayload {
    /// 编码后的图片字节（PNG / JPEG / WebP 等）
    EncodedBytes(Vec<u8>),
    /// 解码后的 RGBA8 像素数据（`arboard::get_image()`）
    Rgba {
        width: u32,
        height: u32,
        bytes: Vec<u8>,
    },
    /// 剪贴板携带的本地可读图片文件路径
    FilePath(PathBuf),
}

const WAYLAND_READ_IMAGE_MIMES: [&str; 6] = [
    "image/png",
    "image/jpeg",
    "image/webp",
    "image/bmp",
    "image/tiff",
    "image/gif",
];

/// 从系统剪贴板读取图片或本地图片文件（应在后台线程调用）：
/// 1. Linux Wayland（`WAYLAND_DISPLAY` 非空）优先走 `wl-clipboard-rs` 多 MIME + `text/uri-list`；
/// 2. GPUI 快照兜底（覆盖 GNOME Mutter Wayland 无 `data-control` 及 X11 多格式）；
/// 3. 临时 `arboard::Clipboard` 跨平台兜底（Windows / macOS / X11 / Xwayland）；
/// 4. GPUI 快照文本路径兜底。
pub fn read_clipboard_image(snapshot: GpuiClipboardSnapshot) -> Result<ClipboardImagePayload, String> {
    read_clipboard_image_with_system(snapshot, true)
}

fn read_clipboard_image_with_system(
    snapshot: GpuiClipboardSnapshot,
    use_system_backends: bool,
) -> Result<ClipboardImagePayload, String> {
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "android", target_os = "emscripten"))
    ))]
    if use_system_backends
        && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        && let Some(payload) = read_wayland_clipboard_image()
    {
        return Ok(payload);
    }

    if let Some(bytes) = snapshot.image_bytes.filter(|b| !b.is_empty()) {
        return Ok(ClipboardImagePayload::EncodedBytes(bytes));
    }
    if let Some(path) = first_existing_viewable_file(&snapshot.paths) {
        return Ok(ClipboardImagePayload::FilePath(path));
    }

    if use_system_backends && let Some(payload) = read_arboard_clipboard_image() {
        return Ok(payload);
    }

    if let Some(text) = snapshot.text.as_deref()
        && let Some(path) = parse_clipboard_image_path(text)
        && path.is_file()
    {
        return Ok(ClipboardImagePayload::FilePath(path));
    }

    Err("剪贴板中没有图片或本地图片文件".to_string())
}

fn first_existing_viewable_file(paths: &[PathBuf]) -> Option<PathBuf> {
    paths
        .iter()
        .find(|p| p.is_file() && is_viewable_image_path(p))
        .cloned()
}

fn read_arboard_clipboard_image() -> Option<ClipboardImagePayload> {
    // 刻意创建临时实例而不借用 CLIPBOARD_OWNER，避免与写侧后台服务或锁竞争
    let mut clipboard = arboard::Clipboard::new().ok()?;
    if let Ok(img) = clipboard.get_image()
        && img.width > 0
        && img.height > 0
        && !img.bytes.is_empty()
    {
        return Some(ClipboardImagePayload::Rgba {
            width: img.width as u32,
            height: img.height as u32,
            bytes: img.bytes.into_owned(),
        });
    }
    if let Ok(files) = clipboard.get().file_list()
        && let Some(path) = first_existing_viewable_file(&files)
    {
        return Some(ClipboardImagePayload::FilePath(path));
    }
    if let Ok(text) = clipboard.get_text()
        && let Some(path) = parse_clipboard_image_path(&text)
        && path.is_file()
    {
        return Some(ClipboardImagePayload::FilePath(path));
    }
    None
}

#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "android", target_os = "emscripten"))
))]
fn read_wayland_clipboard_image() -> Option<ClipboardImagePayload> {
    use std::io::Read as _;
    use wl_clipboard_rs::paste::{ClipboardType, MimeType, Seat, get_contents};

    for mime in WAYLAND_READ_IMAGE_MIMES {
        if let Ok((mut reader, _)) =
            get_contents(ClipboardType::Regular, Seat::Unspecified, MimeType::Specific(mime))
        {
            let mut bytes = Vec::new();
            if reader.read_to_end(&mut bytes).is_ok() && !bytes.is_empty() {
                return Some(ClipboardImagePayload::EncodedBytes(bytes));
            }
        }
    }

    if let Ok((mut reader, _)) = get_contents(
        ClipboardType::Regular,
        Seat::Unspecified,
        MimeType::Specific(URI_LIST_MIME),
    ) {
        let mut raw = Vec::new();
        if reader.read_to_end(&mut raw).is_ok() && !raw.is_empty() {
            let paths = parse_uri_list_paths(&raw);
            if let Some(path) = first_existing_viewable_file(&paths) {
                return Some(ClipboardImagePayload::FilePath(path));
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_image_mime_for_maps_viewable_formats_and_rejects_raw() {
        assert_eq!(image_mime_for(&ImageFormat::Jpeg), Some("image/jpeg"));
        assert_eq!(image_mime_for(&ImageFormat::Png), Some("image/png"));
        assert_eq!(image_mime_for(&ImageFormat::WebP), Some("image/webp"));
        assert_eq!(image_mime_for(&ImageFormat::Raw("NEF".into())), None);
        assert_eq!(image_mime_for(&ImageFormat::Other), None);
    }

    #[test]
    fn test_uri_list_percent_encodes_spaces_and_cjk_but_keeps_slashes() {
        let uri = uri_list(&PathBuf::from("/home/huang/图片/我的 照片.jpg"));
        assert_eq!(
            uri,
            "file:///home/huang/%E5%9B%BE%E7%89%87/%E6%88%91%E7%9A%84%20%E7%85%A7%E7%89%87.jpg\r\n"
        );
        assert!(uri.ends_with("\r\n"));
    }

    #[test]
    fn test_uri_list_encodes_hash_and_keeps_plain_path() {
        // `#` 是 URI 片段分隔符，必须编码，否则文件管理器会截断路径
        assert_eq!(
            uri_list(&PathBuf::from("/tmp/a#b/c.jpg")),
            "file:///tmp/a%23b/c.jpg\r\n"
        );
        assert_eq!(uri_list(&PathBuf::from("/tmp/x.jpg")), "file:///tmp/x.jpg\r\n");
    }

    #[test]
    fn test_transcode_to_png_oriented_decodes_jpeg_to_valid_png() {
        let mut jpeg = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(12, 8, image::Rgb([40, 120, 200])))
            .write_to(&mut jpeg, image::ImageFormat::Jpeg)
            .unwrap();
        let png = transcode_to_png_oriented(&jpeg.into_inner(), None).expect("JPEG 转 PNG 应成功");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoded = image::load_from_memory(&png).expect("应能解出有效 PNG");
        assert_eq!((decoded.width(), decoded.height()), (12, 8));
    }

    #[test]
    fn test_copy_image_bytes_rejects_empty_slice() {
        let err = copy_image_bytes(Vec::new(), "image/jpeg").unwrap_err();
        assert!(err.contains("为空"));
    }

    #[test]
    fn test_read_clipboard_image_prefers_snapshot_bytes_and_parses_paths() {
        let snap = GpuiClipboardSnapshot {
            image_bytes: Some(vec![1, 2, 3, 4]),
            paths: Vec::new(),
            text: None,
        };
        match read_clipboard_image_with_system(snap, false).expect("快照字节应命中") {
            ClipboardImagePayload::EncodedBytes(b) => assert_eq!(b, vec![1, 2, 3, 4]),
            other => panic!("unexpected payload: {other:?}"),
        }

        let dir = std::env::temp_dir().join(format!("ftpt-clip-read-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let img_path = dir.join("中文 鸟图.jpg");
        std::fs::write(&img_path, b"fake-jpeg").unwrap();

        let snap_uri = GpuiClipboardSnapshot {
            image_bytes: None,
            paths: Vec::new(),
            text: Some(uri_list(&img_path)),
        };
        match read_clipboard_image_with_system(snap_uri, false).expect("快照 URI 文本应命中") {
            ClipboardImagePayload::FilePath(p) => assert_eq!(p, img_path),
            other => panic!("unexpected payload: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
