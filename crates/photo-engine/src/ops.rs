use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use thiserror::Error;

use photo_domain::Capture;

use crate::folder_db::{FolderDb, FolderDbError};
use crate::template::NameTemplateContext;
use crate::undo::{TrashedItem, UndoOp};

#[derive(Error, Debug)]
pub enum OpError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Trash error: {0}")]
    Trash(#[from] trash::Error),
    #[error("File not found: {0}")]
    NotFound(PathBuf),
    #[error("完整副本已提交到 {to}，但无法完成属性或目录同步；源文件 {from} 未删除：{error}")]
    CopyFinalizeFailed {
        from: PathBuf,
        to: PathBuf,
        #[source]
        error: std::io::Error,
    },
    #[error("目标副本已完整保留在 {to}，但无法删除源文件 {from}：{error}")]
    SourceRemovalFailed {
        from: PathBuf,
        to: PathBuf,
        #[source]
        error: std::io::Error,
    },
    #[error("复制期间源文件 {from} 被修改或替换，未删除源文件；完整副本保留在 {to}，请手动核对")]
    SourceChangedAfterCopy {
        from: PathBuf,
        to: PathBuf,
        #[source]
        finalize_error: Option<std::io::Error>,
    },
    #[error("操作已取消")]
    Cancelled,
}

/// 流式复制选项（供导入等大批量场景：支持 256KB 分块取消、延迟目录同步与清除目标只读位）。
#[derive(Debug, Clone, Copy)]
pub struct StreamCopyOptions {
    pub overwrite: bool,
    /// 提交前是否对单文件执行 `sync_all`（跨盘 Move 删源前强制开启）。
    pub sync_file: bool,
    /// 提交后是否立即对父目录执行 `sync_all`（大批量导入可关闭并在目录收尾统一调用 [`sync_directory`]）。
    pub sync_parent_dir: bool,
    /// 复制后清除目标文件只读位，避免导入自写保护卡的文件在 Windows 上无法编辑或撤销删除。
    pub clear_readonly_on_dest: bool,
}

impl Default for StreamCopyOptions {
    fn default() -> Self {
        Self {
            overwrite: false,
            sync_file: true,
            sync_parent_dir: true,
            clear_readonly_on_dest: false,
        }
    }
}

/// 仅确保文件对当前用户可写，避免 Unix 上 `set_readonly(false)` 附加 `0o222` 造成全局可写 `0666`/`0777`。
/// 返回是否有权限位发生变更。
pub(crate) fn make_owner_writable(perms: &mut std::fs::Permissions) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = perms.mode();
        if mode & 0o200 == 0 {
            perms.set_mode(mode | 0o200);
            return true;
        }
        false
    }
    #[cfg(not(unix))]
    {
        if perms.readonly() {
            perms.set_readonly(false);
            return true;
        }
        false
    }
}

/// 对目录执行一次元数据落盘同步（Unix `fsync(dirfd)`；Windows 为安全无操作）。
pub fn sync_directory(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

/// 收集一次拍摄涉及的所有文件路径
fn all_capture_paths(capture: &Capture) -> Vec<PathBuf> {
    capture
        .source_files
        .iter()
        .map(|f| f.path.clone())
        .collect()
}

/// 删除文件：移到回收站
pub fn delete_file(path: &Path) -> Result<(), OpError> {
    delete_file_to_trash(path).map(|_| ())
}

/// 删除单个文件到回收站，并返回可用于撤销恢复的回收站条目。
///
/// 逆操作依赖回收站条目（Linux 的 .trashinfo 路径 / Windows 的 shell 标识），
/// 这里用「删除前后 list() 差集 + 原路径匹配」定位：删除动作本身不会因为定位失败
/// 而回滚，定位不到时返回 `Ok(None)`——文件已进回收站，只是这一条不可撤销，
/// 调用方据此不记撤销日志。
pub fn delete_file_to_trash(path: &Path) -> Result<Option<TrashedItem>, OpError> {
    if !path.exists() {
        return Err(OpError::NotFound(path.to_path_buf()));
    }
    let before = trash_ids();
    trash::delete(path)?;
    Ok(locate_trashed(path, &before))
}

/// 回收站条目里能做恢复的平台（Linux freedesktop / Windows）
#[cfg(any(
    target_os = "windows",
    all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))
))]
fn trash_ids() -> HashSet<OsString> {
    trash::os_limited::list()
        .map(|items| items.into_iter().map(|i| i.id).collect())
        .unwrap_or_default()
}

/// 平台不支持回收站恢复（macOS）：没有 id 可记
#[cfg(not(any(
    target_os = "windows",
    all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))
)))]
fn trash_ids() -> HashSet<OsString> {
    HashSet::new()
}

/// 删除后回查：找出这次新出现、且原路径匹配的回收站条目
#[cfg(any(
    target_os = "windows",
    all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))
))]
fn locate_trashed(path: &Path, before: &HashSet<OsString>) -> Option<TrashedItem> {
    let want = canonical_original(path);
    trash::os_limited::list()
        .ok()?
        .into_iter()
        .find(|i| !before.contains(&i.id) && i.original_path() == want)
        .map(|i| TrashedItem {
            id: i.id,
            name: i.name,
            original_parent: i.original_parent,
            time_deleted: i.time_deleted,
        })
}

#[cfg(not(any(
    target_os = "windows",
    all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))
)))]
fn locate_trashed(_path: &Path, _before: &HashSet<OsString>) -> Option<TrashedItem> {
    None
}

/// freedesktop 的 `TrashItem.original_parent` 是 canonicalize 过的父目录；
/// 要跟它逐字相等才能匹配，这里对齐同一种形态
fn canonical_original(path: &Path) -> PathBuf {
    match (path.parent().and_then(|p| p.canonicalize().ok()), path.file_name()) {
        (Some(parent), Some(name)) => parent.join(name),
        _ => path.to_path_buf(),
    }
}

/// 删除一次拍摄的所有文件（移到回收站）
pub fn delete_capture(capture: &Capture) -> Result<(), OpError> {
    for path in &all_capture_paths(capture) {
        if path.exists() {
            delete_file(path)?;
        }
    }
    Ok(())
}

/// 批量删除拍摄，返回每个文件的结果（移到回收站）
pub fn delete_captures(
    captures: &[&Capture],
) -> Vec<(PathBuf, Result<(), OpError>)> {
    captures
        .iter()
        .flat_map(|c| {
            all_capture_paths(c).into_iter().map(move |p| {
                let result = if p.exists() {
                    delete_file(&p)
                } else {
                    Err(OpError::NotFound(p.clone()))
                };
                (p, result)
            })
        })
        .collect()
}

/// 移动一次拍摄的所有文件到目标目录
/// 先尝试 rename，若跨文件系统（EXDEV）则 copy + 删除源文件回退
pub fn move_capture(capture: &Capture, dest_dir: &Path) -> Result<(), OpError> {
    std::fs::create_dir_all(dest_dir)?;
    for path in &all_capture_paths(capture) {
        if !path.exists() {
            continue;
        }
        if let Some(name) = path.file_name() {
            let dest = dest_dir.join(name);
            // 目标与源同一路径（移动到自己所在目录）→ 无操作
            if dest == *path {
                continue;
            }
            move_file_to(path, &dest)?;
        }
    }
    Ok(())
}

/// 复制一次拍摄的所有文件到目标目录
pub fn copy_capture(capture: &Capture, dest_dir: &Path, overwrite: bool) -> Result<(), OpError> {
    std::fs::create_dir_all(dest_dir)?;
    for path in &all_capture_paths(capture) {
        if !path.exists() {
            continue;
        }
        if let Some(name) = path.file_name() {
            let dest = dest_dir.join(name);
            // 目标与源同一路径（复制到自己所在目录）→ 无操作
            if dest == *path {
                continue;
            }
            copy_file_to(path, &dest, overwrite)?;
        }
    }
    Ok(())
}

