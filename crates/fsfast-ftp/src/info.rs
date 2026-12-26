//! [`FileInfo`] from listing entries, with the keys of fsspec's
//! `FTPFileSystem`: the facts of `MLSD` under their lower-case names, or the
//! columns of `LIST` as `modify`, `unix.mode`, `unix.owner`, `unix.group`.

use fsfast_core::{FileInfo, FileType, Result};

use crate::proto::{Encoding, ListEntry, MlsxEntry, parse_time};

/// The order of the keys of an `info()` dict: that of the reference for a
/// `LIST` entry. An `MLSD` entry's facts that are not named here follow.
pub const INFO_KEYS: &[&str] = &[
    "modify",
    "unix.owner",
    "unix.group",
    "unix.mode",
    "size",
    "type",
    "name",
];

/// What an entry of a listing is.
#[derive(Debug)]
pub(crate) enum Listed {
    /// A child of the directory.
    Child(FileInfo),
    /// The directory itself (`cdir`, `.`): it exists, even if empty.
    Itself,
    /// Its parent, or something that cannot be addressed.
    Skipped,
}

/// The entry of `MLST` or `MLSD` for the thing called `name`, a full path.
pub(crate) fn from_facts(name: String, entry: &MlsxEntry<'_>) -> FileInfo {
    let mut info = FileInfo::file(name, 0);
    info.file_type = FileType::Other;
    for (fact, value) in entry.facts() {
        match fact.as_str() {
            "type" => match value.to_ascii_lowercase().as_str() {
                "file" => info.file_type = FileType::File,
                "dir" | "cdir" | "pdir" => info.file_type = FileType::Directory,
                // `OS.unix=symlink` and the like: the reference passes the
                // server's words on.
                _ => info.set("type", value),
            },
            // An unusable size counts as absent.
            "size" => info.size = value.parse().unwrap_or(0),
            _ => {
                if fact == "modify" {
                    info.modified = parse_time(&value);
                }
                info.set(fact, value);
            }
        }
    }
    if !info.is_file() {
        info.size = 0;
    }
    info
}

/// One line of `MLSD directory`.
pub(crate) fn from_mlsd(directory: &str, line: &[u8], encoding: Encoding) -> Result<Listed> {
    let entry = MlsxEntry::parse(line)?;
    let kind = entry.facts().find(|(fact, _)| fact == "type");
    match kind.map(|(_, value)| value.to_ascii_lowercase()).as_deref() {
        Some("cdir") => return Ok(Listed::Itself),
        Some("pdir") => return Ok(Listed::Skipped),
        _ => {}
    }
    place(directory, entry.name, encoding, |name| {
        from_facts(name, &entry)
    })
}

/// One line of `LIST directory`.
pub(crate) fn from_list(directory: &str, line: &[u8], encoding: Encoding) -> Result<Listed> {
    let Some(entry) = ListEntry::parse(line) else {
        tracing::debug!(line = %String::from_utf8_lossy(line), "not an entry of LIST");
        return Ok(Listed::Skipped);
    };
    place(directory, entry.name, encoding, |name| {
        let text = |bytes| String::from_utf8_lossy(bytes).into_owned();
        let info = if entry.mode.starts_with(b"d") {
            FileInfo::directory(name)
        } else {
            // Symbolic links too, as in the reference.
            FileInfo::file(name, entry.size)
        };
        info.with_extra("modify", entry.modify.map(text).join(" "))
            .with_extra("unix.mode", text(entry.mode))
            .with_extra("unix.owner", text(entry.owner))
            .with_extra("unix.group", text(entry.group))
    })
}

/// Decide whether `name` is a child of `directory`. Some servers send full
/// paths; a name that leads anywhere else must not be believed, or a
/// recursive download would write outside its target.
fn place(
    directory: &str,
    name: &[u8],
    encoding: Encoding,
    build: impl FnOnce(String) -> FileInfo,
) -> Result<Listed> {
    let name = encoding.decode(name)?;
    let prefix = format!("{}/", directory.trim_end_matches('/'));
    let base = name.strip_prefix(&prefix).unwrap_or(&name);
    Ok(match base {
        "." => Listed::Itself,
        ".." => Listed::Skipped,
        // `LIST` of a file, on ProFTPD.
        _ if name == directory => Listed::Skipped,
        _ if base.is_empty() || base.contains('/') => {
            tracing::warn!(
                directory,
                name,
                "skipped an entry that is not in the directory"
            );
            Listed::Skipped
        }
        _ => Listed::Child(build(format!("{prefix}{base}"))),
    })
}
