//! The local end of a download whose parts arrive in any order.
//!
//! Such a file has its full size from the start, so one that was cut short
//! looks complete and holds zeros. [`LocalDownload`] therefore writes beside
//! the target and renames at the end: under the target's name there is the
//! old file or the complete new one, also after the process was killed.

use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A local file being downloaded. It appears under its name with
/// [`commit`](Self::commit); dropped before that, it leaves nothing behind
/// and an existing file as it was.
///
/// A rename would change more than the content of some targets. These are
/// written in place, as [`File::create`] would: anything but a regular file,
/// a file with several hard links or of another owner, a link that points to
/// nothing, and a file in a directory that takes no new files. A download that
/// is dropped then removes the partial file. A target that is a symbolic link
/// stays one, and an existing file keeps its permissions.
///
/// Nothing is flushed to the disk. All methods block.
#[derive(Debug)]
pub struct LocalDownload {
    file: Arc<File>,
    /// Where the content belongs; no symbolic link.
    target: PathBuf,
    /// The name it has until then; `None` when written in place.
    temp: Option<PathBuf>,
    /// What to remove when dropped.
    unfinished: Option<PathBuf>,
}

impl LocalDownload {
    /// Start a download to `local`. Fails where [`File::create`] would.
    pub fn create(local: &Path) -> io::Result<Self> {
        let (target, existing) = match fs::metadata(local) {
            Ok(found) if found.is_file() => {
                // Not writable: an error, although a rename would replace it.
                OpenOptions::new().write(true).open(local)?;
                (fs::canonicalize(local)?, Some(found))
            }
            Ok(_) => return Self::in_place(local),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if fs::symlink_metadata(local).is_ok() {
                    return Self::in_place(local);
                }
                (local.to_owned(), None)
            }
            Err(e) => return Err(e),
        };
        let (file, temp) = match create_beside(&target) {
            Ok(created) => created,
            // The file itself may still be writable, or the error is the
            // caller's to see (no such directory).
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::PermissionDenied
                        | io::ErrorKind::ReadOnlyFilesystem
                        | io::ErrorKind::NotFound
                ) =>
            {
                return Self::in_place(local);
            }
            Err(e) => return Err(e),
        };
        let download = LocalDownload {
            file: Arc::new(file),
            target,
            unfinished: Some(temp.clone()),
            temp: Some(temp),
        };
        match existing {
            Some(existing) if !take_after(&download.file, &existing)? => Self::in_place(local),
            _ => Ok(download),
        }
    }

    fn in_place(local: &Path) -> io::Result<Self> {
        let file = File::create(local)?;
        let regular = file.metadata()?.is_file();
        let target = match regular {
            true => fs::canonicalize(local)?,
            false => local.to_owned(),
        };
        Ok(LocalDownload {
            file: Arc::new(file),
            unfinished: regular.then(|| target.clone()),
            target,
            temp: None,
        })
    }

    /// The file to write to.
    pub fn file(&self) -> &Arc<File> {
        &self.file
    }

    /// The content is complete: give the file its name.
    pub fn commit(mut self) -> io::Result<()> {
        if let Some(temp) = &self.temp
            && let Err(e) = fs::rename(temp, &self.target)
        {
            // A file that is a mount point (as in containers) cannot be
            // replaced, on Windows one that another program has open.
            tracing::debug!(error = %e, "cannot rename a download, copying it");
            self.copy_over(temp)?;
            return Ok(());
        }
        self.unfinished = None;
        Ok(())
    }

    fn copy_over(&self, temp: &Path) -> io::Result<()> {
        let mut content = File::open(temp)?;
        let mut target = File::create(&self.target)?;
        let copied = io::copy(&mut content, &mut target);
        if copied.is_err() {
            drop(target);
            let _ = fs::remove_file(&self.target);
        }
        copied.map(drop)
    }
}

impl Drop for LocalDownload {
    fn drop(&mut self) {
        if let Some(unfinished) = self.unfinished.take() {
            let _ = fs::remove_file(unfinished);
        }
    }
}

