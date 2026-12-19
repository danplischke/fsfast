//! Building fsspec `LocalFileSystem.info()` results.
//!
//! fsspec reports `name`, `size`, `type`, `created`, `islink`, `mode`, `uid`,
//! `gid`, `mtime`, `ino`, `nlink` and, for symlinks, `destination`. Two
//! flavours exist and both are reproduced:
//!
//! * [`info_path`] (`info(str)`): a symlink is followed, so type, size and the
//!   stat fields describe the target (`islink` is true); a broken link is
//!   `NotFound`.
//! * [`info_entry`] (`info(DirEntry)`, used by `ls`/`find`): the stat fields
//!   come from `lstat`, a symlink's type is `"other"`, its size is the
//!   target's (0 if broken).
//!
//! On Windows the two flavours differ in `ino` and `nlink` as well: a
//! `DirEntry`'s stat has neither (0), `os.stat` reads both from the file.
//!
//! `created` is `st_birthtime` where Python exposes it (macOS, BSD, Windows)
//! and `st_ctime` otherwise (Linux), as floats with the same arithmetic as
//! CPython (`sec + nsec * 1e-9`).

use std::fs::{self, DirEntry, File, Metadata};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fsfast_core::{Error, ErrorKind, FileInfo, FileType, Result, Value};

use crate::paths::join;

/// The [`ErrorKind`] for an I/O error, matching the exception class Python
/// raises for the same failure.
///
/// The core mapping follows `std::io::ErrorKind`, which turns `EINVAL` and
/// `ENAMETOOLONG` into `InvalidInput` (Python: `ValueError`) and
/// `EOPNOTSUPP` into `Unsupported` (`NotImplementedError`). For those errnos
/// Python raises a plain `OSError(errno, ...)` (PEP 3151 has no subclass for
/// them), and fsspec's local filesystem lets it through, so an OS error of
/// those kinds is reported as `Io` (the errno stays attached as a detail).
/// Errors fsfast synthesises itself keep their kind.
pub(crate) fn os_kind(e: &std::io::Error) -> ErrorKind {
    let kind = Error::from(std::io::Error::from(e.kind())).kind();
    match kind {
        ErrorKind::InvalidInput | ErrorKind::Unsupported if e.raw_os_error().is_some() => {
            ErrorKind::Io
        }
        k => k,
    }
}

/// Map an I/O error, naming the fsspec path.
pub(crate) fn io_err(e: std::io::Error, path: &str) -> Error {
    let kind = os_kind(&e);
    Error::from(e).with_kind(kind).with_path(path)
}

/// The subset of `os.stat_result` fsspec reports.
#[derive(Debug, Clone)]
pub(crate) struct Stat {
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// `st_ino`: 128 bits wide because CPython reports the full 128-bit
    /// file id on Windows (ReFS ids use the high half).
    pub ino: u128,
    pub nlink: u64,
    pub mtime: SystemTime,
    pub mtime_secs: f64,
    pub mtime_ns: i128,
    pub created: SystemTime,
    pub created_secs: f64,
}

fn system_time(sec: i64, nsec: i64) -> SystemTime {
    let nsec = nsec.clamp(0, 999_999_999) as u32;
    if sec >= 0 {
        UNIX_EPOCH + Duration::new(sec as u64, nsec)
    } else {
        UNIX_EPOCH - Duration::new(sec.unsigned_abs(), 0) + Duration::new(0, nsec)
    }
}

/// CPython's float timestamp: `sec + nsec * 1e-9`.
fn float_secs(sec: i64, nsec: i64) -> f64 {
    sec as f64 + nsec as f64 * 1e-9
}

#[cfg(windows)]
fn split_time(t: SystemTime) -> (i64, i64) {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, i64::from(d.subsec_nanos())),
        Err(e) => {
            let d = e.duration();
            let mut sec = -(d.as_secs() as i64);
            let mut nsec = i64::from(d.subsec_nanos());
            if nsec > 0 {
                sec -= 1;
                nsec = 1_000_000_000 - nsec;
            }
            (sec, nsec)
        }
    }
}

#[cfg(unix)]
pub(crate) fn stat_of(meta: &Metadata) -> Stat {
    use std::os::unix::fs::MetadataExt;
    let (msec, mnsec) = (meta.mtime(), meta.mtime_nsec());
    // Linux/Android Python has no st_birthtime: fsspec falls back to st_ctime.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let (csec, cnsec) = (meta.ctime(), meta.ctime_nsec());
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let (csec, cnsec) = match meta
        .created()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
    {
        Some(d) => (d.as_secs() as i64, i64::from(d.subsec_nanos())),
        None => (meta.ctime(), meta.ctime_nsec()),
    };
    Stat {
        mode: meta.mode(),
        uid: meta.uid(),
        gid: meta.gid(),
        ino: u128::from(meta.ino()),
        nlink: meta.nlink(),
        mtime: system_time(msec, mnsec),
        mtime_secs: float_secs(msec, mnsec),
        mtime_ns: i128::from(msec) * 1_000_000_000 + i128::from(mnsec),
        created: system_time(csec, cnsec),
        created_secs: float_secs(csec, cnsec),
    }
}