/// 已存在文件的路径同一性（兼容目录符号链接及路径中的 `.` / `..`）。
/// 不把两个不存在的同名路径当作成功的无操作。
pub(crate) fn is_same_file_path(src: &Path, dest: &Path) -> bool {
    if let (Ok(src), Ok(dest)) = (src.canonicalize(), dest.canonicalize()) {
        if src == dest {
            return true;
        }
    }
    #[cfg(unix)]
    if let (Ok(src), Ok(dest)) = (std::fs::metadata(src), std::fs::metadata(dest)) {
        use std::os::unix::fs::MetadataExt as _;
        // 不同路径也可能指向同一 inode；覆盖硬链接别名不应改写自身或记录危险撤销。
        return src.dev() == dest.dev() && src.ino() == dest.ino();
    }
    false
}

/// 复制单个文件到显式目标路径（父目录自动创建）。
/// 防覆盖语义与 `copy_capture` 一致：目标已存在且 `!overwrite` 时报错。
pub fn copy_file_to(src: &Path, dest: &Path, overwrite: bool) -> Result<(), OpError> {
    copy_file_to_with(src, dest, overwrite, |source, staging| {
        std::io::copy(source, staging)
    })
}

/// 内部 I/O seam：故障注入仍执行真实临时文件与提交/清理路径。
fn copy_file_to_with(
    src: &Path,
    dest: &Path,
    overwrite: bool,
    copy: impl FnOnce(&mut std::fs::File, &mut std::fs::File) -> std::io::Result<u64>,
) -> Result<(), OpError> {
    copy_file_to_with_finalize(src, dest, overwrite, copy, finalize_copy)
}

fn copy_file_to_with_finalize(
    src: &Path,
    dest: &Path,
    overwrite: bool,
    copy: impl FnOnce(&mut std::fs::File, &mut std::fs::File) -> std::io::Result<u64>,
    finalize: impl FnOnce(&std::fs::File, &Path, std::fs::Permissions) -> std::io::Result<()>,
) -> Result<(), OpError> {
    // 先打开源，再碰目标；源已失踪时绝不能删除目标旧照片。
    let mut source = std::fs::File::open(src)?;
    if is_same_file_path(src, dest) {
        return Ok(());
    }
    // 快速拒绝已存在的目录项（包含悬挂符号链接）；最终仍用 noclobber 防竞态。
    if !overwrite && std::fs::symlink_metadata(dest).is_ok() {
        return Err(OpError::Io(std::io::Error::new(
            ErrorKind::AlreadyExists,
            format!("目标文件已存在: {}", dest.display()),
        )));
    }
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    // 在目标同目录写临时文件，任何读写失败都由 RAII 清理；最终目标不会留下半个文件。
    let mut staging = tempfile::NamedTempFile::new_in(parent)?;
    let metadata = source.metadata()?;
    // 绑定实际打开并读取的对象，不能用后来路径指向的新源文件做安全判断。
    let original_source = crate::undo::FileStamp::from_metadata(&metadata)?;
    let copied = copy(&mut source, staging.as_file_mut())?;
    if copied != metadata.len() || source.metadata()?.len() != metadata.len() {
        return Err(OpError::Io(std::io::Error::new(
            ErrorKind::InvalidData,
            "复制期间源文件大小发生变化",
        )));
    }
    // 保留源文件修改时间（mtime），避免导入/复制无 EXIF 照片与视频后丢失原始时间基准。
    let modified = metadata.modified().ok();
    // Windows 的 tempfile::persist 会清除 READONLY；只读 staging 在提交前失败时也无法删除。
    // Unix 可提前设置；Windows 保持临时文件可清理，提交后再恢复 mtime 与源权限。
    #[cfg(not(windows))]
    {
        if let Some(t) = modified {
            let _ = staging.as_file().set_modified(t);
        }
        staging.as_file().set_permissions(metadata.permissions())?;
    }
    staging.as_file().sync_all()?;
    // noclobber 的提交不依赖「先 exists 再 copy」的竞态窗口；覆盖也只在完整副本就绪后发生。
    let committed = if overwrite {
        staging.persist(dest)
    } else {
        staging.persist_noclobber(dest)
    };
    let _persisted = committed.map_err(|e| OpError::Io(e.error))?;
    #[cfg(windows)]
    if let Some(t) = modified {
        let _ = _persisted.set_modified(t);
    }
    let finalized = finalize(&_persisted, parent, metadata.permissions());
    // 已提交的副本无论收尾成功还是失败，都先验证原源身份；源变更时不得提供删除副本撤销。
    if crate::undo::FileStamp::read_source(src).ok().as_ref() != Some(&original_source) {
        return Err(OpError::SourceChangedAfterCopy {
            from: src.into(),
            to: dest.into(),
            finalize_error: finalized.err(),
        });
    }
    finalized.map_err(|error| OpError::CopyFinalizeFailed {
        from: src.into(),
        to: dest.into(),
        error,
    })?;
    Ok(())
}

fn finalize_copy(
    _file: &std::fs::File,
    _parent: &Path,
    _permissions: std::fs::Permissions,
) -> std::io::Result<()> {
    #[cfg(windows)]
    _file.set_permissions(_permissions)?;
    #[cfg(unix)]
    sync_directory(_parent)?;
    Ok(())
}

/// 256KB 分块流式复制（支持中途即时取消、字节进度回调、保留 `mtime`、可选清除目标只读位与延迟目录同步）。
pub fn copy_file_streaming(
    src: &Path,
    dest: &Path,
    opts: StreamCopyOptions,
    cancel: &AtomicBool,
    mut on_chunk: impl FnMut(u64),
) -> Result<u64, OpError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(OpError::Cancelled);
    }
    let mut source = std::fs::File::open(src)?;
    if is_same_file_path(src, dest) {
        return Ok(0);
    }
    if !opts.overwrite && std::fs::symlink_metadata(dest).is_ok() {
        return Err(OpError::Io(std::io::Error::new(
            ErrorKind::AlreadyExists,
            format!("目标文件已存在: {}", dest.display()),
        )));
    }
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut staging = tempfile::NamedTempFile::new_in(parent)?;
    let metadata = source.metadata()?;
    let original_source = crate::undo::FileStamp::from_metadata(&metadata)?;
    let modified = metadata.modified().ok();

    let mut buf = vec![0u8; 256 * 1024];
    let mut copied = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(OpError::Cancelled);
        }
        let n = source.read(&mut buf)?;
        if n == 0 {
            break;
        }
        staging.as_file_mut().write_all(&buf[..n])?;
        let chunk = n as u64;
        copied += chunk;
        on_chunk(chunk);
    }

    if copied != metadata.len() || source.metadata()?.len() != metadata.len() {
        return Err(OpError::Io(std::io::Error::new(
            ErrorKind::InvalidData,
            "复制期间源文件大小发生变化",
        )));
    }

    let mut target_perms = metadata.permissions();
    if opts.clear_readonly_on_dest {
        make_owner_writable(&mut target_perms);
    }

    #[cfg(not(windows))]
    {
        if let Some(t) = modified {
            let _ = staging.as_file().set_modified(t);
        }
        staging.as_file().set_permissions(target_perms.clone())?;
    }
    if opts.sync_file {
        staging.as_file().sync_all()?;
    }

    let committed = if opts.overwrite {
        staging.persist(dest)
    } else {
        staging.persist_noclobber(dest)
    };
    let persisted = committed.map_err(|e| OpError::Io(e.error))?;

    let finalized: std::io::Result<()> = (|| {
        #[cfg(windows)]
        {
            if let Some(t) = modified {
                let _ = persisted.set_modified(t);
            }
            persisted.set_permissions(target_perms)?;
        }
        #[cfg(not(windows))]
        let _ = &persisted;
        if opts.sync_parent_dir {
            sync_directory(parent)?;
        }
        Ok(())
    })();

    if crate::undo::FileStamp::read_source(src).ok().as_ref() != Some(&original_source) {
        return Err(OpError::SourceChangedAfterCopy {
            from: src.into(),
            to: dest.into(),
            finalize_error: finalized.err(),
        });
    }
    finalized.map_err(|error| OpError::CopyFinalizeFailed {
        from: src.into(),
        to: dest.into(),
        error,
    })?;
    Ok(copied)
}

