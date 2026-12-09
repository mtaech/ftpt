//! Linux 启动时自更新桌面快捷方式与 hicolor 图标（.desktop → 应用菜单 & 任务栏图标）
//!
//! 支持两种发布形态：
//! 1. **AppImage 形态**（检测到非空 `APPIMAGE` 环境变量）：
//!    - `current_exe()` 指向退出即消失的 `/tmp/.mount_...`，绝不能写入 `.desktop`；
//!    - `Exec=` 指向真实持久的 `$APPIMAGE` 绝对路径（按 Freedesktop 规范转义空格与特殊字符，并附 `%F`）；
//!    - 将 AppDir 内置的多尺寸 PNG 图标（`48x48`、`128x128`、`256x256`、`512x512`）及可选
//!      `scalable/apps/ftpt.svg` 持久化复制到 `${XDG_DATA_HOME:-~/.local/share}/icons/hicolor/`
//!      （KDE Plasma 在 `index.theme` 缺 `scalable/apps` 时仅靠 SVG 不显示，必须带 PNG），
//!      并在 `.desktop` 写规范 `Icon=ftpt`，确保 `QIcon::fromTheme("ftpt")` 与桌面菜单均稳定命中。
//! 2. **便携目录形态**（tar.gz 解包，`exe_dir/models/` 存在）：
//!    - `Exec=` 指向当前 `current_exe()`，若同级存在 `icon.png` 同样安装到 hicolor 图标主题（失败时回退绝对路径）。
//! 3. **开发态**（`cargo run`，既无 `APPIMAGE` 也无 `exe_dir/models/`）：no-op，不碰用户菜单。
//!
//! 隔离与逃生开关：
//! - 遵循 `XDG_DATA_HOME`（冒烟与单测可完全隔离，不污染真实 `~/.local/share`）；
//! - 设置 `PHOTO_SKIP_DESKTOP_ENTRY=1` 可完全跳过桌面集成刷新；
//! - 所有文件均按内容比对写入（内容未变则跳过，避免 mtime 抖动）；仅在 `.desktop` 或图标实际变更时，
//!   在后台线程 best-effort 刷新 `gtk-update-icon-cache`、`update-desktop-database` 与 `kbuildsycoca6/5`。
//!
//! `APP_ID` 同时是 `main.rs` 中 `WindowOptions.app_id`（Wayland `app_id` / X11 `WM_CLASS`）、
//! `.desktop` 文件名（`ftpt.desktop`）、`StartupWMClass` 与图标主题名（`Icon=ftpt`），
//! 四方一致以保证任务栏图标与窗口分组准确绑定。

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// 应用标识：desktop 文件名 = StartupWMClass = Wayland app_id = Icon 主题名（= 二进制名）
pub const APP_ID: &str = "ftpt";
/// 菜单显示名（与窗口标题一致）
pub const DISPLAY_NAME: &str = "Photo Tool";
/// 默认支持的图像 MIME 类型列表（JPEG/PNG/TIFF/WebP 及常见相机 RAW）
pub const MIME_TYPES: &str = "image/jpeg;image/png;image/tiff;image/webp;image/x-dcraw;image/x-nikon-nef;image/x-canon-cr2;image/x-sony-arw;image/x-adobe-dng;image/x-fuji-raf;image/x-panasonic-rw2;";

/// 持久化安装到用户 hicolor 主题的标准 PNG 尺寸目录
const HICOLOR_PNG_SIZES: &[&str] = &[
    "16x16", "24x24", "32x32", "48x48", "64x64", "96x96", "128x128", "192x192", "256x256",
    "512x512",
];
/// 仅有单张 PNG 源图标时，至少落盘这两个常用高分尺寸（兼容 KDE Plasma / GNOME 高分屏）
const FALLBACK_PNG_SIZES: &[&str] = &["256x256", "512x512"];

#[derive(Debug, thiserror::Error)]
pub enum DesktopEntryError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("无法定位用户数据目录（XDG_DATA_HOME / HOME 均不可用）")]
    NoDataDir,
}

/// 桌面集成的启动目标（区分 AppImage 与普通便携目录）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchTarget {
    /// 运行在 AppImage 中：`appimage` 为真实持久的 `.AppImage` 路径，
    /// `appdir` 为只读挂载根（`$APPDIR`），`exe_dir` 为 `current_exe()` 父目录。
    AppImage {
        appimage: PathBuf,
        appdir: Option<PathBuf>,
        exe_dir: Option<PathBuf>,
    },
    /// 运行在解压即用的便携目录中（`exe_dir/models/` 存在）。
    Portable { exe: PathBuf },
}

