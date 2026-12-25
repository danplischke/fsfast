//! Blocking filesystem operations. Callers run these inside
//! `tokio::task::spawn_blocking`.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use fsfast_core::WriteMode;

/// `os.makedirs(path, exist_ok)`, step for step: parents that do not exist
/// (following symlinks) are created first, then the leaf; with `exist_ok`
/// a failure is ignored only if the leaf is a directory afterwards. Error
/// kinds therefore match Python's (a file in the way of a parent gives
/// `NotADirectory` when creating the leaf, an existing leaf `AlreadyExists`).
pub(crate) fn makedirs(path: &Path, exist_ok: bool) -> io::Result<()> {
    // os.makedirs splits the path textually: for `x/new/.` it creates `x/new`
    // and stops there. `Path::parent` normalises the trailing `.` away (it
    // would return `x`), so handle that form first.
    if let Some(head) = path
        .to_str()
        .and_then(|s| s.strip_suffix("/."))
        .filter(|h| !h.is_empty())
        .map(Path::new)
        && !head.exists()
    {
        return match makedirs(head, exist_ok) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            r => r,
        };
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        match makedirs(parent, exist_ok) {
            // Lost a race with a concurrent creator: fine.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            r => r?,
        }
    }
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(_) if exist_ok && path.is_dir() => Ok(()),
        Err(e) => Err(e),
    }
}

/// `os.remove(path)`. On Windows CPython removes a symlink or junction that
/// points to a directory with `RemoveDirectoryW` (`DeleteFileW` refuses it
/// with "access denied"); everything else is `DeleteFileW`, as on POSIX
/// `unlink`.
pub(crate) fn remove_file(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink_dir()) {
            return fs::remove_dir(path);
        }
    }
    fs::remove_file(path)
}