/// 256KB 分块流式移动：同盘走无覆盖 `rename_no_replace`；跨盘（EXDEV）先流式复制（强制 `sync_file = true`）
/// 并验证源身份不变后再删源；明确区分 `SourceRemovalFailed` / `CopyFinalizeFailed` / `SourceChangedAfterCopy` / `Cancelled`。
pub fn move_file_streaming(
    src: &Path,
    dest: &Path,
    sync_parent_dir: bool,
    clear_readonly_on_dest: bool,
    cancel: &AtomicBool,
    mut on_chunk: impl FnMut(u64),
) -> Result<u64, OpError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(OpError::Cancelled);
    }
    let original = crate::undo::FileStamp::read(src)?;
    let src_len = std::fs::metadata(src).map(|m| m.len()).unwrap_or(0);
    if is_same_file_path(src, dest) {
        return Ok(0);
    }
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    match rename_no_replace(src, dest) {
        Ok(()) => {
            if clear_readonly_on_dest
                && let Ok(meta) = std::fs::metadata(dest)
            {
                let mut perms = meta.permissions();
                if make_owner_writable(&mut perms) {
                    let _ = std::fs::set_permissions(dest, perms);
                }
            }
            if sync_parent_dir
                && let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty())
            {
                let _ = sync_directory(parent);
            }
            if src_len > 0 {
                on_chunk(src_len);
            }
            Ok(src_len)
        }
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::CrossesDevices | ErrorKind::Unsupported
            ) =>
        {
            let copied = copy_file_streaming(
                src,
                dest,
                StreamCopyOptions {
                    overwrite: false,
                    sync_file: true,
                    sync_parent_dir,
                    clear_readonly_on_dest,
                },
                cancel,
                on_chunk,
            )?;
            if crate::undo::FileStamp::read(src).ok().as_ref() != Some(&original) {
                return Err(OpError::SourceChangedAfterCopy {
                    from: src.into(),
                    to: dest.into(),
                    finalize_error: None,
                });
            }
            std::fs::remove_file(src).map_err(|error| OpError::SourceRemovalFailed {
                from: src.into(),
                to: dest.into(),
                error,
            })?;
            Ok(copied)
        }
        Err(error) => Err(OpError::Io(error)),
    }
}

/// 内部原语（供 `ingest` 两段式跨盘移动使用）：仅尝试同盘无覆盖重命名。
pub(crate) fn try_rename_no_replace(src: &Path, dest: &Path) -> std::io::Result<()> {
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    rename_no_replace(src, dest)
}

/// 内部原语（供 `ingest` 两段式跨盘移动使用）：在副本与目标元数据落库后，校验源身份未变更再删除源文件。
pub(crate) fn remove_verified_source(
    src: &Path,
    dest: &Path,
    expected: &crate::undo::FileStamp,
) -> Result<(), OpError> {
    if crate::undo::FileStamp::read(src).ok().as_ref() != Some(expected) {
        return Err(OpError::SourceChangedAfterCopy {
            from: src.into(),
            to: dest.into(),
            finalize_error: None,
        });
    }
    std::fs::remove_file(src).map_err(|error| OpError::SourceRemovalFailed {
        from: src.into(),
        to: dest.into(),
        error,
    })
}

/// 移动单个文件到显式目标路径（父目录自动创建）。
/// 跨文件系统（EXDEV）回退 copy + delete；目标已存在时报错（不覆盖）。
pub fn move_file_to(src: &Path, dest: &Path) -> Result<(), OpError> {
    move_file_to_with(src, dest, rename_no_replace, |path| {
        std::fs::remove_file(path)
    })
}

/// 内部 syscall seam：测试可确定性模拟 EXDEV 与删除源失败，仍走真实临时副本提交。
fn move_file_to_with(
    src: &Path,
    dest: &Path,
    rename: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
    remove_source: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<(), OpError> {
    let original = crate::undo::FileStamp::read(src)?;
    if is_same_file_path(src, dest) {
        return Ok(());
    }
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    match rename(src, dest) {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::CrossesDevices | ErrorKind::Unsupported
            ) =>
        {
            copy_file_to(src, dest, false)?;
            // 删除源之前确认复制期间没有变成另一张图；不能把后来替换进来的文件删掉。
            if crate::undo::FileStamp::read(src).ok().as_ref() != Some(&original) {
                return Err(OpError::SourceChangedAfterCopy {
                    from: src.into(),
                    to: dest.into(),
                    finalize_error: None,
                });
            }
            remove_source(src).map_err(|error| OpError::SourceRemovalFailed {
                from: src.into(),
                to: dest.into(),
                error,
            })
        }
        Err(error) => Err(OpError::Io(error)),
    }
}

/// 同盘移动/重命名的无覆盖原语：存在性预检查不是保证，保证必须在提交 syscall 中。
fn rename_no_replace(src: &Path, dest: &Path) -> std::io::Result<()> {
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios"
    ))]
    {
        use std::os::unix::ffi::OsStrExt as _;
        if src.as_os_str().as_bytes().contains(&0) || dest.as_os_str().as_bytes().contains(&0) {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                "路径包含空字符",
            ));
        }
        rustix::fs::renameat_with(
            rustix::fs::CWD,
            src,
            rustix::fs::CWD,
            dest,
            rustix::fs::RenameFlags::NOREPLACE,
        )
        .map_err(|error| native_rename_error(error.raw_os_error()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        let wide = |path: &Path| -> std::io::Result<Vec<u16>> {
            let mut value: Vec<u16> = path.as_os_str().encode_wide().collect();
            if value.contains(&0) {
                return Err(std::io::Error::new(
                    ErrorKind::InvalidInput,
                    "路径包含空字符",
                ));
            }
            value.push(0);
            Ok(value)
        };
        let src = wide(src)?;
        let dest = wide(dest)?;
        // 不传 REPLACE_EXISTING / COPY_ALLOWED：冲突与跨设备都由上层明确处理。
        let moved = unsafe {
            windows_sys::Win32::Storage::FileSystem::MoveFileExW(src.as_ptr(), dest.as_ptr(), 0)
        };
        if moved == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        windows
    )))]
    {
        let _ = (src, dest);
        Err(std::io::Error::new(
            ErrorKind::Unsupported,
            "平台不支持无覆盖重命名",
        ))
    }
}

#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios"
))]
fn native_rename_error(errno: i32) -> std::io::Error {
    // 输入为已校验的文件路径；此 syscall 的 INVAL/NOSYS 是 flag / 原语不可用。
    if errno == rustix::io::Errno::INVAL.raw_os_error()
        || errno == rustix::io::Errno::NOSYS.raw_os_error()
    {
        std::io::Error::new(
            ErrorKind::Unsupported,
            std::io::Error::from_raw_os_error(errno),
        )
    } else {
        std::io::Error::from_raw_os_error(errno)
    }
}