/// 刷新结果摘要（便于日志与单测断言）
#[derive(Debug, Clone, PartialEq, Eq)]
struct RefreshOutcome {
    desktop_path: PathBuf,
    desktop_changed: bool,
    icons_changed: bool,
}

/// 是否通过 `PHOTO_SKIP_DESKTOP_ENTRY` 逃生开关禁用了桌面集成刷新
pub fn is_desktop_entry_disabled() -> bool {
    is_skip_env_enabled(std::env::var_os("PHOTO_SKIP_DESKTOP_ENTRY"))
}

fn is_skip_env_enabled(val: Option<OsString>) -> bool {
    let Some(v) = val else {
        return false;
    };
    let s = v.to_string_lossy();
    matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
}

/// 便携布局判据：exe 同级有 models/ 目录（打包形态；与 app_state::data_root 一致，
/// 开发态产物旁没有 models/，不会被当成便携包）
pub fn is_portable_layout(exe_dir: &Path) -> bool {
    exe_dir.join("models").is_dir()
}

/// 当前可执行文件是否处于便携布局；是则返回 exe 绝对路径
pub fn portable_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    if is_portable_layout(dir) {
        Some(exe)
    } else {
        None
    }
}

/// 检测当前进程的启动形态（纯逻辑，显式传入环境与路径便于单测）：
/// 1. `APPIMAGE` 非空 → `LaunchTarget::AppImage`（绝不使用临时 `/tmp/.mount_*` 作为 Exec）
/// 2. 否则若 `current_exe` 同级有 `models/` → `LaunchTarget::Portable`
/// 3. 否则 → `None`（开发态 no-op）
fn detect_launch_target_from(
    appimage_env: Option<OsString>,
    appdir_env: Option<OsString>,
    current_exe: Option<PathBuf>,
    cwd: Option<&Path>,
) -> Option<LaunchTarget> {
    if let Some(raw_appimage) = appimage_env.filter(|v| !v.is_empty()) {
        let path = PathBuf::from(raw_appimage);
        let appimage = if path.is_absolute() {
            path
        } else if let Some(base) = cwd {
            base.join(path)
        } else {
            path
        };
        let exe_dir = current_exe.as_deref().and_then(|p| p.parent()).map(Path::to_path_buf);
        let appdir = appdir_env
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                // 兜底：若 exe 位于 <AppDir>/usr/bin/ftpt，可反推 <AppDir>
                let d = exe_dir.as_deref()?;
                if d.file_name().and_then(|n| n.to_str()) == Some("bin")
                    && d.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()) == Some("usr")
                {
                    d.parent().and_then(|p| p.parent()).map(Path::to_path_buf)
                } else {
                    None
                }
            });
        return Some(LaunchTarget::AppImage {
            appimage,
            appdir,
            exe_dir,
        });
    }

    let exe = current_exe?;
    let dir = exe.parent()?;
    if is_portable_layout(dir) {
        Some(LaunchTarget::Portable { exe })
    } else {
        None
    }
}

/// 检测当前进程的启动形态（读取进程环境与 `current_exe`）
pub fn detect_launch_target() -> Option<LaunchTarget> {
    detect_launch_target_from(
        std::env::var_os("APPIMAGE"),
        std::env::var_os("APPDIR"),
        std::env::current_exe().ok(),
        std::env::current_dir().ok().as_deref(),
    )
}