/// `os.stat_result` from metadata alone, as CPython builds it on Windows
/// for a `DirEntry` (`find_data_to_file_info`): the find data carries no
/// file index and no link count, so `st_ino` and `st_nlink` are 0. Results
/// of `os.stat(path)` fill both in with [`with_file_ids`].
#[cfg(windows)]
pub(crate) fn stat_of(meta: &Metadata) -> Stat {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    // CPython's attributes_to_mode(): directories get the execute bits...
    let attrs = meta.file_attributes();
    let mut mode: u32 = if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
        0o040000 | 0o111
    } else {
        0o100000
    };
    mode |= if attrs & FILE_ATTRIBUTE_READONLY != 0 {
        0o444
    } else {
        0o666
    };
    // ...and _Py_attribute_data_to_stat() then only swaps the file type
    // bits of a symlink, so a directory symlink is 0o120777.
    if meta.file_type().is_symlink() && attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        mode = (mode & !0o170000) | 0o120000;
    }
    let (msec, mnsec) = split_time(meta.modified().unwrap_or(UNIX_EPOCH));
    let (csec, cnsec) = split_time(meta.created().unwrap_or(UNIX_EPOCH));
    Stat {
        mode,
        uid: 0,
        gid: 0,
        ino: 0,
        nlink: 0,
        mtime: system_time(msec, mnsec),
        mtime_secs: float_secs(msec, mnsec),
        mtime_ns: i128::from(msec) * 1_000_000_000 + i128::from(mnsec),
        created: system_time(csec, cnsec),
        created_secs: float_secs(csec, cnsec),
    }
}

/// Which file it is: an id means something only within its volume.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileId {
    pub(crate) volume: u64,
    /// `st_ino`; 0 if the filesystem has no ids.
    pub(crate) ino: u128,
}

#[cfg(any(windows, test))]
impl FileId {
    /// Whether the ids prove that both are the same file. Different ids do
    /// not prove the opposite: some network filesystems make up new ones.
    pub(crate) fn same_file(self, other: FileId) -> bool {
        self.ino != 0 && self == other
    }
}

/// `st_ino` (with its volume) and `st_nlink` of an open file, as CPython's `os.stat` /
/// `os.fstat` report them on Windows (`_Py_attribute_data_to_stat`): the
/// full 128-bit file id (`FileIdInfo`, `st_ino | st_ino_high << 64`),
/// falling back to the 64-bit file index when the id is zero, and
/// `nNumberOfLinks`. `None` if the handle cannot be queried.
#[cfg(windows)]
pub(crate) fn file_ids(file: &File) -> Option<(FileId, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };
    let handle = file.as_raw_handle();
    // SAFETY: `handle` is a valid open handle owned by `file` for the
    // duration of the call; the out-structure is zero-initialised plain data
    // of the size passed.
    let by_handle = unsafe {
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        (GetFileInformationByHandle(handle, &mut info) != 0).then_some(info)
    }?;
    // SAFETY: as above, with the buffer size of FILE_ID_INFO.
    let id = unsafe {
        let mut info: FILE_ID_INFO = std::mem::zeroed();
        let ok = GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        );
        (ok != 0).then_some(info)
    };
    let mut id = id.map_or(FileId { volume: 0, ino: 0 }, |i| FileId {
        volume: i.VolumeSerialNumber,
        ino: u128::from_le_bytes(i.FileId.Identifier),
    });
    if id.ino == 0 {
        id = FileId {
            volume: u64::from(by_handle.dwVolumeSerialNumber),
            ino: (u128::from(by_handle.nFileIndexHigh) << 32) | u128::from(by_handle.nFileIndexLow),
        };
    }
    Some((id, u64::from(by_handle.nNumberOfLinks)))
}

/// [`file_ids`] of a path, following symlinks or not. Opening with no access
/// rights and backup semantics works for files and directories alike and is
/// not blocked by other processes' share modes, like CPython's own `os.stat`.
#[cfg(windows)]
pub(crate) fn file_ids_at(path: &Path, follow: bool) -> Option<(FileId, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let flags = if follow {
        FILE_FLAG_BACKUP_SEMANTICS
    } else {
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
    };
    let file = fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(flags)
        .open(path);
    file_ids(&file.ok()?)
}