/// Whether `src`, open as `file`, and `dst` are the same file
/// (`os.path.samefile`, following symlinks).
#[cfg(unix)]
fn same_file(file: &File, _src: &Path, dst: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (file.metadata(), fs::metadata(dst)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// The same on Windows, by file id: hard links of one file have different
/// paths. Where the ids prove nothing, the paths decide.
#[cfg(windows)]
fn same_file(file: &File, src: &Path, dst: &Path) -> bool {
    let ids = crate::stat::file_ids(file).zip(crate::stat::file_ids_at(dst, true));
    if ids.is_some_and(|((a, _), (b, _))| a.same_file(b)) {
        return true;
    }
    match (fs::canonicalize(src), fs::canonicalize(dst)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

#[cfg(unix)]
fn is_fifo(m: &Metadata) -> bool {
    use std::os::unix::fs::FileTypeExt;
    m.file_type().is_fifo()
}

#[cfg(windows)]
fn is_fifo(_m: &Metadata) -> bool {
    false
}

/// Open `dst` for writing in `mode` (`wb`: create or truncate, `xb`: create
/// exclusively with `O_EXCL`, `ab`: create or append).
///
/// An existing directory fails as in Python's `open()`: on Windows with
/// "access denied" in every mode, `xb` included.
pub(crate) fn open_for_write(dst: &Path, mode: WriteMode) -> io::Result<File> {
    let mut oo = OpenOptions::new();
    match mode {
        WriteMode::Overwrite => oo.write(true).create(true).truncate(true),
        WriteMode::CreateNew => oo.write(true).create_new(true),
        WriteMode::Append => oo.append(true).create(true),
    };
    oo.open(dst)
}

/// [`open_for_write`] for operations that write a whole file (`pipe_file`,
/// copies). fsspec's `pipe_file(mode="create")` asks whether the path exists
/// before it opens it, so a directory is `AlreadyExists` on Windows too.
pub(crate) fn open_for_whole_write(dst: &Path, mode: WriteMode) -> io::Result<File> {
    open_for_write(dst, mode).map_err(|e| {
        if cfg!(windows)
            && mode == WriteMode::CreateNew
            && e.kind() == io::ErrorKind::PermissionDenied
            && fs::symlink_metadata(dst).is_ok()
        {
            io::Error::from(io::ErrorKind::AlreadyExists)
        } else {
            e
        }
    })
}

/// `shutil.copyfile(src, dst)`: copy the content only (the destination gets
/// default permissions), refusing to copy a file onto itself or into a named
/// pipe. Uses `std::io::copy` between two `File`s, which the standard library
/// turns into `copy_file_range(2)` (reflink/in-kernel copy) or `sendfile` on
/// Linux, so the data never passes through user space. Returns the bytes
/// copied.
///
/// `mode` decides how an existing destination is treated (`wb`, `xb`, `ab`).
/// Unlike `shutil.copyfile`, a copy that fails half-way does not leave a
/// partial destination behind: a file this call created or truncated is
/// removed again (unless `dst` is a symlink, which is kept; see
/// [`remove_written`]), an appended-to file is cut back to its previous
/// length.
pub(crate) fn copy_file(src: &Path, dst: &Path, mode: WriteMode) -> io::Result<u64> {
    let mut reader = File::open(src)?;
    if reader.metadata()?.is_dir() {
        return Err(io::Error::from(io::ErrorKind::IsADirectory));
    }
    if let Ok(dst_meta) = fs::metadata(dst) {
        if same_file(&reader, src, dst) {
            return Err(io::Error::other(format!(
                "{:?} and {:?} are the same file",
                src.display().to_string(),
                dst.display().to_string()
            )));
        }
        if is_fifo(&dst_meta) {
            return Err(io::Error::other(format!(
                "`{}` is a named pipe",
                dst.display()
            )));
        }
    }
    let mut writer = open_for_whole_write(dst, mode)?;
    let original_len = if mode == WriteMode::Append {
        writer.metadata()?.len()
    } else {
        0
    };
    match io::copy(&mut reader, &mut writer) {
        Ok(n) => Ok(n),
        Err(e) => {
            let undo = match mode {
                WriteMode::Append => crate::handles::cut_back(&writer, original_len),
                WriteMode::Overwrite | WriteMode::CreateNew => remove_written(writer, dst),
            };
            if let Err(u) = undo {
                tracing::warn!(dst = %dst.display(), "cleaning up after a failed copy failed: {u}");
            }
            Err(e)
        }
    }
}

/// Undo a failed `Overwrite`/`CreateNew` write: remove `path` only if it is
/// still the file that was opened as `file`. When `path` is a symlink, the
/// write went to its target: unlinking `path` would delete the user's
/// symlink (fsspec keeps it), so it is left alone, as is a path that was
/// replaced meanwhile.
pub(crate) fn remove_written(file: File, path: &Path) -> io::Result<()> {
    if !crate::handles::still_linked_at(&file, path) {
        return Ok(());
    }
    drop(file);
    fs::remove_file(path)
}

/// What `cp_file` found at the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Copied {
    /// A file; this many bytes were copied.
    File(u64),
    /// A directory: the destination directory was created (or existed).
    Directory,
}

/// fsspec `LocalFileSystem.cp_file` (also its `put_file` / `get_file`):
/// with `auto_mkdir` the destination's parent is created first; a file
/// (following symlinks) is copied with [`copy_file`], a directory becomes
/// `makedirs(dst, exist_ok=True)`, and anything else is `NotFound` (fsspec
/// raises `FileNotFoundError` unless `isfile` or `isdir`).
pub(crate) fn cp_file(
    src: &Path,
    dst: &Path,
    mode: WriteMode,
    auto_mkdir: bool,
) -> io::Result<Copied> {
    if auto_mkdir && let Some(parent) = dst.parent().filter(|p| !p.as_os_str().is_empty()) {
        makedirs(parent, true)?;
    }
    let kind = match crate::stat::kind_of(src) {
        Ok(k) => k,
        // fsspec decides with os.path.isfile/isdir, which treat any stat
        // error (permission, symlink loop, ...) as "no": FileNotFoundError.
        // The native error is kept as the source.
        Err(e) => return Err(io::Error::new(io::ErrorKind::NotFound, e)),
    };
    match kind {
        Some(fsfast_core::FileType::File) => copy_file(src, dst, mode).map(Copied::File),
        Some(fsfast_core::FileType::Directory) => makedirs(dst, true).map(|()| Copied::Directory),
        Some(_) => Err(io::Error::new(
            io::ErrorKind::NotFound,
            "not a regular file or directory",
        )),
        None => Err(io::Error::from(io::ErrorKind::NotFound)),
    }
}

/// Create the parent directory of `path` (`makedirs(_parent(path),
/// exist_ok=True)`), as fsspec does for every write when `auto_mkdir` is set.
pub(crate) fn ensure_parent(path: &Path) -> io::Result<()> {
    match path.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(parent) => makedirs(parent, true),
        None => Ok(()),
    }
}

/// `shutil.copy2`: content, then timestamps, then permission bits.
fn copy2(src: &Path, dst: &Path) -> io::Result<()> {
    let src_meta = fs::metadata(src)?;
    let mut reader = File::open(src)?;
    let mut writer = open_for_write(dst, WriteMode::Overwrite)?;
    io::copy(&mut reader, &mut writer)?;
    copy_times(&src_meta, &writer)?;
    drop(writer);
    fs::set_permissions(dst, src_meta.permissions())
}

fn copy_times(src_meta: &Metadata, dst: &File) -> io::Result<()> {
    let mut times = fs::FileTimes::new();
    if let Ok(a) = src_meta.accessed() {
        times = times.set_accessed(a);
    }
    if let Ok(m) = src_meta.modified() {
        times = times.set_modified(m);
    }
    dst.set_times(times)
}

/// Create `to` as the same link as `from`, whose own type is `kind`.
#[cfg(unix)]
fn copy_link(from: &Path, _kind: fs::FileType, to: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(fs::read_link(from)?, to)
}

/// The same on Windows, where a link to a directory is of another kind than
/// one to a file. The link itself says which, also when it dangles.
#[cfg(windows)]
fn copy_link(from: &Path, kind: fs::FileType, to: &Path) -> io::Result<()> {
    use std::os::windows::fs::{FileTypeExt, symlink_dir, symlink_file};
    let target = fs::read_link(from)?;
    if kind.is_symlink_dir() {
        symlink_dir(target, to)
    } else {
        symlink_file(target, to)
    }
}

/// `shutil.copytree(src, dst, symlinks=True, copy_function=copy2)`.
fn copytree(src: &Path, dst: &Path) -> io::Result<()> {
    let src_meta = fs::metadata(src)?;
    fs::create_dir(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            copy_link(&from, ft, &to)?;
        } else if ft.is_dir() {
            copytree(&from, &to)?;
        } else {
            copy2(&from, &to)?;
        }
    }
    #[cfg(unix)]
    copy_times(&src_meta, &File::open(dst)?)?;
    fs::set_permissions(dst, src_meta.permissions())
}

fn is_empty_dir(path: &Path) -> io::Result<bool> {
    Ok(fs::read_dir(path)?.next().is_none())
}

/// A temporary name next to `dst` (same directory, hence same filesystem).
fn temp_sibling(dst: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let name = dst
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    dst.with_file_name(format!(
        ".{name}.fsfast-{}-{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Move across filesystems (the fallback of `shutil.move`), with the rules of
/// `rename(2)` for the destination but not all of its guarantees: the source
/// is copied to a temporary sibling of `dst` and renamed over it, so an
/// existing file (or symlink) is replaced atomically and never written
/// through; an existing empty directory is replaced by a directory; a file
/// never replaces a directory (`IsADirectory`); a directory never replaces a
/// file (`AlreadyExists`, see [`dir_onto_file`]) or a non-empty directory
/// (`DirectoryNotEmpty`).
///
/// What can be seen of the steps:
/// - an existing empty directory is removed just before the final rename. In
///   between, or if that rename fails, nothing is at `dst`;
/// - the source is removed last. If that fails, the complete copy is at
///   `dst`, and what could not be removed is left at `src`.
///
/// No failure leaves the data in neither place.
pub(crate) fn move_across_devices(src: &Path, dst: &Path) -> io::Result<()> {
    let src_meta = fs::symlink_metadata(src)?;
    let dst_meta = fs::symlink_metadata(dst).ok();
    let dst_is_dir = dst_meta.as_ref().is_some_and(|m| m.is_dir());
    let tmp = temp_sibling(dst);

    if src_meta.is_dir() {
        if dst.starts_with(src) {
            // shutil.Error (an OSError) in fsspec: reported as `Io`.
            return Err(io::Error::other(format!(
                "cannot move a directory '{}' into itself '{}'",
                src.display(),
                dst.display()
            )));
        }
        match &dst_meta {
            Some(_) if !dst_is_dir => return Err(dir_onto_file(dst)),
            Some(_) if !is_empty_dir(dst)? => {
                return Err(io::Error::from(io::ErrorKind::DirectoryNotEmpty));
            }
            _ => {}
        }
        if let Err(e) = copytree(src, &tmp) {
            let _ = fs::remove_dir_all(&tmp);
            return Err(e);
        }
        if dst_is_dir {
            // Portable replacement of the empty directory (Windows cannot
            // rename onto an existing directory).
            fs::remove_dir(dst)?;
        }
        if let Err(e) = rename(&tmp, dst) {
            let _ = fs::remove_dir_all(&tmp);
            return Err(e);
        }
        return fs::remove_dir_all(src);
    }

    if dst_is_dir {
        return Err(io::Error::from(io::ErrorKind::IsADirectory));
    }
    let copied = if src_meta.file_type().is_symlink() {
        copy_link(src, src_meta.file_type(), &tmp)
    } else {
        copy2(src, &tmp)
    };
    if let Err(e) = copied.and_then(|()| fs::rename(&tmp, dst)) {
        let _ = remove_file(&tmp);
        return Err(e);
    }
    // `os.unlink(src)`: a directory symlink or junction (which takes this
    // non-directory branch, `src_meta` being the link's own metadata) needs
    // `RemoveDirectoryW` on Windows.
    remove_file(src)
}

/// The error for moving a directory onto an existing non-directory.
///
/// `rename(2)` reports `ENOTDIR`, but fsspec's `mv` (`shutil.move`) retries a
/// failed rename as `copytree`, whose `makedirs` raises `FileExistsError`;
/// fsfast reports what fsspec users see: `AlreadyExists`.
fn dir_onto_file(dst: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "destination '{}' exists and is not a directory",
            dst.display()
        ),
    )
}

#[cfg(unix)]
fn rename(src: &Path, dst: &Path) -> io::Result<()> {
    fs::rename(src, dst)
}

/// `fs::rename` with the results of POSIX: on Windows it replaces a file with
/// a directory, and refuses the opposite with "access denied".
///
/// A directory is first moved without permission to replace anything, so a
/// file that appears at `dst` in the last moment is safe too. Only where
/// Windows refuses that does `fs::rename` decide: for a directory at `dst`,
/// and for "access denied", which it can work around.
#[cfg(windows)]
fn rename(src: &Path, dst: &Path) -> io::Result<()> {
    let is_dir = |p: &Path| fs::symlink_metadata(p).map(|m| m.is_dir());
    let src_is_dir = is_dir(src);
    if let Ok(true) = src_is_dir {
        match move_no_replace(src, dst) {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::AlreadyExists | io::ErrorKind::PermissionDenied
                ) => {}
            done => return done,
        }
        if let Ok(false) = is_dir(dst) {
            return Err(dir_onto_file(dst));
        }
    } else if let (Ok(false), Ok(true)) = (src_is_dir, is_dir(dst)) {
        return Err(io::Error::from(io::ErrorKind::IsADirectory));
    }
    fs::rename(src, dst)
}

/// `MoveFileExW` without flags: fails if `dst` exists in any form.
#[cfg(windows)]
fn move_no_replace(src: &Path, dst: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let (src, dst) = (wide(src)?, wide(dst)?);
    // SAFETY: both are NUL-terminated and live until the call returns.
    if unsafe { MoveFileExW(src.as_ptr(), dst.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A path for a direct system call: absolute, NUL-terminated and with the
/// prefix that lifts the limit of 260 characters.
#[cfg(windows)]
fn wide(path: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    let absolute = std::path::absolute(path)?;
    let units: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    let is = |prefix: &str| {
        units
            .iter()
            .copied()
            .take(prefix.len())
            .eq(prefix.encode_utf16())
    };
    let (prefix, rest) = if is(r"\\?\") || is(r"\\.\") {
        ("", 0)
    } else if is(r"\\") {
        (r"\\?\UNC\", 2)
    } else {
        (r"\\?\", 0)
    };
    Ok(prefix
        .encode_utf16()
        .chain(units.into_iter().skip(rest))
        .chain([0])
        .collect())
}

/// `rename(2)`, falling back to copy + delete when source and destination are
/// on different filesystems (`EXDEV`), like `shutil.move`.
///
/// `shutil.move` retries *any* failed rename as a copy. Two outcomes of that
/// are visible to fsspec users and reproduced here without copying: a
/// directory moved to a destination whose parents are missing succeeds
/// (`copytree` creates them), and a directory moved onto a file is
/// `AlreadyExists`.
pub(crate) fn rename_or_move(src: &Path, dst: &Path) -> io::Result<()> {
    match rename(src, dst) {
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            tracing::debug!(src = %src.display(), dst = %dst.display(), "cross-device move: copying");
            move_across_devices(src, dst)
        }
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && fs::symlink_metadata(src).is_ok_and(|m| m.is_dir())
                && dst
                    .parent()
                    .is_some_and(|p| !p.as_os_str().is_empty() && !p.exists()) =>
        {
            match ensure_parent(dst) {
                // The parent exists now, so this recurses at most once.
                Ok(()) => rename_or_move(src, dst),
                // Something that is not a directory (e.g. a dangling symlink)
                // is in the way: os.makedirs ignores that for intermediate
                // directories and its final mkdir fails like the rename did.
                Err(pe) if pe.kind() == io::ErrorKind::AlreadyExists => Err(e),
                Err(pe) => Err(pe),
            }
        }
        // The kernel resolves both parents before the source itself, so a
        // source that cannot be reached (missing, name too long, ...) can
        // surface as a destination error (`ENOTDIR`); shutil.move's copy
        // fallback opens the source first and reports the source's error.
        Err(e) if fs::symlink_metadata(src).is_err() => {
            Err(fs::symlink_metadata(src).err().unwrap_or(e))
        }
        Err(e)
            if e.kind() == io::ErrorKind::NotADirectory
                && fs::symlink_metadata(src).is_ok_and(|m| m.is_dir())
                && fs::symlink_metadata(dst).is_ok_and(|m| !m.is_dir()) =>
        {
            Err(dir_onto_file(dst))
        }
        // Moving something below a file. The code Windows reports for that has
        // no kind of its own; shutil.move's fallback (`os.mkdir` or `open` of
        // the destination), whose error fsspec users see, fails with
        // ERROR_PATH_NOT_FOUND.
        #[cfg(windows)]
        Err(_) if dst.parent().is_some_and(|p| p.is_file()) => Err(io::Error::from_raw_os_error(
            windows_sys::Win32::Foundation::ERROR_PATH_NOT_FOUND as i32,
        )),
        r => r,
    }
}

/// Set both timestamps of `path` to now, following symlinks, with the
/// permission rules of `os.utime(path, None)` (write access suffices).
#[cfg(unix)]
fn utime_now(path: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    // No file has a name with a NUL byte in it: the error a system call
    // gives for a malformed argument.
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
    let now = libc::timespec {
        tv_sec: 0,
        tv_nsec: libc::UTIME_NOW,
    };
    let times = [now; 2];
    // SAFETY: `path` is a NUL-terminated string and `times` an array of two
    // `timespec`, as utimensat(2) asks for. Both live until the call returns,
    // which only reads them and keeps neither pointer.
    let rc = unsafe { libc::utimensat(libc::AT_FDCWD, path.as_ptr(), times.as_ptr(), 0) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The same on Windows, with the access rights and flags of CPython's
/// `os.utime`: they also work for directories and read-only files.
#[cfg(windows)]
fn utime_now(path: &Path) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES,
    };
    let now = std::time::SystemTime::now();
    OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?
        .set_times(fs::FileTimes::new().set_accessed(now).set_modified(now))
}

/// fsspec `LocalFileSystem.touch`: update the timestamps of an existing path
/// (or create an empty file), then truncate it when `truncate`.
pub(crate) fn touch(path: &Path, truncate: bool) -> io::Result<()> {
    if path.exists() {
        utime_now(path)?;
    } else {
        OpenOptions::new().append(true).create(true).open(path)?;
    }
    if truncate {
        truncate_path(path)?;
    }
    Ok(())
}

/// `os.truncate(path, 0)`. The file is opened non-blocking so that a named
/// pipe fails at once (`ftruncate` refuses anything but a regular file)
/// instead of blocking the thread until a reader appears.
fn truncate_path(path: &Path) -> io::Result<()> {
    let mut oo = OpenOptions::new();
    oo.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        oo.custom_flags(libc::O_NONBLOCK);
    }
    oo.open(path)?.set_len(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makedirs_like_python() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a/b/c");
        makedirs(&p, false).unwrap();
        assert!(p.is_dir());
        assert_eq!(
            makedirs(&p, false).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        makedirs(&p, true).unwrap();
        let f = t.path().join("file");
        fs::write(&f, b"x").unwrap();
        assert_eq!(
            makedirs(&f, true).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            makedirs(&f.join("sub/leaf"), true).unwrap_err().kind(),
            // Windows does not tell a file in the way from a missing
            // directory; Python raises `FileNotFoundError` there as well.
            if cfg!(windows) {
                io::ErrorKind::NotFound
            } else {
                io::ErrorKind::NotADirectory
            }
        );
    }

    #[test]
    fn copy_refuses_same_file_and_keeps_data() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("f");
        fs::write(&f, b"precious").unwrap();
        let e = copy_file(&f, &f, WriteMode::Overwrite).unwrap_err();
        assert!(e.to_string().contains("same file"), "{e}");
        assert_eq!(fs::read(&f).unwrap(), b"precious");
        let g = t.path().join("g");
        assert_eq!(copy_file(&f, &g, WriteMode::CreateNew).unwrap(), 8);
        assert_eq!(
            copy_file(&f, &g, WriteMode::CreateNew).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        copy_file(&f, &g, WriteMode::Append).unwrap();
        assert_eq!(fs::read(&g).unwrap(), b"preciousprecious");
    }

    /// A hard link is the same file under another path: truncating it as the
    /// destination would empty the source.
    #[test]
    fn copying_onto_a_hard_link_keeps_the_content() {
        let t = tempfile::tempdir().unwrap();
        let (f, link) = (t.path().join("f"), t.path().join("link"));
        fs::write(&f, b"precious").unwrap();
        fs::hard_link(&f, &link).unwrap();
        for mode in [WriteMode::Overwrite, WriteMode::Append] {
            let e = copy_file(&f, &link, mode).unwrap_err();
            assert!(e.to_string().contains("same file"), "{e}");
            assert_eq!(fs::read(&f).unwrap(), b"precious");
        }
        // Equal content is not the same file.
        let copy = t.path().join("copy");
        fs::write(&copy, b"precious").unwrap();
        copy_file(&f, &copy, WriteMode::Overwrite).unwrap();
    }

    #[test]
    fn a_file_id_counts_only_within_its_volume() {
        use crate::stat::FileId;
        let a = FileId { volume: 1, ino: 7 };
        assert!(a.same_file(a));
        assert!(!a.same_file(FileId { volume: 2, ino: 7 }));
        assert!(!a.same_file(FileId { volume: 1, ino: 8 }));
        // A filesystem without ids: they prove nothing.
        let none = FileId { volume: 1, ino: 0 };
        assert!(!none.same_file(none));
    }

    /// Moving a link keeps its kind, alone and inside a directory, also when
    /// its target does not exist.
    #[cfg(windows)]
    #[test]
    fn a_moved_link_to_a_directory_stays_one() {
        use std::os::windows::fs::{FileTypeExt, symlink_dir, symlink_file};
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::create_dir(root.join("tree")).unwrap();
        // CI may create links; elsewhere it needs a privilege.
        if let Err(e) = symlink_dir(root.join("target"), root.join("tree/dir")) {
            assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "{e}");
            eprintln!("skipping: cannot create links: {e}");
            return;
        }
        symlink_dir(root.join("missing"), root.join("tree/dangling")).unwrap();
        symlink_file(root.join("missing"), root.join("tree/file")).unwrap();
        let kind = |p: &str| fs::symlink_metadata(root.join(p)).unwrap().file_type();
        move_across_devices(&root.join("tree"), &root.join("moved")).unwrap();
        assert!(kind("moved/dir").is_symlink_dir());
        assert!(kind("moved/dangling").is_symlink_dir());
        assert!(kind("moved/file").is_symlink_file());
        move_across_devices(&root.join("moved/dir"), &root.join("alone")).unwrap();
        assert!(kind("alone").is_symlink_dir());
        assert!(fs::read_dir(root.join("alone")).unwrap().next().is_none());
        assert!(root.join("target").is_dir());
    }

    /// The system call itself refuses any destination that exists, so there is
    /// no moment in which a new file there could be replaced.
    #[cfg(windows)]
    #[test]
    fn moving_without_replacing_refuses_whatever_is_there() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        fs::create_dir_all(root.join("dir/sub")).unwrap();
        fs::write(root.join("file"), b"keep").unwrap();
        fs::create_dir(root.join("empty")).unwrap();
        for dst in ["file", "empty"] {
            let e = move_no_replace(&root.join("dir"), &root.join(dst)).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists, "{dst}: {e}");
        }
        assert_eq!(fs::read(root.join("file")).unwrap(), b"keep");
        assert!(root.join("dir/sub").is_dir());
    }

    /// Moves of directories: the case of a name only, onto an empty
    /// directory, and to a path beyond the 260 characters of old Windows calls.
    #[test]
    fn directories_move_like_rename() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        fs::create_dir_all(root.join("dir/sub")).unwrap();
        rename_or_move(&root.join("dir"), &root.join("Dir")).unwrap();
        let names = |p: &Path| -> Vec<_> {
            fs::read_dir(p)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect()
        };
        assert_eq!(names(root), ["Dir"]);
        fs::create_dir(root.join("empty")).unwrap();
        rename_or_move(&root.join("Dir"), &root.join("empty")).unwrap();
        assert_eq!(names(root), ["empty"]);
        let deep = root.join("a".repeat(150)).join("b".repeat(150));
        fs::create_dir_all(&deep).unwrap();
        rename_or_move(&root.join("empty"), &deep.join("to")).unwrap();
        rename_or_move(&deep.join("to"), &root.join("back")).unwrap();
        assert!(root.join("back/sub").is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn copy_file_does_not_copy_permissions_but_copy2_does() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("exec");
        fs::write(&f, b"#!/bin/sh").unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o751)).unwrap();
        let plain = t.path().join("plain");
        copy_file(&f, &plain, WriteMode::Overwrite).unwrap();
        assert_ne!(
            fs::metadata(&plain).unwrap().permissions().mode() & 0o777,
            0o751
        );
        let full = t.path().join("full");
        copy2(&f, &full).unwrap();
        let m = fs::metadata(&full).unwrap();
        assert_eq!(m.permissions().mode() & 0o777, 0o751);
        assert_eq!(
            m.modified().unwrap(),
            fs::metadata(&f).unwrap().modified().unwrap()
        );
    }

    #[test]
    fn cross_device_fallback_keeps_rename_semantics() {
        // Exercise the fallback directly (same device here).
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        fs::create_dir_all(root.join("src/sub")).unwrap();
        fs::write(root.join("src/sub/f"), b"deep").unwrap();
        fs::write(root.join("src/top"), b"top").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("top", root.join("src/link")).unwrap();
        move_across_devices(&root.join("src"), &root.join("dst")).unwrap();
        assert!(!root.join("src").exists());
        assert_eq!(fs::read(root.join("dst/sub/f")).unwrap(), b"deep");
        #[cfg(unix)]
        assert_eq!(
            fs::read_link(root.join("dst/link")).unwrap(),
            Path::new("top")
        );

        // File onto file replaces; file onto directory fails.
        fs::write(root.join("a"), b"A").unwrap();
        fs::write(root.join("b"), b"B").unwrap();
        move_across_devices(&root.join("a"), &root.join("b")).unwrap();
        assert_eq!(fs::read(root.join("b")).unwrap(), b"A");
        assert_eq!(
            move_across_devices(&root.join("b"), &root.join("dst"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::IsADirectory
        );
        // Directory onto a non-empty directory / a file / into itself.
        fs::create_dir(root.join("d2")).unwrap();
        assert_eq!(
            move_across_devices(&root.join("d2"), &root.join("dst"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::DirectoryNotEmpty
        );
        assert_eq!(
            move_across_devices(&root.join("d2"), &root.join("b"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            rename_or_move(&root.join("d2"), &root.join("b"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            move_across_devices(&root.join("dst"), &root.join("dst/sub/x"))
                .unwrap_err()
                .kind(),
            // shutil.Error, an OSError, in fsspec.
            io::ErrorKind::Other
        );
        // Directory onto an empty directory replaces it.
        fs::create_dir(root.join("empty")).unwrap();
        move_across_devices(&root.join("dst"), &root.join("empty")).unwrap();
        assert_eq!(fs::read(root.join("empty/top")).unwrap(), b"top");
        // A symlink destination is replaced, not written through.
        #[cfg(unix)]
        {
            fs::write(root.join("target"), b"untouched").unwrap();
            std::os::unix::fs::symlink(root.join("target"), root.join("ln")).unwrap();
            fs::write(root.join("c"), b"C").unwrap();
            move_across_devices(&root.join("c"), &root.join("ln")).unwrap();
            assert_eq!(fs::read(root.join("target")).unwrap(), b"untouched");
            assert_eq!(fs::read(root.join("ln")).unwrap(), b"C");
            assert!(
                !fs::symlink_metadata(root.join("ln"))
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
        }
        // No temporary files are left behind.
        let leftovers: Vec<_> = fs::read_dir(root)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".fsfast-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        // Missing source.
        assert_eq!(
            move_across_devices(&root.join("nope"), &root.join("x"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn touch_like_fsspec() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("t");
        touch(&f, false).unwrap();
        assert_eq!(fs::metadata(&f).unwrap().len(), 0);
        fs::write(&f, b"keep").unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        File::options()
            .write(true)
            .open(&f)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(old).set_accessed(old))
            .unwrap();
        touch(&f, false).unwrap();
        let m = fs::metadata(&f).unwrap();
        assert_eq!(m.len(), 4, "touch without truncate keeps the content");
        assert!(m.modified().unwrap() > old, "mtime was updated");
        touch(&f, true).unwrap();
        assert_eq!(fs::metadata(&f).unwrap().len(), 0);
        assert_eq!(
            touch(t.path(), true).unwrap_err().kind(),
            // `os.truncate` of a directory: `PermissionError` on Windows.
            if cfg!(windows) {
                io::ErrorKind::PermissionDenied
            } else {
                io::ErrorKind::IsADirectory
            }
        );
        touch(t.path(), false).unwrap();
    }

    /// `utime_now` alone: `touch` asks `Path::exists` first, which hides
    /// these errors.
    #[cfg(unix)]
    #[test]
    fn utime_now_reports_the_errno() {
        use std::os::unix::ffi::OsStrExt;
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("file");
        fs::write(&file, b"").unwrap();
        let errno = |p: &Path| utime_now(p).unwrap_err().raw_os_error();
        assert_eq!(errno(&t.path().join("missing")), Some(libc::ENOENT));
        assert_eq!(errno(&file.join("below")), Some(libc::ENOTDIR));
        // A NUL byte must not cut the path off: `file` exists.
        let mut nul = file.clone().into_os_string();
        nul.push(std::ffi::OsStr::from_bytes(b"\0tail"));
        assert_eq!(errno(Path::new(&nul)), Some(libc::EINVAL));
    }

    /// Both times become the time of the call, whatever they were (here
    /// before 1970), and a symlink is followed.
    #[cfg(unix)]
    #[test]
    fn utime_now_through_a_symlink_from_before_1970() {
        use std::time::{Duration, SystemTime};
        let t = tempfile::tempdir().unwrap();
        let (file, link) = (t.path().join("file"), t.path().join("link"));
        fs::write(&file, b"").unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let old = SystemTime::UNIX_EPOCH - Duration::new(86_400, 500_000_000);
        let times = fs::FileTimes::new().set_modified(old).set_accessed(old);
        File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_times(times)
            .unwrap();
        assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), old);
        // The clock of the file system may lag by a tick.
        let before = SystemTime::now() - Duration::from_secs(2);
        utime_now(&link).unwrap();
        let after = SystemTime::now() + Duration::from_secs(2);
        let m = fs::metadata(&file).unwrap();
        for time in [m.modified().unwrap(), m.accessed().unwrap()] {
            assert!(before <= time && time <= after, "{time:?}");
        }
    }

    /// Write access is enough, as for `os.utime(path, None)`: `/dev/null` is
    /// root's and everyone may write to it. Setting the same times
    /// explicitly is for the owner only (`EPERM`). As root both work, so
    /// this proves something only for other users.
    #[cfg(unix)]
    #[test]
    fn utime_now_of_a_writable_file_of_another_user() {
        utime_now(Path::new("/dev/null")).unwrap();
    }

    /// The path goes to the system as its bytes. Linux only: macOS refuses
    /// to create a name that is not UTF-8.
    #[cfg(target_os = "linux")]
    #[test]
    fn touch_a_name_that_is_not_utf8() {
        use std::os::unix::ffi::OsStrExt;
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join(std::ffi::OsStr::from_bytes(b"\xff\xfe"));
        touch(&file, false).unwrap();
        touch(&file, false).unwrap();
        assert!(file.exists());
    }
}