/// 按 Freedesktop Desktop Entry 规范转义 `Exec=` 中的可执行文件路径并包双引号。
///
/// 规范要求：
/// 1. 路径含空格或保留字符时用双引号包裹；
/// 2. 双引号内 `"`, `` ` ``, `$`, `\` 须加反斜杠转义，且因 `.desktop` string 值本身会先解析一次
///    反斜杠转义，需双写反斜杠（`\` → `\\\\`，`"` → `\\"`，`$` → `\\$`，`` ` `` → `` \\` ``）；
/// 3. 字面 `%` 须写作 `%%`，避免被解析为 Exec 字段码。
/// 按 Freedesktop Desktop Entry 规范转义 `Exec=` 可执行文件路径：
/// - 仅当路径含空格或规范保留字符（`" ' \ > < ~ | & ; $ * ? # ( ) \`` 等）时才加双引号；
/// - 无空格的普通路径（如 `/home/user/App/ftpt.AppImage`）保持裸路径，避免部分解析器把引号拼进可执行名；
/// - 无论是否加引号，字面量 `%` 一律转义为 `%%`（避免与 `%F` 字段码混淆）。
pub fn escape_exec_path(exe: &Path) -> String {
    let raw = exe.to_string_lossy();
    let needs_quotes = raw.chars().any(|c| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '\\' | '>' | '<' | '~' | '|' | '&' | ';' | '$' | '*' | '?' | '#'
                    | '(' | ')' | '`'
            )
    });
    if !needs_quotes {
        return raw.replace('%', "%%");
    }
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\\\\\"),
            '"' => out.push_str("\\\\\""),
            '$' => out.push_str("\\\\$"),
            '`' => out.push_str("\\\\`"),
            '%' => out.push_str("%%"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// 渲染 `.desktop` 内容（纯函数，便于单测）
///
/// - `Exec=` 路径按 Desktop Entry 规范按需转义并附 `%F`
/// - `Icon=` 为字面量（主题名 `ftpt` 或绝对路径），**不加引号**（引号会进值本身）
/// - `Keywords=` 包含 `ftpt` 与中英文检索词，保证在 KDE Kickoff / KRunner / GNOME 中搜 `ftpt` 或中文都能命中
pub fn render_entry(exe: &Path, icon: Option<&Path>) -> String {
    let mut s = String::new();
    s.push_str("[Desktop Entry]\n");
    s.push_str("Type=Application\n");
    s.push_str(&format!("Name={DISPLAY_NAME}\n"));
    s.push_str("GenericName=Photo Management and Culling\n");
    s.push_str("GenericName[zh_CN]=照片管理与筛选\n");
    s.push_str("Comment=Browse, cull, recognize species, and convert photos\n");
    s.push_str("Comment[zh_CN]=浏览、标记、识别与转换照片\n");
    s.push_str(&format!("Exec={} %F\n", escape_exec_path(exe)));
    if let Some(icon) = icon {
        s.push_str(&format!("Icon={}\n", icon.display()));
    }
    s.push_str("Terminal=false\n");
    s.push_str("Categories=Graphics;Photography;Viewer;\n");
    s.push_str("Keywords=ftpt;photo;bird;raw;cull;exif;viewer;\n");
    s.push_str("Keywords[zh_CN]=ftpt;照片;图片;看图;筛片;观鸟;鸟类识别;RAW;\n");
    s.push_str(&format!("MimeType={MIME_TYPES}\n"));
    s.push_str(&format!("StartupWMClass={APP_ID}\n"));
    s.push_str("StartupNotify=false\n");
    s
}

/// 用户数据根目录：`$XDG_DATA_HOME` → `$HOME/.local/share`
/// （空串按未设置，与 `photo_config::config_dir` 的口径一致）
fn data_home_dir() -> Result<PathBuf, DesktopEntryError> {
    data_home_dir_from(std::env::var_os("XDG_DATA_HOME"), std::env::var_os("HOME"))
}

fn data_home_dir_from(
    xdg_data_home: Option<OsString>,
    home: Option<OsString>,
) -> Result<PathBuf, DesktopEntryError> {
    if let Some(data_home) = xdg_data_home.filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(data_home));
    }
    if let Some(home) = home.filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(home).join(".local").join("share"));
    }
    Err(DesktopEntryError::NoDataDir)
}

/// 写入文本文件，内容没变则跳过。返回 true 表示真的写了（避免 mtime 抖动）。
fn write_if_changed(path: &Path, contents: &str) -> std::io::Result<bool> {
    if let Ok(existing) = std::fs::read_to_string(path) {
        if existing == contents {
            return Ok(false);
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, contents)?;
    Ok(true)
}

/// 复制二进制文件（图标等），字节内容一致则跳过。返回 true 表示实际写入/更新。
fn copy_if_changed(src: &Path, dst: &Path) -> std::io::Result<bool> {
    let bytes = std::fs::read(src)?;
    if bytes.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("源图标文件为空: {}", src.display()),
        ));
    }
    if let Ok(existing) = std::fs::read(dst) {
        if existing == bytes {
            return Ok(false);
        }
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(dst, bytes)?;
    Ok(true)
}