pub(crate) fn rename_file_to(src: &Path, dest: &Path) -> Result<(), OpError> {
    rename_file_to_with(src, dest, rename_no_replace)
}

fn rename_file_to_with(
    src: &Path,
    dest: &Path,
    rename: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), OpError> {
    if src == dest {
        return Ok(());
    }
    // 旧内核或不支持 NOREPLACE 的文件系统仍走完整副本 + 验源 + 删除源，不退回覆盖 rename。
    move_file_to_with(src, dest, rename, |path| std::fs::remove_file(path))
}

/// 改名（防覆盖）：目标已存在（且非自身）时报错，避免 std::fs::rename
/// 静默覆盖已有文件。返回新路径（new_name 与原名相同 = 无操作成功）。
fn rename_to(old_path: &Path, new_name: &str) -> Result<PathBuf, OpError> {
    let new_path = old_path.with_file_name(new_name);
    if new_path == old_path {
        return Ok(new_path);
    }
    if new_path.exists() {
        return Err(OpError::Io(std::io::Error::new(
            ErrorKind::AlreadyExists,
            format!("目标文件已存在: {}", new_path.display()),
        )));
    }
    rename_file_to(old_path, &new_path)?;
    Ok(new_path)
}

/// 批量重命名拍摄
pub fn rename_captures(
    captures: &[&Capture],
    new_prefix: &str,
    start_seq: u32,
    digit_count: usize,
) -> Vec<(PathBuf, Result<(), OpError>)> {
    let mut results = Vec::new();

    for (i, capture) in captures.iter().enumerate() {
        let seq = start_seq + i as u32;
        let new_base = format!("{}{:0width$}", new_prefix, seq, width = digit_count);

        for source_file in &capture.source_files {
            let old_path = &source_file.path;
            if !old_path.exists() {
                results.push((old_path.clone(), Err(OpError::NotFound(old_path.clone()))));
                continue;
            }
            if let Some(ext) = old_path.extension() {
                let new_name = format!("{}.{}", new_base, ext.to_string_lossy());
                let target = old_path.with_file_name(&new_name);
                match rename_to(old_path, &new_name) {
                    Ok(new_path) => results.push((new_path, Ok(()))),
                    Err(e) => results.push((target, Err(e))),
                }
            }
        }
    }

    results
}

/// 模板模式批量重命名（T1 批次，配合 [`crate::template::render_name_template`]）：
/// `template` 为命名模板（占位符 `{name}`/`{species}`/`{date}`/`{camera}`/`{seq}`）；
/// 每张拍摄的物种/日期/相机由 `meta_fn` 按 capture 组装（调用方持有 CaptureMeta 等
/// 元数据，engine 层不感知识别/EXIF 来源），序号从 `start_seq` 起按处理顺序递增。
/// 每条拍摄的全部源文件（JPG/NEF/XMP 兄弟）同步改名，与 `rename_captures` 一致。
pub fn rename_captures_templated<F>(
    captures: &[&Capture],
    template: &str,
    start_seq: u32,
    meta_fn: F,
) -> Vec<(PathBuf, Result<(), OpError>)>
where
    F: FnMut(&Capture) -> NameTemplateContext,
{
    rename_captures_templated_journaled(captures, template, start_seq, meta_fn).results
}

/// 模板批量重命名的结果 + 撤销记录（UI 的 Ctrl+Z 靠它）
#[derive(Debug, Default)]
pub struct RenameOutcome {
    /// (结果路径, 结果)：成功为新路径，失败为期望的目标路径（与旧函数同形）
    pub results: Vec<(PathBuf, Result<(), OpError>)>,
    /// 逐文件撤销记录（成功改名为 Rename；安全回退留下完整副本为 Copy；无操作不记录）
    pub undo_ops: Vec<UndoOp>,
    pub ok_count: usize,
    pub fail_count: usize,
}

/// 模板模式批量重命名（带撤销记录）。
///
/// 模板占位符 {name}/{species}/{date}/{camera}/{seq} 与 rename_captures_templated
/// 同一套渲染；每条拍摄的全部源文件（JPG/NEF/XMP 兄弟）同步改名。
/// 只成功的改名进撤销日志，失败逐文件报告、不中断后续。
pub fn rename_captures_templated_journaled<F>(
    captures: &[&Capture],
    template: &str,
    start_seq: u32,
    mut meta_fn: F,
) -> RenameOutcome
where
    F: FnMut(&Capture) -> NameTemplateContext,
{
    let mut outcome = RenameOutcome::default();

    for (i, capture) in captures.iter().enumerate() {
        let mut ctx = meta_fn(capture);
        ctx.seq = start_seq + i as u32;
        let base = crate::template::render_name_template(template, &ctx);

        for source_file in &capture.source_files {
            let old_path = &source_file.path;
            if !old_path.exists() {
                outcome.fail_count += 1;
                outcome
                    .results
                    .push((old_path.clone(), Err(OpError::NotFound(old_path.clone()))));
                continue;
            }
            if let Some(ext) = old_path.extension() {
                let new_name = format!("{}.{}", base, ext.to_string_lossy());
                let target = old_path.with_file_name(&new_name);
                match rename_to(old_path, &new_name) {
                    Ok(new_path) => {
                        // 文件名没变（模板渲染结果与原名相同）= 无操作，不进撤销日志
                        if new_path != *old_path {
                            outcome.undo_ops.push(UndoOp::Rename {
                                from: old_path.clone(),
                                to: new_path.clone(),
                            });
                        }
                        outcome.ok_count += 1;
                        outcome.results.push((new_path, Ok(())));
                    }
                    Err(e) => {
                        if matches!(&e, OpError::SourceRemovalFailed { .. } | OpError::CopyFinalizeFailed { .. }) {
                            outcome.undo_ops.push(UndoOp::Copy { from: old_path.clone(), to: target.clone() });
                        }
                        // SourceChangedAfterCopy 不提供危险的副本删除撤销，完整旧副本留给用户核对。
                        outcome.fail_count += 1;
                        outcome.results.push((target, Err(e)));
                    }
                }
            }
        }
    }

    outcome
}
/// rel_paths 是相对于文件夹根路径的路径列表（正斜杠）。
pub fn sync_delete_recognitions(db: &FolderDb, rel_paths: &[String]) -> Result<(), FolderDbError> {
    db.delete_recognitions(rel_paths)
}

/// 复制文件后同步复制对应识别行到目标库。
/// entries: (源 rel_path, 目标 rel_path)
pub fn sync_copy_recognitions(src_db: &FolderDb, dst_db: &mut FolderDb, entries: &[(String, String)]) -> Result<(), FolderDbError> {
    src_db.copy_recognitions_to(dst_db, entries)
}

/// 移动文件后同步迁移识别行到目标库。
/// 本函数负责：先复制识别行到目标库，再删除源库识别行（无需调用方额外处理删除）。
pub fn sync_move_recognitions(src_db: &FolderDb, dst_db: &mut FolderDb, entries: &[(String, String)]) -> Result<(), FolderDbError> {
    src_db.copy_recognitions_to(dst_db, entries)?;
    let src_paths: Vec<String> = entries.iter().map(|(s, _)| s.clone()).collect();
    src_db.delete_recognitions(&src_paths)
}

/// 重命名文件后同步重命名对应识别行。
pub fn sync_rename_recognition(db: &FolderDb, old_rel: &str, new_rel: &str) -> Result<(), FolderDbError> {
    db.rename_recognition(old_rel, new_rel)
}

// ── adjustments 同步（参数化调整，ADR 0007，键为相对路径）──