/// A new file in the directory of `target`, which a rename stays within.
fn create_beside(target: &Path) -> io::Result<(File, PathBuf)> {
    loop {
        // Each `RandomState` has other keys.
        let random = RandomState::new().hash_one(std::process::id());
        let temp = target.with_file_name(format!(".fsfast-{random:016x}.part"));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => return Ok((file, temp)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

/// Give `file` the permissions of `existing`, which it is to replace.
/// `false` if replacing it would change more than its content.
#[cfg(unix)]
fn take_after(file: &File, existing: &fs::Metadata) -> io::Result<bool> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let new = file.metadata()?;
    if existing.nlink() > 1 || (existing.uid(), existing.gid()) != (new.uid(), new.gid()) {
        return Ok(false);
    }
    file.set_permissions(fs::Permissions::from_mode(existing.mode() & 0o777))?;
    Ok(true)
}

/// Windows: the new file takes the permissions of its directory.
#[cfg(not(unix))]
fn take_after(_file: &File, _existing: &fs::Metadata) -> io::Result<bool> {
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let random = RandomState::new().hash_one(name);
            let dir = std::env::temp_dir().join(format!("fsfast-download-{name}-{random:x}"));
            fs::create_dir(&dir).unwrap();
            Dir(fs::canonicalize(dir).unwrap())
        }

        fn names(&self) -> Vec<String> {
            let entries = fs::read_dir(&self.0).unwrap();
            let mut names: Vec<_> = entries
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write(download: &LocalDownload, data: &[u8]) {
        (&**download.file()).write_all(data).unwrap();
    }

    // spec: none
    // The name shows the old file or the complete new one, never a part.
    #[test]
    fn a_file_appears_when_it_is_complete() {
        let dir = Dir::new("appears");
        let path = dir.0.join("f");
        for old in [None, Some(&b"old"[..])] {
            if let Some(old) = old {
                fs::write(&path, old).unwrap();
            }
            let before = fs::read(&path).ok();
            let download = LocalDownload::create(&path).unwrap();
            download.file().set_len(1000).unwrap();
            write(&download, b"new");
            assert_eq!(fs::read(&path).ok(), before, "while it is written");
            drop(download);
            assert_eq!(fs::read(&path).ok(), before, "after it was given up");
            assert_eq!(dir.names().len(), usize::from(before.is_some()));

            let download = LocalDownload::create(&path).unwrap();
            write(&download, b"new");
            download.commit().unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"new");
            assert_eq!(dir.names(), ["f"]);
            fs::remove_file(&path).unwrap();
        }
    }

    // spec: none
    // What `File::create` refuses is refused, and nothing is left.
    #[test]
    fn impossible_targets_are_errors() {
        let dir = Dir::new("impossible");
        let missing = LocalDownload::create(&dir.0.join("no/f")).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        assert!(LocalDownload::create(&dir.0).is_err());
        assert!(dir.names().is_empty());
    }

    // spec: none
    // A target that cannot be renamed over gets the content all the same.
    #[test]
    fn a_failed_rename_is_a_copy() {
        let dir = Dir::new("copy");
        let path = dir.0.join("f");
        fs::write(&path, b"old and longer").unwrap();
        let download = LocalDownload::create(&path).unwrap();
        write(&download, b"new");
        download.copy_over(download.temp.as_ref().unwrap()).unwrap();
        drop(download);
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(dir.names(), ["f"]);
    }

    #[cfg(unix)]
    mod unix {
        use super::*;
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

        // spec: none
        // `open(path, "wb")`, which fsspec uses, writes through links and
        // keeps the permissions; so does a download.
        #[test]
        fn links_and_permissions_stay() {
            let dir = Dir::new("links");
            let (file, link) = (dir.0.join("f"), dir.0.join("link"));
            fs::write(&file, b"old").unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
            symlink("f", &link).unwrap();
            let download = LocalDownload::create(&link).unwrap();
            assert!(download.temp.is_some());
            write(&download, b"new");
            assert_eq!(fs::read(&file).unwrap(), b"old");
            download.commit().unwrap();
            assert_eq!(fs::read(&file).unwrap(), b"new");
            assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o640);
            assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
            assert_eq!(dir.names(), ["f", "link"]);
        }

        // spec: none
        // A new file gets the permissions that `File::create` gives.
        #[test]
        fn a_new_file_has_the_usual_permissions() {
            let dir = Dir::new("mode");
            let (path, usual) = (dir.0.join("f"), dir.0.join("usual"));
            File::create(&usual).unwrap();
            LocalDownload::create(&path).unwrap().commit().unwrap();
            let mode = |p| fs::metadata(p).unwrap().mode();
            assert_eq!(mode(&path), mode(&usual));
        }

        // spec: none
        // A second hard link and a link to nothing: written in place, and a
        // part is removed.
        #[test]
        fn some_files_are_written_in_place() {
            let dir = Dir::new("in-place");
            let (one, two) = (dir.0.join("one"), dir.0.join("two"));
            fs::write(&one, b"old").unwrap();
            fs::hard_link(&one, &two).unwrap();
            let download = LocalDownload::create(&one).unwrap();
            write(&download, b"new");
            download.commit().unwrap();
            assert_eq!(fs::read(&two).unwrap(), b"new");

            let dangling = dir.0.join("dangling");
            symlink("later", &dangling).unwrap();
            let download = LocalDownload::create(&dangling).unwrap();
            write(&download, b"half");
            drop(download);
            assert_eq!(dir.names(), ["dangling", "one", "two"]);
            let download = LocalDownload::create(&dangling).unwrap();
            write(&download, b"new");
            download.commit().unwrap();
            assert_eq!(fs::read(dir.0.join("later")).unwrap(), b"new");
            assert!(fs::symlink_metadata(&dangling).unwrap().is_symlink());
        }

        // spec: none
        // A device is written to and never removed.
        #[test]
        fn a_device_is_not_replaced() {
            let null = Path::new("/dev/null");
            let download = LocalDownload::create(null).unwrap();
            assert!(download.temp.is_none() && download.unfinished.is_none());
            write(&download, b"x");
            download.commit().unwrap();
            assert!(!fs::metadata(null).unwrap().is_file());
        }

        // spec: none
        // Permissions decide as they do for `File::create`: a read-only file
        // is refused, a writable one in a closed directory is written.
        #[test]
        fn permissions_are_respected() {
            let dir = Dir::new("closed");
            let path = dir.0.join("f");
            fs::write(&path, b"old").unwrap();
            let chmod = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m));
            chmod(&path, 0o444).unwrap();
            if OpenOptions::new().write(true).open(&path).is_ok() {
                eprintln!("skipping permissions_are_respected: root may write everywhere");
                return;
            }
            let refused = LocalDownload::create(&path).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(fs::read(&path).unwrap(), b"old");
            chmod(&path, 0o644).unwrap();
            chmod(&dir.0, 0o555).unwrap();
            let download = LocalDownload::create(&path).unwrap();
            write(&download, b"new");
            download.commit().unwrap();
            chmod(&dir.0, 0o755).unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"new");
        }
    }
}