/// 从 AppDir 或 exe 目录收集并持久化安装多尺寸 hicolor 图标到 `<data_home>/icons/hicolor/`。
///
/// 返回 `(是否至少成功落盘一个 PNG 图标, 是否有任何图标文件发生新增/更新)`。
/// 优先复制 AppDir 内置的各尺寸 `usr/share/icons/hicolor/{48x48,128x128,256x256,512x512}/apps/ftpt.png`
/// 及 `scalable/apps/ftpt.svg`；若未找到分层 PNG，则回退复制单张源 PNG 到 `256x256` 与 `512x512`。
fn install_hicolor_icons(
    appdir: Option<&Path>,
    exe_dir: Option<&Path>,
    data_home: &Path,
) -> (bool, bool) {
    let hicolor_dst = data_home.join("icons").join("hicolor");
    let mut installed_png_sizes = 0usize;
    let mut any_changed = false;

    // 1. 优先安装 AppDir 内置的多尺寸 PNG（像素级精准，避免桌面缩放模糊）
    if let Some(root) = appdir {
        let src_hicolor = root.join("usr").join("share").join("icons").join("hicolor");
        for size in HICOLOR_PNG_SIZES {
            let src = src_hicolor.join(size).join("apps").join(format!("{APP_ID}.png"));
            if src.is_file() {
                let dst = hicolor_dst.join(size).join("apps").join(format!("{APP_ID}.png"));
                match copy_if_changed(&src, &dst) {
                    Ok(changed) => {
                        installed_png_sizes += 1;
                        any_changed |= changed;
                    }
                    Err(e) => {
                        tracing::warn!("安装 hicolor 图标失败 ({} -> {}): {e}", src.display(), dst.display());
                    }
                }
            }
        }
    }

    // 2. 补充安装矢量 SVG（GNOME / 高分缩略图友好；不替代 PNG）
    let mut svg_candidates: Vec<PathBuf> = Vec::new();
    if let Some(root) = appdir {
        svg_candidates.push(
            root.join("usr")
                .join("share")
                .join("icons")
                .join("hicolor")
                .join("scalable")
                .join("apps")
                .join(format!("{APP_ID}.svg")),
        );
        svg_candidates.push(root.join(format!("{APP_ID}.svg")));
    }
    if let Some(dir) = exe_dir {
        svg_candidates.push(dir.join(format!("{APP_ID}.svg")));
    }
    if let Some(src_svg) = svg_candidates.into_iter().find(|p| p.is_file()) {
        let dst_svg = hicolor_dst
            .join("scalable")
            .join("apps")
            .join(format!("{APP_ID}.svg"));
        match copy_if_changed(&src_svg, &dst_svg) {
            Ok(changed) => any_changed |= changed,
            Err(e) => tracing::warn!("安装 SVG 图标失败 ({}): {e}", src_svg.display()),
        }
    }

    // 3. 回退：若未能从 hicolor 目录装入任何 PNG（如单文件 icon.png 的便携包或精简 AppDir），
    //    定位单张源 PNG 并落盘到 256x256 与 512x512（保证 KDE Plasma / GNOME 均命中 PNG）。
    if installed_png_sizes == 0 {
        if let Some(src_png) = find_fallback_png(appdir, exe_dir) {
            for size in FALLBACK_PNG_SIZES {
                let dst = hicolor_dst.join(size).join("apps").join(format!("{APP_ID}.png"));
                match copy_if_changed(&src_png, &dst) {
                    Ok(changed) => {
                        installed_png_sizes += 1;
                        any_changed |= changed;
                    }
                    Err(e) => {
                        tracing::warn!("持久化回退 PNG 图标失败 ({} -> {}): {e}", src_png.display(), dst.display());
                    }
                }
            }
        }
    }

    (installed_png_sizes > 0, any_changed)
}