/// Fill in `st_ino`/`st_nlink` for `os.stat(path)` (following symlinks). If
/// the path cannot be opened CPython falls
/// back to the directory entry, whose ids are 0 (left as they are).
#[cfg(windows)]
fn with_file_ids(mut st: Stat, path: &Path) -> Stat {
    if let Some((id, nlink)) = file_ids_at(path, true) {
        st.ino = id.ino;
        st.nlink = nlink;
    }
    st
}

/// The stat fields of `os.stat(path)` for metadata `meta` of `path`.
fn stat_path(meta: &Metadata, path: &Path) -> Stat {
    #[cfg(windows)]
    {
        with_file_ids(stat_of(meta), path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        stat_of(meta)
    }
}

/// The stat fields of `os.fstat(file)` for metadata `meta` of `file`.
fn stat_file(meta: &Metadata, file: &File) -> Stat {
    #[cfg(windows)]
    {
        let mut st = stat_of(meta);
        if let Some((id, nlink)) = file_ids(file) {
            st.ino = id.ino;
            st.nlink = nlink;
        }
        st
    }
    #[cfg(not(windows))]
    {
        let _ = file;
        stat_of(meta)
    }
}

fn type_of(meta: &Metadata) -> FileType {
    if meta.is_dir() {
        FileType::Directory
    } else if meta.is_file() {
        FileType::File
    } else {
        FileType::Other
    }
}

fn build(
    name: String,
    st: &Stat,
    file_type: FileType,
    size: u64,
    islink: bool,
    destination: Option<String>,
) -> FileInfo {
    let mut info = FileInfo {
        name,
        size,
        file_type,
        modified: Some(st.mtime),
        created: Some(st.created),
        version: Some(format!("{:x}-{:x}-{:x}", st.ino, st.mtime_ns, size)),
        extra: Default::default(),
    };
    info.set("created", Value::Float(st.created_secs));
    info.set("islink", islink);
    info.set("mode", st.mode);
    info.set("uid", st.uid);
    info.set("gid", st.gid);
    info.set("mtime", Value::Float(st.mtime_secs));
    // `Value::Int` is an i64: a wider id (a Windows ReFS file id, or a unix
    // inode above i64::MAX) travels as its decimal string and the Python
    // layer turns it back into an int (fsfast-py `info_to_py`).
    info.set(
        "ino",
        i64::try_from(st.ino).map_or_else(|_| Value::Str(st.ino.to_string()), Value::Int),
    );
    info.set("nlink", st.nlink);
    if let Some(d) = destination {
        info.set("destination", d);
    }
    info
}

fn read_link(path: &str) -> Result<String> {
    fs::read_link(path)
        .map(|t| python_link_target(&t))
        .map_err(|e| io_err(e, path))
}

/// A symlink target as Python's `os.readlink` returns it.
///
/// On Windows CPython returns the reparse point's substitute name with the
/// NT prefix `\??\` turned into `\\?\` (`\\?\C:\dir`), while Rust's
/// `read_link` goes on to convert that verbatim path to a plain one
/// (`C:\dir`, `\\server\share`). Such a plain absolute result can only come
/// from that conversion (relative targets are returned as stored), so the
/// verbatim prefix is put back.
fn python_link_target(target: &Path) -> String {
    let s = target.to_string_lossy();
    #[cfg(windows)]
    {
        let b = s.as_bytes();
        if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
            return format!(r"\\?\{s}");
        }
        if let Some(unc) = s.strip_prefix(r"\\")
            && !unc.starts_with(['?', '.'])
        {
            return format!(r"\\?\UNC\{unc}");
        }
    }
    s.into_owned()
}

/// fsspec `info(path)` for a stripped path.
pub(crate) fn info_path(name: &str) -> Result<FileInfo> {
    let lmeta = fs::symlink_metadata(name).map_err(|e| io_err(e, name))?;
    let link = lmeta.file_type().is_symlink();
    let meta = if link {
        fs::metadata(name).map_err(|e| io_err(e, name))?
    } else {
        lmeta
    };
    let destination = if link { Some(read_link(name)?) } else { None };
    Ok(build(
        name.to_owned(),
        &stat_path(&meta, Path::new(name)),
        type_of(&meta),
        meta.len(),
        link,
        destination,
    ))
}