/// 删除文件后同步删除对应调整行。
pub fn sync_delete_adjustments(db: &FolderDb, rel_paths: &[String]) -> Result<(), FolderDbError> {
    db.delete_adjustments(rel_paths)
}

/// 复制文件后同步复制对应调整行到目标库。
/// entries: (源 rel_path, 目标 rel_path)
pub fn sync_copy_adjustments(
    src_db: &FolderDb,
    dst_db: &mut FolderDb,
    entries: &[(String, String)],
) -> Result<(), FolderDbError> {
    src_db.copy_adjustments_to(dst_db, entries)
}

/// 移动文件后同步迁移调整行到目标库（复制到目标 + 删除源）。
pub fn sync_move_adjustments(
    src_db: &FolderDb,
    dst_db: &mut FolderDb,
    entries: &[(String, String)],
) -> Result<(), FolderDbError> {
    src_db.copy_adjustments_to(dst_db, entries)?;
    let src_paths: Vec<String> = entries.iter().map(|(s, _)| s.clone()).collect();
    src_db.delete_adjustments(&src_paths)
}

/// 重命名文件后同步重命名对应调整行。
pub fn sync_rename_adjustment(db: &FolderDb, old_rel: &str, new_rel: &str) -> Result<(), FolderDbError> {
    db.rename_adjustment(old_rel, new_rel)
}

// ── xmp_meta 同步（评分/色标/旗标，键为完整路径）──

/// 删除文件后同步删除对应评分/色标/旗标行。
pub fn sync_delete_xmp(db: &FolderDb, paths: &[String]) -> Result<(), FolderDbError> {
    db.delete_xmp_rows(paths)
}

/// 移动文件后同步迁移 xmp_meta 行到目标库。
pub fn sync_move_xmp(src_db: &FolderDb, dst_db: &mut FolderDb, entries: &[(String, String)]) -> Result<(), FolderDbError> {
    src_db.copy_xmp_rows_to(dst_db, entries)?;
    let src_paths: Vec<String> = entries.iter().map(|(s, _)| s.clone()).collect();
    src_db.delete_xmp_rows(&src_paths)
}

/// 重命名文件后同步重命名对应 xmp_meta 行。
pub fn sync_rename_xmp(db: &FolderDb, old_path: &str, new_path: &str) -> Result<(), FolderDbError> {
    db.rename_xmp(old_path, new_path)
}

// ── keywords 同步（关键词标签，键为完整路径，与 xmp_meta 同键约定）──

/// 删除文件后同步删除对应关键词行。
pub fn sync_delete_keywords(db: &FolderDb, paths: &[String]) -> Result<(), FolderDbError> {
    db.delete_keyword_rows(paths)
}

/// 复制文件后同步复制对应关键词行到目标库。
/// entries: (源路径, 目标路径)
pub fn sync_copy_keywords(
    src_db: &FolderDb,
    dst_db: &mut FolderDb,
    entries: &[(String, String)],
) -> Result<(), FolderDbError> {
    src_db.copy_keywords_to(dst_db, entries)
}

/// 移动文件后同步迁移关键词行到目标库（复制到目标 + 删除源）。
pub fn sync_move_keywords(
    src_db: &FolderDb,
    dst_db: &mut FolderDb,
    entries: &[(String, String)],
) -> Result<(), FolderDbError> {
    src_db.copy_keywords_to(dst_db, entries)?;
    let src_paths: Vec<String> = entries.iter().map(|(s, _)| s.clone()).collect();
    src_db.delete_keyword_rows(&src_paths)
}

/// 重命名文件后同步重命名对应关键词行。
pub fn sync_rename_keywords(db: &FolderDb, old_path: &str, new_path: &str) -> Result<(), FolderDbError> {
    db.rename_keywords(old_path, new_path)
}

/// 生成不会冲突的文件名：如果 path 已存在，追加 _1/_2/... 后缀
pub fn resolve_name_conflict(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }

    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_string())
        .unwrap_or_default();
    let parent = path.parent().unwrap_or(Path::new("."));

    for i in 1.. {
        let new_name = if ext.is_empty() {
            format!("{}_{}", stem, i)
        } else {
            format!("{}_{}.{}", stem, i, ext)
        };
        let new_path = parent.join(&new_name);
        if !new_path.exists() {
            return new_path;
        }
    }

    path.to_path_buf() // unreachable, but satisfies compiler
}

#[cfg(test)]
mod tests {
    use super::*;
    use photo_domain::{ImageFormat, SourceFile};
    use tempfile::TempDir;

    fn make_test_capture(dir: &TempDir, base: &str, exts: &[&str]) -> Capture {
        let mut source_files = Vec::new();
        for ext in exts {
            let path = dir.path().join(format!("{}.{}", base, ext));
            std::fs::write(&path, b"test data").unwrap();
            let format = if *ext == "jpg" || *ext == "jpeg" {
                ImageFormat::Jpeg
            } else if *ext == "NEF" || *ext == "nef" {
                ImageFormat::Raw("NEF".into())
            } else {
                match ImageFormat::from_extension(ext) {
                    Some(f) => f,
                    None => ImageFormat::Jpeg, // 测试中用 Jpeg 兜底
                }
            };
            source_files.push(SourceFile {
                path,
                format,
                file_size: None,
            });
        }
        Capture {
            base_name: base.to_string(),
            source_files,
            primary_index: 0,
        }
    }

    #[test]
    fn test_move_capture_all_files() {
        let src = TempDir::new().unwrap();
        let dst = TempDir::new().unwrap();
        let capture = make_test_capture(&src, "img", &["jpg", "NEF", "xmp"]);

        let result = move_capture(&capture, dst.path());
        assert!(result.is_ok(), "move failed: {:?}", result.err());

        // 目标目录文件存在
        assert!(dst.path().join("img.jpg").exists(), "jpg missing in dest");
        assert!(dst.path().join("img.NEF").exists(), "NEF missing in dest");
        assert!(dst.path().join("img.xmp").exists(), "xmp missing in dest");

        // 源目录文件不存在
        assert!(!src.path().join("img.jpg").exists(), "jpg still in src");
        assert!(!src.path().join("img.NEF").exists(), "NEF still in src");
    }

    #[test]
    fn test_move_capture_refuses_existing_target() {
        let src = TempDir::new().unwrap();
        let dst = TempDir::new().unwrap();
        let capture = make_test_capture(&src, "img", &["jpg"]);
        std::fs::write(dst.path().join("img.jpg"), b"existing").unwrap();

        let result = move_capture(&capture, dst.path());
        assert!(result.is_err(), "同名目标存在时必须报错而不是覆盖");
        // 源文件仍在、目标内容未被覆盖
        assert!(src.path().join("img.jpg").exists());
        assert_eq!(std::fs::read(dst.path().join("img.jpg")).unwrap(), b"existing");
    }

    #[test]
    fn test_copy_capture_refuses_existing_target() {
        let src = TempDir::new().unwrap();
        let dst = TempDir::new().unwrap();
        let capture = make_test_capture(&src, "img", &["jpg"]);
        std::fs::write(dst.path().join("img.jpg"), b"existing").unwrap();

        let result = copy_capture(&capture, dst.path(), false);
        assert!(result.is_err(), "同名目标存在时 copy(overwrite=false) 必须报错");
        assert_eq!(std::fs::read(dst.path().join("img.jpg")).unwrap(), b"existing");
    }