/// 定位单张回退 PNG 图标源（按 AppDir 根 `ftpt.png` → `icon.png` → `exe_dir/icon.png` → `exe_dir/ftpt.png`）
fn find_fallback_png(appdir: Option<&Path>, exe_dir: Option<&Path>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(root) = appdir {
        candidates.push(root.join(format!("{APP_ID}.png")));
        candidates.push(root.join("icon.png"));
    }
    if let Some(dir) = exe_dir {
        candidates.push(dir.join("icon.png"));
        candidates.push(dir.join(format!("{APP_ID}.png")));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// 把条目写进指定 applications 目录（目录显式传入便于单测）。
/// 返回 `Some(路径)` = 写入/更新了；`None` = 内容没变，跳过。
fn install_entry(
    dir: &Path,
    exe: &Path,
    icon: Option<&Path>,
) -> Result<Option<PathBuf>, DesktopEntryError> {
    let path = dir.join(format!("{APP_ID}.desktop"));
    let contents = render_entry(exe, icon);
    if write_if_changed(&path, &contents)? {
        Ok(Some(path))
    } else {
        Ok(None)
    }
}

/// 将指定启动目标刷新到给定的 `data_home` 目录（核心纯路径实现，便于隔离单测）。
fn refresh_into(target: &LaunchTarget, data_home: &Path) -> Result<RefreshOutcome, DesktopEntryError> {
    let applications_dir = data_home.join("applications");
    let (exec_path, icon_value, icons_changed) = match target {
        LaunchTarget::AppImage {
            appimage,
            appdir,
            exe_dir,
        } => {
            let (has_png, changed) =
                install_hicolor_icons(appdir.as_deref(), exe_dir.as_deref(), data_home);
            // AppImage 下绝不回退写 `/tmp/.mount_*` 路径：仅在持久化 PNG 成功时写主题名 `Icon=ftpt`
            let icon = has_png.then(|| PathBuf::from(APP_ID));
            (appimage.as_path(), icon, changed)
        }
        LaunchTarget::Portable { exe } => {
            let exe_dir = exe.parent();
            let (has_png, changed) = install_hicolor_icons(None, exe_dir, data_home);
            let icon = if has_png {
                Some(PathBuf::from(APP_ID))
            } else {
                // 极端情况（如 icons 目录不可写）：便携包仍可退回持久的 exe_dir/icon.png
                exe_dir
                    .map(|d| d.join("icon.png"))
                    .filter(|p| p.is_file())
            };
            (exe.as_path(), icon, changed)
        }
    };

    let desktop_path = applications_dir.join(format!("{APP_ID}.desktop"));
    let desktop_changed = install_entry(&applications_dir, exec_path, icon_value.as_deref())?.is_some();

    Ok(RefreshOutcome {
        desktop_path,
        desktop_changed,
        icons_changed,
    })
}

/// 后台静默 best-effort 刷新桌面环境图标与菜单缓存（KDE Plasma + GNOME）。
/// 绝不阻塞主线程、不向外抛错。
fn spawn_desktop_cache_refresh(data_home: PathBuf) {
    let _ = std::thread::Builder::new()
        .name("desktop-cache-refresh".into())
        .spawn(move || {
            let hicolor_dir = data_home.join("icons").join("hicolor");
            let apps_dir = data_home.join("applications");

            if hicolor_dir.is_dir() {
                run_silent("gtk-update-icon-cache", &["-f", "-t", "-q", &hicolor_dir.to_string_lossy()]);
            }
            if apps_dir.is_dir() {
                run_silent("update-desktop-database", &[&apps_dir.to_string_lossy()]);
            }
            // KDE Plasma 6 / 5 服务缓存全量刷新：若 kbuildsycoca6 不存在再试 kbuildsycoca5
            if !run_silent("kbuildsycoca6", &["--noincremental"]) {
                run_silent("kbuildsycoca5", &["--noincremental"]);
            }
        });
}

/// 静默执行外部辅助命令（剥离 AppImage 注入的 `LD_LIBRARY_PATH` 防宿主系统工具加载冲突）：
/// 返回 `true` 表示成功拉起该命令（无论退出码），`false` 表示未安装或无法启动。
fn run_silent(program: &str, args: &[&str]) -> bool {
    match Command::new(program)
        .args(args)
        .env_remove("LD_LIBRARY_PATH")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(status) => {
            tracing::debug!("桌面缓存刷新命令 {program} 结束: {status}");
            true
        }
        Err(e) => {
            tracing::debug!("跳过桌面缓存刷新命令 {program}: {e}");
            false
        }
    }
}

/// 启动时刷新桌面快捷方式与持久化图标（best-effort：任何失败只落日志，绝不影响启动）。
/// 非 Linux / 开发态 / 设置 `PHOTO_SKIP_DESKTOP_ENTRY=1` 时为 no-op。
pub fn refresh() {
    if !cfg!(target_os = "linux") {
        return;
    }
    if is_desktop_entry_disabled() {
        tracing::debug!("已设置 PHOTO_SKIP_DESKTOP_ENTRY，跳过桌面快捷方式刷新");
        return;
    }
    let Some(target) = detect_launch_target() else {
        return; // 非打包形态（开发态）：不碰用户菜单
    };
    let data_home = match data_home_dir() {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!("桌面快捷方式更新失败：{e}");
            return;
        }
    };
    match refresh_into(&target, &data_home) {
        Ok(outcome) => {
            if outcome.desktop_changed || outcome.icons_changed {
                tracing::info!(
                    "桌面快捷方式与图标已更新：{}（desktop_changed={}, icons_changed={}）",
                    outcome.desktop_path.display(),
                    outcome.desktop_changed,
                    outcome.icons_changed
                );
                spawn_desktop_cache_refresh(data_home);
            } else {
                tracing::debug!("桌面快捷方式与图标已是最新，跳过写入");
            }
        }
        Err(e) => tracing::warn!("桌面快捷方式更新失败：{e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 独立临时目录（不引入 tempfile dev-dependency，进程内唯一前缀 + 用后即删）
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("ftpt-desktop-{}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn test_render_entry_basic_keys() {
        let s = render_entry(Path::new("/opt/ftpt/ftpt"), None);
        assert!(s.starts_with("[Desktop Entry]\n"));
        assert!(s.contains("Type=Application\n"));
        assert!(s.contains("Name=Photo Tool\n"));
        assert!(s.contains("Exec=/opt/ftpt/ftpt %F\n"));
        assert!(s.contains("Terminal=false\n"));
        assert!(s.contains("Categories=Graphics;Photography;Viewer;\n"));
        assert!(s.contains("Keywords=ftpt;"));
        assert!(s.contains("Keywords[zh_CN]=ftpt;"));
        assert!(s.contains("MimeType=image/jpeg;"));
        assert!(s.contains("StartupWMClass=ftpt\n"));
        assert!(s.ends_with('\n'));
        assert!(!s.contains("Icon="), "无图标时不得出现 Icon 行");
    }

    #[test]
    fn test_render_entry_exec_quotes_spaces_and_special_chars() {
        // 无空格/特殊字符的普通路径不加多余双引号；字面量 % 仍转义为 %%
        assert_eq!(
            escape_exec_path(Path::new("/home/u/App/ftpt-0.1.0-x86_64.AppImage")),
            "/home/u/App/ftpt-0.1.0-x86_64.AppImage"
        );
        assert_eq!(
            escape_exec_path(Path::new("/opt/100%/ftpt")),
            "/opt/100%%/ftpt"
        );

        let s = render_entry(Path::new("/opt/my app/ftpt-0.1.0-x86_64.AppImage"), None);
        assert!(s.contains("Exec=\"/opt/my app/ftpt-0.1.0-x86_64.AppImage\" %F\n"));

        // 含 $ / " / ` / \ / % 的路径按 Freedesktop 规范转义
        let special = Path::new("/tmp/a$b\"c`d\\e%f/ftpt.AppImage");
        let escaped = escape_exec_path(special);
        assert_eq!(escaped, "\"/tmp/a\\\\$b\\\\\"c\\\\`d\\\\\\\\e%%f/ftpt.AppImage\"");
    }

    #[test]
    fn test_render_entry_icon_optional_unquoted() {
        let s = render_entry(Path::new("/opt/ftpt/ftpt"), Some(Path::new("ftpt")));
        assert!(s.contains("Icon=ftpt\n"));
        assert!(!s.contains("Icon=\"ftpt\""), "Icon 值是字面量，带引号会进值本身");

        let abs = render_entry(
            Path::new("/opt/ftpt/ftpt"),
            Some(Path::new("/opt/ftpt/icon.png")),
        );
        assert!(abs.contains("Icon=/opt/ftpt/icon.png\n"));
    }

    #[test]
    fn test_is_portable_layout_requires_models_dir() {
        let dir = TempDir::new("layout");
        assert!(!is_portable_layout(dir.path()));
        std::fs::create_dir(dir.path().join("models")).unwrap();
        assert!(is_portable_layout(dir.path()));
    }

    #[test]
    fn test_is_skip_env_enabled_variants() {
        assert!(!is_skip_env_enabled(None));
        assert!(!is_skip_env_enabled(Some(OsString::from(""))));
        assert!(!is_skip_env_enabled(Some(OsString::from("0"))));
        assert!(!is_skip_env_enabled(Some(OsString::from("false"))));
        assert!(is_skip_env_enabled(Some(OsString::from("1"))));
        assert!(is_skip_env_enabled(Some(OsString::from("true"))));
        assert!(is_skip_env_enabled(Some(OsString::from(" YES "))));
    }

    #[test]
    fn test_detect_launch_target_prefers_appimage_over_ephemeral_exe() {
        let tmp = TempDir::new("detect");
        let mount = tmp.path().join(".mount_ftptXYZ");
        let mount_exe = mount.join("usr").join("bin").join("ftpt");

        // 1. APPIMAGE 存在时优先返回 AppImage，绝不取 /tmp/.mount_* 作为 Exec
        let target = detect_launch_target_from(
            Some(OsString::from("/home/user/Apps/ftpt-0.1.0-x86_64.AppImage")),
            Some(OsString::from(&mount)),
            Some(mount_exe.clone()),
            None,
        )
        .expect("应识别为 AppImage");
        assert_eq!(
            target,
            LaunchTarget::AppImage {
                appimage: PathBuf::from("/home/user/Apps/ftpt-0.1.0-x86_64.AppImage"),
                appdir: Some(mount.clone()),
                exe_dir: Some(mount.join("usr").join("bin")),
            }
        );

        // 2. APPIMAGE 为相对路径时基于 cwd 规范化为绝对路径；缺 APPDIR 时从 usr/bin/ftpt 反推
        let rel_target = detect_launch_target_from(
            Some(OsString::from("./dist/ftpt.AppImage")),
            None,
            Some(mount_exe),
            Some(Path::new("/work/repo")),
        )
        .expect("相对 APPIMAGE 也应识别");
        assert_eq!(
            rel_target,
            LaunchTarget::AppImage {
                appimage: PathBuf::from("/work/repo/./dist/ftpt.AppImage"),
                appdir: Some(mount),
                exe_dir: Some(tmp.path().join(".mount_ftptXYZ/usr/bin")),
            }
        );

        // 3. 非 AppImage + 无 models/（开发态）：返回 None
        let dev_dir = tmp.path().join("target").join("debug");
        std::fs::create_dir_all(&dev_dir).unwrap();
        assert_eq!(
            detect_launch_target_from(None, None, Some(dev_dir.join("ftpt")), None),
            None
        );

        // 4. 非 AppImage + exe 同级有 models/（便携目录）：返回 Portable
        let portable_dir = tmp.path().join("portable");
        std::fs::create_dir_all(portable_dir.join("models")).unwrap();
        let portable_exe = portable_dir.join("ftpt");
        assert_eq!(
            detect_launch_target_from(None, None, Some(portable_exe.clone()), None),
            Some(LaunchTarget::Portable { exe: portable_exe })
        );
    }

    #[test]
    fn test_install_entry_write_skip_update() {
        let dir = TempDir::new("install");
        let exe1 = Path::new("/opt/ftpt/ftpt");
        // 首次写入
        assert!(install_entry(dir.path(), exe1, None).unwrap().is_some());
        let file = dir.path().join(format!("{APP_ID}.desktop"));
        let first = std::fs::read_to_string(&file).unwrap();
        assert!(first.contains("Exec=/opt/ftpt/ftpt %F"));
        // 内容没变：跳过
        assert!(install_entry(dir.path(), exe1, None).unwrap().is_none());
        // exe 挪了：更新成新路径
        let exe2 = Path::new("/opt/ftpt-moved/ftpt");
        assert!(install_entry(dir.path(), exe2, None).unwrap().is_some());
        let second = std::fs::read_to_string(&file).unwrap();
        assert!(second.contains("Exec=/opt/ftpt-moved/ftpt %F"));
        assert!(!second.contains("/opt/ftpt/ftpt"));
    }

    #[test]
    fn test_refresh_appimage_persists_hicolor_pngs_and_svg_and_validates_desktop() {
        let tmp = TempDir::new("appimage-full");
        let appdir = tmp.path().join(".mount_ftptABC");
        let exe_dir = appdir.join("usr").join("bin");
        std::fs::create_dir_all(&exe_dir).unwrap();

        // 在模拟 AppDir 内放入多尺寸 PNG + scalable SVG
        let hicolor_src = appdir.join("usr").join("share").join("icons").join("hicolor");
        for size in HICOLOR_PNG_SIZES {
            let dir = hicolor_src.join(size).join("apps");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("ftpt.png"), format!("PNG-{size}").as_bytes()).unwrap();
        }
        let svg_dir = hicolor_src.join("scalable").join("apps");
        std::fs::create_dir_all(&svg_dir).unwrap();
        std::fs::write(svg_dir.join("ftpt.svg"), b"<svg/>").unwrap();

        let data_home = tmp.path().join("xdg_data_home");
        let appimage_path = PathBuf::from("/home/tester/My Apps/ftpt-0.1.0-x86_64.AppImage");
        let target = LaunchTarget::AppImage {
            appimage: appimage_path.clone(),
            appdir: Some(appdir.clone()),
            exe_dir: Some(exe_dir.clone()),
        };

        // 首次刷新：写入 .desktop 与全部 hicolor 图标
        let first = refresh_into(&target, &data_home).unwrap();
        assert!(first.desktop_changed);
        assert!(first.icons_changed);
        assert_eq!(
            first.desktop_path,
            data_home.join("applications").join("ftpt.desktop")
        );

        let desktop_text = std::fs::read_to_string(&first.desktop_path).unwrap();
        assert!(
            desktop_text.contains("Exec=\"/home/tester/My Apps/ftpt-0.1.0-x86_64.AppImage\" %F\n"),
            "Exec 应指向真实含空格的 $APPIMAGE 路径: {desktop_text}"
        );
        assert!(
            desktop_text.contains("Icon=ftpt\n"),
            "Icon 应为 hicolor 主题名 ftpt: {desktop_text}"
        );
        assert!(
            !desktop_text.contains(".mount_ftptABC"),
            ".desktop 绝不能引用临时挂载目录: {desktop_text}"
        );

        // 校验全部多尺寸 PNG 与 SVG 已持久化到 data_home/icons/hicolor
        for size in HICOLOR_PNG_SIZES {
            let dst = data_home
                .join("icons")
                .join("hicolor")
                .join(size)
                .join("apps")
                .join("ftpt.png");
            assert_eq!(
                std::fs::read(&dst).unwrap(),
                format!("PNG-{size}").as_bytes(),
                "尺寸 {size} PNG 图标内容应一致"
            );
        }
        assert_eq!(
            std::fs::read(
                data_home
                    .join("icons")
                    .join("hicolor")
                    .join("scalable")
                    .join("apps")
                    .join("ftpt.svg")
            )
            .unwrap(),
            b"<svg/>"
        );

        // 若本机装有 desktop-file-validate，顺手验证生成的 .desktop 完全符合 Freedesktop 规范
        if let Ok(status) = Command::new("desktop-file-validate")
            .arg(&first.desktop_path)
            .status()
        {
            assert!(
                status.success(),
                "desktop-file-validate 校验生成的 .desktop 失败"
            );
        }

        // 二次刷新内容未变：幂等跳过（desktop_changed=false, icons_changed=false）
        let second = refresh_into(&target, &data_home).unwrap();
        assert!(!second.desktop_changed);
        assert!(!second.icons_changed);

        // 挪动 AppImage 路径后再次刷新：仅更新 .desktop 的 Exec=
        let moved_target = LaunchTarget::AppImage {
            appimage: PathBuf::from("/opt/apps/ftpt-0.1.0-x86_64.AppImage"),
            appdir: Some(appdir),
            exe_dir: Some(exe_dir),
        };
        let third = refresh_into(&moved_target, &data_home).unwrap();
        assert!(third.desktop_changed);
        assert!(!third.icons_changed);
        let moved_text = std::fs::read_to_string(&third.desktop_path).unwrap();
        assert!(moved_text.contains("Exec=/opt/apps/ftpt-0.1.0-x86_64.AppImage %F\n"));
    }

    #[test]
    fn test_refresh_appimage_fallback_single_icon_and_no_icon() {
        let tmp = TempDir::new("appimage-fallback");
        let data_home = tmp.path().join("xdg_data");

        // 场景 A：AppDir 只有根级 ftpt.png（无 usr/share/icons/hicolor 分层）→ 回退写入 256x256 + 512x512
        let appdir_a = tmp.path().join(".mount_single");
        std::fs::create_dir_all(&appdir_a).unwrap();
        std::fs::write(appdir_a.join("ftpt.png"), b"PNG-SINGLE").unwrap();
        let target_a = LaunchTarget::AppImage {
            appimage: PathBuf::from("/opt/ftpt.AppImage"),
            appdir: Some(appdir_a),
            exe_dir: None,
        };
        let out_a = refresh_into(&target_a, &data_home).unwrap();
        assert!(out_a.icons_changed);
        let text_a = std::fs::read_to_string(&out_a.desktop_path).unwrap();
        assert!(text_a.contains("Icon=ftpt\n"));
        for size in FALLBACK_PNG_SIZES {
            let p = data_home
                .join("icons")
                .join("hicolor")
                .join(size)
                .join("apps")
                .join("ftpt.png");
            assert_eq!(std::fs::read(p).unwrap(), b"PNG-SINGLE");
        }

        // 场景 B：AppDir 没有任何图标 → 省略 Icon=，绝不把临时挂载路径写进去
        let data_home_b = tmp.path().join("xdg_data_no_icon");
        let appdir_b = tmp.path().join(".mount_empty");
        std::fs::create_dir_all(&appdir_b).unwrap();
        let target_b = LaunchTarget::AppImage {
            appimage: PathBuf::from("/opt/ftpt.AppImage"),
            appdir: Some(appdir_b),
            exe_dir: None,
        };
        let out_b = refresh_into(&target_b, &data_home_b).unwrap();
        assert!(!out_b.icons_changed);
        let text_b = std::fs::read_to_string(&out_b.desktop_path).unwrap();
        assert!(!text_b.contains("Icon="));
        assert!(!text_b.contains(".mount_empty"));
    }

    #[test]
    fn test_data_home_dir_from_prefers_xdg_over_home() {
        assert_eq!(
            data_home_dir_from(
                Some(OsString::from("/tmp/custom-data")),
                Some(OsString::from("/home/u")),
            )
            .unwrap(),
            PathBuf::from("/tmp/custom-data")
        );
        assert_eq!(
            data_home_dir_from(Some(OsString::from("")), Some(OsString::from("/home/u"))).unwrap(),
            PathBuf::from("/home/u/.local/share")
        );
        assert!(data_home_dir_from(None, None).is_err());
    }
}