/// fsspec `info(DirEntry)`; `name` is the entry's stripped path.
pub(crate) fn info_entry(name: String, entry: &DirEntry) -> Result<FileInfo> {
    let lmeta = entry.metadata().map_err(|e| io_err(e, &name))?;
    let ft = lmeta.file_type();
    let link = ft.is_symlink();
    let file_type = if ft.is_dir() {
        FileType::Directory
    } else if ft.is_file() {
        FileType::File
    } else {
        FileType::Other
    };
    let (size, destination) = if link {
        // Use the OS path, not `name`: a non-UTF-8 file name is only
        // approximated by `name` (lossy) and would not resolve.
        let os_path = entry.path();
        let size = fs::metadata(&os_path).map(|m| m.len()).unwrap_or(0);
        let destination = fs::read_link(&os_path)
            .map(|t| python_link_target(&t))
            .map_err(|e| io_err(e, &name))?;
        (size, Some(destination))
    } else {
        (lmeta.len(), None)
    };
    Ok(build(
        name,
        &stat_of(&lmeta),
        file_type,
        size,
        link,
        destination,
    ))
}

/// Info for a file just opened at `name` (`fstat` of the handle, plus the
/// `islink`/`destination` of the path), consistent with [`info_path`].
pub(crate) fn info_open(name: &str, file: &File) -> Result<FileInfo> {
    let meta = file.metadata().map_err(|e| io_err(e, name))?;
    if meta.is_dir() {
        return Err(Error::is_a_directory(name));
    }
    let link = fs::symlink_metadata(name)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);
    let destination = if link { read_link(name).ok() } else { None };
    Ok(build(
        name.to_owned(),
        &stat_file(&meta, file),
        type_of(&meta),
        meta.len(),
        link,
        destination,
    ))
}

/// The entries of directory `dir` (a stripped path) as fsspec's `ls` reports
/// them; entries that vanish while listing are skipped, like fsspec does.
pub(crate) fn list_dir(dir: &str) -> Result<Vec<FileInfo>> {
    let rd = fs::read_dir(dir).map_err(|e| io_err(e, dir))?;
    let mut out = Vec::new();
    for entry in rd {
        let entry = entry.map_err(|e| io_err(e, dir))?;
        let file_name = entry.file_name();
        let name = match file_name.to_str() {
            Some(s) => join(dir, s),
            None => {
                // Python would carry surrogate escapes; Rust strings cannot.
                tracing::warn!(dir, name = ?file_name, "non-UTF-8 file name listed lossily");
                join(dir, &file_name.to_string_lossy())
            }
        };
        match info_entry(name, &entry) {
            Ok(i) => out.push(i),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

/// fsspec `ls(path, detail=True)`, sorted by name.
pub(crate) fn ls(path: &str) -> Result<Vec<FileInfo>> {
    let info = info_path(path)?;
    if !info.is_dir() {
        return Ok(vec![info]);
    }
    let mut v = list_dir(path)?;
    v.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(v)
}

/// Whether `path` exists, following symlinks (`os.path.exists`: any error,
/// including a broken symlink or a permission problem, means "no").
pub(crate) fn exists(path: &Path) -> bool {
    fs::metadata(path).is_ok()
}

/// Whether `path` is a regular file or a directory (following symlinks), as
/// `os.path.isfile` / `os.path.isdir` see it. Errors other than "does not
/// exist" are returned so callers can report them precisely.
pub(crate) fn kind_of(path: &Path) -> std::io::Result<Option<FileType>> {
    match fs::metadata(path) {
        Ok(m) => Ok(Some(type_of(&m))),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_seconds_match_cpython_arithmetic() {
        // CPython: 1795515897 + 894360800 * 1e-9
        let f = float_secs(1_795_515_897, 894_360_800);
        assert_eq!(f, 1_795_515_897f64 + 894_360_800f64 * 1e-9);
        assert_eq!(system_time(1, 5), UNIX_EPOCH + Duration::new(1, 5));
        assert_eq!(system_time(-2, 0), UNIX_EPOCH - Duration::from_secs(2));
    }

    #[test]
    fn wide_inode_numbers_are_not_truncated() {
        let meta = fs::metadata(".").unwrap();
        let mut st = stat_of(&meta);
        st.ino = 42;
        let i = build("x".into(), &st, FileType::File, 0, false, None);
        assert_eq!(i.extra["ino"], Value::Int(42));
        // A ReFS file id (high half set) as CPython reports it on Windows.
        st.ino = (7u128 << 64) | 5;
        let i = build("x".into(), &st, FileType::File, 0, false, None);
        assert_eq!(
            i.extra["ino"],
            Value::Str("129127208515966861317".into()),
            "full 128-bit id as a decimal string"
        );
        assert!(i.version.unwrap().starts_with("70000000000000005-"));
        st.ino = u128::from(u64::MAX);
        let i = build("x".into(), &st, FileType::File, 0, false, None);
        assert_eq!(i.extra["ino"], Value::Str(u64::MAX.to_string()));
    }
}