    #[test]
    fn test_copy_finalize_failure_with_changed_source_never_reports_safe_copy_undo() {
        for fail_finalize in [false, true] {
            let dir = TempDir::new().unwrap();
            let src = dir.path().join("source.jpg");
            let dest = dir.path().join("copy.jpg");
            std::fs::write(&src, b"old-photo").unwrap();
            let result = copy_file_to_with_finalize(
                &src,
                &dest,
                false,
                |source, staging| std::io::copy(source, staging),
                |_file, _parent, _permissions| {
                    std::fs::remove_file(&src)?;
                    std::fs::write(&src, b"new-photo")?;
                    if fail_finalize {
                        Err(std::io::Error::new(
                            ErrorKind::StorageFull,
                            "模拟提交后目录同步失败",
                        ))
                    } else {
                        Ok(())
                    }
                },
            );
            assert!(
                matches!(&result, Err(OpError::SourceChangedAfterCopy { finalize_error, .. })
                    if finalize_error.is_some() == fail_finalize),
                "{result:?}"
            );
            assert_eq!(std::fs::read(src).unwrap(), b"new-photo");
            assert_eq!(std::fs::read(dest).unwrap(), b"old-photo");
        }
    }

    #[test]
    fn test_copy_write_failure_preserves_source_and_destination_and_cleans_staging() {
        for overwrite in [false, true] {
            let dir = TempDir::new().unwrap();
            let src = dir.path().join("source.jpg");
            let dest = dir.path().join("target.jpg");
            std::fs::write(&src, b"source-photo").unwrap();
            if overwrite {
                std::fs::write(&dest, b"old-target").unwrap();
            }
            let result = copy_file_to_with(&src, &dest, overwrite, |_source, staging| {
                use std::io::Write as _;
                staging.write_all(b"partial-photo")?;
                Err(std::io::Error::new(
                    ErrorKind::StorageFull,
                    "模拟写到一半磁盘已满",
                ))
            });
            assert!(matches!(result, Err(OpError::Io(ref e)) if e.kind() == ErrorKind::StorageFull));
            assert_eq!(std::fs::read(src).unwrap(), b"source-photo");
            if overwrite {
                assert_eq!(std::fs::read(dest).unwrap(), b"old-target");
            } else {
                assert!(!dest.exists());
            }
            assert_eq!(
                std::fs::read_dir(dir.path()).unwrap().count(),
                if overwrite { 2 } else { 1 },
                "失败不能遗留 staging"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_real_cross_device_move_when_environment_provides_two_filesystems() {
        use std::os::unix::fs::MetadataExt as _;
        let src = TempDir::new().unwrap();
        let Ok(dst) = tempfile::Builder::new()
            .prefix(".pt-cross-device-test-")
            .tempdir_in(env!("CARGO_MANIFEST_DIR"))
        else {
            eprintln!("无法创建独立目标目录，未运行真实跨设备测试");
            return;
        };
        if std::fs::metadata(src.path()).unwrap().dev() == std::fs::metadata(dst.path()).unwrap().dev()
        {
            eprintln!("素材与目标在同一文件系统，未运行真实跨设备测试");
            return;
        }
        let source = src.path().join("photo.jpg");
        let destination = dst.path().join("photo.jpg");
        std::fs::write(&source, b"native-cross-device-photo").unwrap();
        move_file_to(&source, &destination).unwrap();
        assert!(!source.exists());
        assert_eq!(
            std::fs::read(destination).unwrap(),
            b"native-cross-device-photo"
        );
        println!("NATIVE_EXDEV: 真实跨设备移动及完整副本验证通过");
    }

    #[test]
    fn test_cross_device_move_commits_copy_before_removing_source() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("a.jpg");
        let dest = dir.path().join("out/b.jpg");
        std::fs::write(&src, b"photo").unwrap();
        move_file_to_with(
            &src,
            &dest,
            |_, _| Err(std::io::Error::new(ErrorKind::CrossesDevices, "模拟 EXDEV")),
            |path| {
                assert_eq!(std::fs::read(&dest).unwrap(), b"photo");
                std::fs::remove_file(path)
            },
        )
        .unwrap();
        assert!(!src.exists());
        assert_eq!(std::fs::read(dest).unwrap(), b"photo");
    }

    #[test]
    fn test_cross_device_copy_failure_never_removes_source() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("a.jpg");
        let dest = dir.path().join("occupied.jpg");
        std::fs::write(&src, b"photo").unwrap();
        std::fs::write(&dest, b"existing").unwrap();
        let result = move_file_to_with(
            &src,
            &dest,
            |_, _| Err(std::io::Error::new(ErrorKind::CrossesDevices, "模拟 EXDEV")),
            |_| panic!("复制失败后不能调用删除源"),
        );
        assert!(result.is_err());
        assert_eq!(std::fs::read(src).unwrap(), b"photo");
        assert_eq!(std::fs::read(dest).unwrap(), b"existing");
    }

    #[test]
    fn test_cross_device_source_remove_failure_reports_retained_copy() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("a.jpg");
        let dest = dir.path().join("out/b.jpg");
        std::fs::write(&src, b"photo").unwrap();
        let result = move_file_to_with(
            &src,
            &dest,
            |_, _| Err(std::io::Error::new(ErrorKind::CrossesDevices, "模拟 EXDEV")),
            |_| {
                Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "模拟源删除失败",
                ))
            },
        );
        assert!(matches!(result, Err(OpError::SourceRemovalFailed { .. })));
        assert_eq!(std::fs::read(src).unwrap(), b"photo");
        assert_eq!(std::fs::read(dest).unwrap(), b"photo");
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios"
    ))]
    #[test]
    fn test_noreplace_flag_unsupported_errno_enters_safe_fallback() {
        assert_eq!(
            native_rename_error(rustix::io::Errno::INVAL.raw_os_error()).kind(),
            ErrorKind::Unsupported
        );
        assert_eq!(
            native_rename_error(rustix::io::Errno::NOSYS.raw_os_error()).kind(),
            ErrorKind::Unsupported
        );
        assert_eq!(
            native_rename_error(rustix::io::Errno::EXIST.raw_os_error()).kind(),
            ErrorKind::AlreadyExists
        );
    }

    #[test]
    fn test_rename_falls_back_safely_when_native_primitive_is_unsupported() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("a.jpg");
        let dest = dir.path().join("renamed.jpg");
        std::fs::write(&src, b"photo").unwrap();
        rename_file_to_with(&src, &dest, |_, _| {
            Err(std::io::Error::new(
                ErrorKind::Unsupported,
                "模拟无覆盖 rename 不可用",
            ))
        })
        .unwrap();
        assert!(!src.exists());
        assert_eq!(std::fs::read(dest).unwrap(), b"photo");
    }

    #[cfg(unix)]
    #[test]
    fn test_copy_overwrite_hardlink_alias_is_noop() {
        use std::os::unix::fs::MetadataExt as _;
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("a.jpg");
        let dest = dir.path().join("alias.jpg");
        std::fs::write(&src, b"photo").unwrap();
        std::fs::hard_link(&src, &dest).unwrap();
        copy_file_to(&src, &dest, true).unwrap();
        assert_eq!(
            std::fs::metadata(&src).unwrap().ino(),
            std::fs::metadata(&dest).unwrap().ino()
        );
        assert_eq!(std::fs::read(src).unwrap(), b"photo");
    }

    #[test]
    fn test_move_collision_appearing_at_commit_is_not_overwritten() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("a.jpg");
        let dest = dir.path().join("target.jpg");
        std::fs::write(&src, b"photo").unwrap();
        let result = move_file_to_with(
            &src,
            &dest,
            |from, to| {
                std::fs::write(to, b"late-occupant")?;
                rename_no_replace(from, to)
            },
            |_| panic!("冲突不能删除源"),
        );
        assert!(matches!(result, Err(OpError::Io(ref e)) if e.kind() == ErrorKind::AlreadyExists));
        assert_eq!(std::fs::read(src).unwrap(), b"photo");
        assert_eq!(std::fs::read(dest).unwrap(), b"late-occupant");
    }

    #[test]
    fn test_copy_file_to_preserves_readonly_permissions() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("readonly.jpg");
        let dest = dir.path().join("copy.jpg");
        std::fs::write(&src, b"photo").unwrap();
        let original = std::fs::metadata(&src).unwrap().permissions();
        let mut readonly = original.clone();
        readonly.set_readonly(true);
        std::fs::set_permissions(&src, readonly).unwrap();
        let result = copy_file_to(&src, &dest, false);
        let copied_readonly = std::fs::metadata(&dest).map(|m| m.permissions().readonly()).unwrap_or(false);
        // Windows 的临时目录清理不能删除只读文件，断言前先恢复测试素材属性。
        std::fs::set_permissions(&src, original.clone()).unwrap();
        if dest.exists() { std::fs::set_permissions(&dest, original).unwrap(); }
        result.unwrap();
        assert!(copied_readonly);
        assert_eq!(std::fs::read(dest).unwrap(), b"photo");
    }

    #[test]
    fn test_copy_preserves_mtime_and_streaming_supports_cancel_and_clear_readonly() {
        use std::time::{Duration, UNIX_EPOCH};

        let dir = TempDir::new().unwrap();
        let src = dir.path().join("old_photo.jpg");
        let payload = vec![0xABu8; 600 * 1024]; // > 2 个 256KB 分块
        std::fs::write(&src, &payload).unwrap();
        let past = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&src)
            .unwrap()
            .set_modified(past)
            .unwrap();
        let orig_perms = std::fs::metadata(&src).unwrap().permissions();
        let mut ro_perms = orig_perms.clone();
        ro_perms.set_readonly(true);
        std::fs::set_permissions(&src, ro_perms).unwrap();

        // 1) copy_file_to 保留 mtime
        let d1 = dir.path().join("c1.jpg");
        copy_file_to(&src, &d1, false).unwrap();
        let m1 = std::fs::metadata(&d1).unwrap().modified().unwrap();
        assert_eq!(
            m1.duration_since(UNIX_EPOCH).unwrap().as_secs(),
            1_700_000_000
        );
        std::fs::set_permissions(&d1, orig_perms.clone()).unwrap();

        // 2) copy_file_streaming 保留 mtime + 清除只读位 + 上报分块字节进度
        let d2 = dir.path().join("c2.jpg");
        let mut chunks = Vec::new();
        let cancel = AtomicBool::new(false);
        let written = copy_file_streaming(
            &src,
            &d2,
            StreamCopyOptions {
                overwrite: false,
                sync_file: false,
                sync_parent_dir: false,
                clear_readonly_on_dest: true,
            },
            &cancel,
            |n| chunks.push(n),
        )
        .unwrap();
        assert_eq!(written, payload.len() as u64);
        assert!(chunks.len() >= 3);
        assert_eq!(chunks.iter().sum::<u64>(), payload.len() as u64);
        assert!(!std::fs::metadata(&d2).unwrap().permissions().readonly());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode2 = std::fs::metadata(&d2).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode2 & 0o022, 0, "清除只读位绝不能添加 group/other 写位，实际 mode={mode2:o}");
            assert_ne!(mode2 & 0o200, 0, "owner 应具备写位，实际 mode={mode2:o}");

            // 普通 0644 源文件开启 clear_readonly_on_dest 后仍应保持 0644（非 0666）
            let src644 = dir.path().join("normal644.jpg");
            let dst644 = dir.path().join("copy644.jpg");
            std::fs::write(&src644, b"ok").unwrap();
            std::fs::set_permissions(&src644, std::fs::Permissions::from_mode(0o644)).unwrap();
            copy_file_streaming(
                &src644,
                &dst644,
                StreamCopyOptions {
                    overwrite: false,
                    sync_file: false,
                    sync_parent_dir: false,
                    clear_readonly_on_dest: true,
                },
                &cancel,
                |_| {},
            )
            .unwrap();
            assert_eq!(
                std::fs::metadata(&dst644).unwrap().permissions().mode() & 0o777,
                0o644
            );
        }
        let m2 = std::fs::metadata(&d2).unwrap().modified().unwrap();
        assert_eq!(
            m2.duration_since(UNIX_EPOCH).unwrap().as_secs(),
            1_700_000_000
        );

        // 3) 复制途中取消：返回 Cancelled，不留成品与 staging 临时文件
        let d3 = dir.path().join("c3.jpg");
        let mid_cancel = AtomicBool::new(false);
        let res = copy_file_streaming(
            &src,
            &d3,
            StreamCopyOptions::default(),
            &mid_cancel,
            |_| mid_cancel.store(true, Ordering::Relaxed),
        );
        assert!(matches!(res, Err(OpError::Cancelled)));
        assert!(!d3.exists());

        std::fs::set_permissions(&src, orig_perms).unwrap();
    }

    #[test]
    fn test_copy_file_to_missing_source_preserves_existing_destination() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("missing.jpg");
        let dest = dir.path().join("existing.jpg");
        std::fs::write(&dest, b"valuable-existing-photo").unwrap();
        assert!(copy_file_to(&src, &dest, true).is_err());
        assert_eq!(std::fs::read(&dest).ok().as_deref(), Some(b"valuable-existing-photo".as_slice()));
    }

    #[test]
    fn test_copy_file_to_creates_dirs_and_refuses_overwrite() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("a.jpg");
        std::fs::write(&src, b"data").unwrap();
        let dest = dir.path().join("deep/nested/b.jpg");
        copy_file_to(&src, &dest, false).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"data");
        // 目标已存在 → 不覆盖报错，内容不变
        assert!(copy_file_to(&src, &dest, false).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"data");
    }

    #[cfg(unix)]
    #[test]
    fn test_move_file_to_refuses_dangling_symlink_destination() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("a.jpg");
        let dest = dir.path().join("dest.jpg");
        let missing = dir.path().join("missing.jpg");
        std::fs::write(&src, b"valuable-photo").unwrap();
        std::os::unix::fs::symlink(&missing, &dest).unwrap();
        assert!(move_file_to(&src, &dest).is_err());
        assert_eq!(std::fs::read(&src).unwrap(), b"valuable-photo");
        assert_eq!(std::fs::read_link(dest).unwrap(), missing);
    }

    #[cfg(unix)]
    #[test]
    fn test_rename_refuses_dangling_symlink_destination() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("a.jpg");
        let dest = dir.path().join("dest.jpg");
        let missing = dir.path().join("missing.jpg");
        std::fs::write(&src, b"valuable-photo").unwrap();
        std::os::unix::fs::symlink(&missing, &dest).unwrap();
        assert!(rename_to(&src, "dest.jpg").is_err());
        assert_eq!(std::fs::read(&src).unwrap(), b"valuable-photo");
        assert_eq!(std::fs::read_link(dest).unwrap(), missing);
    }

    #[test]
    fn test_move_file_to_renames_and_refuses_overwrite() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("a.jpg");
        std::fs::write(&src, b"data").unwrap();
        let dest = dir.path().join("out/renamed.jpg");
        move_file_to(&src, &dest).unwrap();
        assert!(dest.is_file() && !src.exists());
        // 目标已存在 → 报错且源保留
        let src2 = dir.path().join("b.jpg");
        std::fs::write(&src2, b"x").unwrap();
        assert!(move_file_to(&src2, &dest).is_err());
        assert!(src2.exists());
    }

    #[test]
    fn test_rename_captures_refuses_collision() {
        let dir = TempDir::new().unwrap();
        let a = make_test_capture(&dir, "A", &["jpg"]);
        let b = make_test_capture(&dir, "B", &["jpg"]);
        // 模板不唯一（无 {seq}）：A/B 都渲染成「旅行」，已存在的目标必须拒绝覆盖
        std::fs::write(dir.path().join("旅行.jpg"), b"occupied").unwrap();

        let results = rename_captures_templated(
            &[&a, &b],
            "旅行",
            1,
            |_| NameTemplateContext::default(),
        );
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|(_, r)| r.is_err()), "撞名必须全部失败");
        assert_eq!(std::fs::read(dir.path().join("旅行.jpg")).unwrap(), b"occupied");
        assert!(dir.path().join("A.jpg").exists() && dir.path().join("B.jpg").exists());
    }

    #[test]
    fn test_trash_delete() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("test.jpg");
        std::fs::write(&path, b"data").unwrap();
        assert!(path.exists());

        let result = delete_file(&path);
        assert!(result.is_ok());
        assert!(!path.exists(), "file still exists after delete");
    }

    #[test]
    fn test_copy_capture() {
        let src = TempDir::new().unwrap();
        let dst = TempDir::new().unwrap();
        let capture = make_test_capture(&src, "copy_test", &["jpg", "NEF"]);

        let result = copy_capture(&capture, dst.path(), false);
        assert!(result.is_ok(), "copy failed: {:?}", result.err());

        // 目标文件存在
        assert!(dst.path().join("copy_test.jpg").exists());
        assert!(dst.path().join("copy_test.NEF").exists());
        // 源文件仍在
        assert!(src.path().join("copy_test.jpg").exists());
    }

    #[test]
    fn test_rename_captures() {
        let dir = TempDir::new().unwrap();
        let capture = make_test_capture(&dir, "DSC_0001", &["jpg", "NEF"]);

        let results = rename_captures(&[&capture], "旅行_", 1, 3);
        assert_eq!(results.len(), 2);

        // 所有结果应为 Ok
        for (_, r) in &results {
            let ok = r.is_ok();
            assert!(ok, "rename failed");
        }

        // 新文件名存在
        assert!(dir.path().join("旅行_001.jpg").exists());
        assert!(dir.path().join("旅行_001.NEF").exists());
        // 旧文件名不存在
        assert!(!dir.path().join("DSC_0001.jpg").exists());
    }

    #[test]
    fn test_rename_captures_templated_journaled_records_undo() {
        let dir = TempDir::new().unwrap();
        let capture = make_test_capture(&dir, "IMG_9001", &["jpg", "NEF"]);

        let outcome =
            rename_captures_templated_journaled(&[&capture], "{name}_renamed", 1, |cap| {
                NameTemplateContext {
                    name: cap.base_name.clone(),
                    ..Default::default()
                }
            });
        assert_eq!(outcome.ok_count, 2, "两个源文件都改名成功");
        assert_eq!(outcome.fail_count, 0);
        assert_eq!(outcome.undo_ops.len(), 2, "每个改名的文件一条撤销记录");
        assert!(dir.path().join("IMG_9001_renamed.jpg").exists());
        assert!(!dir.path().join("IMG_9001.jpg").exists());

        let undone = crate::undo::undo_ops(&outcome.undo_ops);
        assert!(undone.iter().all(|o| o.result.is_ok()), "{undone:?}");
        assert!(dir.path().join("IMG_9001.jpg").exists(), "撤销后改回原名");
        assert!(!dir.path().join("IMG_9001_renamed.jpg").exists());
    }

    #[test]
    fn test_rename_journaled_same_name_records_nothing() {
        // 模板渲染结果与原名相同 = 无操作，不该产生撤销记录（否则 Ctrl+Z 会「撤销」成空动作）
        let dir = TempDir::new().unwrap();
        let capture = make_test_capture(&dir, "same_name", &["jpg"]);

        let outcome = rename_captures_templated_journaled(&[&capture], "{name}", 1, |cap| {
            NameTemplateContext {
                name: cap.base_name.clone(),
                ..Default::default()
            }
        });
        assert_eq!(outcome.ok_count, 1);
        assert!(outcome.undo_ops.is_empty(), "同名改名不进撤销日志");
        assert!(dir.path().join("same_name.jpg").exists());
    }

    #[test]
    fn test_resolve_name_conflict() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("test.jpg");
        std::fs::write(&path, b"data").unwrap();

        let resolved = resolve_name_conflict(&path);
        assert_ne!(resolved, path);
        assert_eq!(resolved.file_name().unwrap(), "test_1.jpg");

        // 第二次调用
        std::fs::write(&resolved, b"data").unwrap();
        let resolved2 = resolve_name_conflict(&path);
        assert_eq!(resolved2.file_name().unwrap(), "test_2.jpg");
    }

    #[test]
    fn test_delete_capture() {
        let dir = TempDir::new().unwrap();
        let capture = make_test_capture(&dir, "delete_me", &["jpg", "NEF"]);

        let result = delete_capture(&capture);
        assert!(result.is_ok());
        assert!(!dir.path().join("delete_me.jpg").exists());
        assert!(!dir.path().join("delete_me.NEF").exists());
    }

    #[test]
    fn test_delete_file_not_found() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("does_not_exist.jpg");
        let result = delete_file(&path);
        assert!(result.is_err());
        match result {
            Err(OpError::NotFound(p)) => assert_eq!(p, path),
            _ => panic!("expected NotFound error"),
        }
    }

    #[test]
    fn test_rename_captures_templated() {
        let dir = TempDir::new().unwrap();
        let capture = make_test_capture(&dir, "DSC_0001", &["jpg", "NEF"]);
        let capture2 = make_test_capture(&dir, "DSC_0002", &["jpg"]);

        let results = rename_captures_templated(
            &[&capture, &capture2],
            "{name}_{species}_{seq}",
            5,
            |c| NameTemplateContext {
                name: c.base_name.clone(),
                species: Some("白鹭".to_string()),
                ..Default::default()
            },
        );
        assert_eq!(results.len(), 3);
        for (_, r) in &results {
            assert!(r.is_ok(), "rename failed: {:?}", r);
        }
        // 新文件名：原名 + 鸟种 + 补零 3 位序号
        assert!(dir.path().join("DSC_0001_白鹭_005.jpg").exists());
        assert!(dir.path().join("DSC_0001_白鹭_005.NEF").exists());
        assert!(dir.path().join("DSC_0002_白鹭_006.jpg").exists());
        // 旧文件名不存在
        assert!(!dir.path().join("DSC_0001.jpg").exists());
    }

    #[test]
    fn test_rename_captures_templated_illegal_chars_sanitized() {
        let dir = TempDir::new().unwrap();
        let capture = make_test_capture(&dir, "IMG_1", &["jpg"]);

        let results = rename_captures_templated(
            &[&capture],
            "x/y:z_{seq}",
            1,
            |c| NameTemplateContext {
                name: c.base_name.clone(),
                ..Default::default()
            },
        );
        assert!(results[0].1.is_ok(), "rename failed: {:?}", results[0].1);
        assert!(dir.path().join("xyz_001.jpg").exists());
    }

    #[test]
    fn test_delete_nonexistent_skipped_in_batch() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("exists.jpg");
        std::fs::write(&path, b"data").unwrap();
        let capture = Capture {
            base_name: "exists".into(),
            source_files: vec![
                SourceFile {
                    path: path.clone(),
                    format: ImageFormat::Jpeg,
                    file_size: None,
                },
                SourceFile {
                    path: dir.path().join("nonexistent.jpg"),
                    format: ImageFormat::Jpeg,
                    file_size: None,
                },
            ],
            primary_index: 0,
        };
        // delete_capture should succeed despite one missing file
        let result = delete_capture(&capture);
        assert!(result.is_ok());
    }
}
