use super::*;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

/// A fresh directory under the system temp dir, removed on drop.
struct TempDir(std::path::PathBuf);

impl TempDir {
    #[allow(clippy::disallowed_methods)] // test scaffolding on the real disk
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "fsfast-localio-{}-{:016x}",
            std::process::id(),
            crate::entropy::u64()
        ));
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }
}

impl Drop for TempDir {
    #[allow(clippy::disallowed_methods)] // test scaffolding on the real disk
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
#[allow(clippy::disallowed_methods)] // cross-checks against std::fs
async fn production_default_is_the_real_disk() {
    let d = TempDir::new();
    let a = d.0.join("sub/dir/a.bin");
    create_dir_all(a.parent().unwrap()).await.unwrap();
    assert!(std::fs::metadata(a.parent().unwrap()).unwrap().is_dir());

    let mut f = create(&a).await.unwrap();
    f.write_all(b"hello world").await.unwrap();
    f.flush().await.unwrap();
    assert_eq!(f.metadata().await.unwrap().len(), 11);
    f.set_len(5).await.unwrap();
    f.sync_all().await.unwrap();
    drop(f);
    assert_eq!(std::fs::read(&a).unwrap(), b"hello");

    let mut f = open(&a).await.unwrap();
    f.seek(io::SeekFrom::Start(1)).await.unwrap();
    let mut s = String::new();
    f.read_to_string(&mut s).await.unwrap();
    assert_eq!(s, "ello");
    // Opened read-only: writing fails like on a tokio file.
    assert!(f.write_all(b"x").await.is_err() || f.flush().await.is_err());

    write(&a, b"replaced").await.unwrap();
    assert_eq!(read(&a).await.unwrap(), b"replaced");
    assert_eq!(read_to_string(&a).await.unwrap(), "replaced");
    assert_eq!(sync::read(&a).unwrap(), b"replaced");
    assert_eq!(sync::read_to_string(&a).unwrap(), "replaced");
    let md = metadata(&a).await.unwrap();
    assert!(md.is_file() && !md.is_dir() && md.len() == 8);
    assert_eq!(
        md.modified(),
        std::fs::metadata(&a).unwrap().modified().ok()
    );
    assert_eq!(sync::metadata(&a).unwrap(), md);
    assert!(metadata(&d.0).await.unwrap().is_dir());

    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    assert_eq!(
        o.open(&a).await.unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    let mut o = OpenOptions::new();
    o.append(true);
    let mut f = o.open(&a).await.unwrap();
    f.write_all(b"!").await.unwrap();
    f.flush().await.unwrap();
    drop(f);
    assert_eq!(std::fs::read(&a).unwrap(), b"replaced!");

    let b = d.0.join("b.bin");
    rename(&a, &b).await.unwrap();
    assert_eq!(
        metadata(&a).await.unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    remove_file(&b).await.unwrap();
    assert_eq!(
        remove_file(&b).await.unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert_eq!(
        open(d.0.join("missing")).await.unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
}

/// ADR-0004 step 3 on the real disk: `O_NOFOLLOW` gives `ELOOP` on a
/// symlink, a creation mode of 0600 sticks, `read_dir` is sorted by name
/// bytes and does not follow links, `symlink_metadata` reports the link,
/// `create_dir_all_mode` sets the mode of what it creates, and the owner
/// of a new file is `current_uid()`.
#[cfg(unix)]
#[tokio::test]
#[allow(clippy::disallowed_methods)] // cross-checks against std::fs
async fn extension_on_the_real_disk() {
    use std::os::unix::fs::PermissionsExt;
    let d = TempDir::new();
    let target = d.0.join("target.txt");
    write(&target, b"secret").await.unwrap();
    let link = d.0.join("link.txt");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let mut o = OpenOptions::new();
    o.read(true).no_follow(true);
    assert!(o.is_no_follow());
    let e = o.open(&link).await.unwrap_err();
    assert_eq!(e.raw_os_error(), Some(libc::ELOOP), "{e}");
    // Without the flag the link is followed; with it a plain file opens.
    assert_eq!(read(&link).await.unwrap(), b"secret");
    o.open(&target).await.unwrap();

    let lmd = symlink_metadata(&link).await.unwrap();
    assert_eq!(lmd.kind(), FileKind::Symlink);
    // Linux reports a symlink's own permission bits as 0o777 (umask
    // does not apply); MemLocalIo models the same. macOS and the BSDs give
    // a link bits of its own, cut by the umask like a file's.
    if cfg!(target_os = "linux") {
        assert_eq!(lmd.unix_mode(), Some(0o777));
    } else {
        assert!(lmd.unix_mode().is_some());
    }
    assert_eq!(metadata(&link).await.unwrap().kind(), FileKind::File);

    // Exclusive creation with a mode (the profile store's temp files).
    let tmp = d.0.join("tmp.bin");
    let mut o = OpenOptions::new();
    o.write(true).create_new(true).no_follow(true).mode(0o600);
    assert_eq!(o.creation_mode(), Some(0o600));
    let f = o.open(&tmp).await.unwrap();
    let md = f.metadata().await.unwrap();
    assert_eq!(md.unix_mode(), Some(0o600));
    assert_eq!(md.unix_uid(), current_uid());
    assert_eq!(
        std::fs::metadata(&tmp).unwrap().permissions().mode() & 0o7777,
        0o600
    );
    // create_new refuses an existing symlink, even with no_follow.
    assert_eq!(
        o.open(&link).await.unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );

    let sub = d.0.join("a/b/c");
    create_dir_all_mode(&sub, 0o700).await.unwrap();
    for p in [d.0.join("a"), d.0.join("a/b"), sub.clone()] {
        assert_eq!(metadata(&p).await.unwrap().unix_mode(), Some(0o700));
    }
    create_dir_all_mode(&sub, 0o755).await.unwrap(); // existing: no error

    for name in ["zeta", "Alpha", "beta", "_u", "b"] {
        write(d.0.join(name), b"").await.unwrap();
    }
    let names: Vec<String> = read_dir(&d.0)
        .await
        .unwrap()
        .iter()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        [
            "Alpha",
            "_u",
            "a",
            "b",
            "beta",
            "link.txt",
            "target.txt",
            "tmp.bin",
            "zeta"
        ]
    );
    let kinds: Vec<FileKind> = read_dir(&d.0)
        .await
        .unwrap()
        .iter()
        .filter(|e| e.file_name() == "a" || e.file_name() == "link.txt")
        .map(|e| e.kind())
        .collect();
    assert_eq!(kinds, [FileKind::Dir, FileKind::Symlink]);
    assert_eq!(
        read_dir(&target).await.unwrap_err().kind(),
        io::ErrorKind::NotADirectory
    );
    assert_eq!(
        current_uid(),
        Some(std::os::unix::fs::MetadataExt::uid(
            &std::fs::metadata(&tmp).unwrap()
        ))
    );
}

#[cfg(feature = "sim")]
mod sim {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::fs::{Capabilities, FileSystem, ReadHandle, ReadOptions, WriteHandle, WriteOptions};
    use crate::{Bytes, Error, FileInfo, Result};

    fn installed() -> (MemLocalIo, crate::sim::HookGuard) {
        let io = MemLocalIo::new();
        let g = install(Arc::new(io.clone()));
        (io, g)
    }

    #[tokio::test]
    async fn installed_backing_replaces_the_disk() {
        let (io, g) = installed();
        // A path that does not exist on the real disk.
        let p = std::path::Path::new("/fsfast-sim-only/x/a.txt");
        assert_eq!(
            create(p).await.unwrap_err().kind(),
            io::ErrorKind::NotFound,
            "parent must exist"
        );
        create_dir_all(p.parent().unwrap()).await.unwrap();
        let mut f = create(p).await.unwrap();
        f.write_all(b"abcdef").await.unwrap();
        f.flush().await.unwrap();
        assert_eq!(io.file(p).unwrap(), b"abcdef");
        assert_eq!(read(p).await.unwrap(), b"abcdef");
        assert_eq!(sync::read_to_string(p).unwrap(), "abcdef");
        assert_eq!(metadata(p).await.unwrap().len(), 6);
        assert!(sync::metadata("/fsfast-sim-only").unwrap().is_dir());
        assert_eq!(
            io.paths(),
            vec![
                "/fsfast-sim-only/",
                "/fsfast-sim-only/x/",
                p.to_str().unwrap()
            ]
        );

        // Shared contents between handles, seek, set_len.
        let mut r = open(p).await.unwrap();
        f.seek(io::SeekFrom::Start(2)).await.unwrap();
        f.write_all(b"ZZ").await.unwrap();
        let mut s = String::new();
        r.read_to_string(&mut s).await.unwrap();
        assert_eq!(s, "abZZef");
        f.set_len(3).await.unwrap();
        assert_eq!(r.metadata().await.unwrap().len(), 3);
        assert!(r.write_all(b"no").await.is_err());

        // Errors follow std conventions.
        let mut o = OpenOptions::new();
        o.write(true).create_new(true);
        assert_eq!(
            o.open(p).await.unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            open("/fsfast-sim-only").await.unwrap_err().kind(),
            io::ErrorKind::IsADirectory
        );
        assert_eq!(
            remove_file("/fsfast-sim-only/x").await.unwrap_err().kind(),
            io::ErrorKind::IsADirectory
        );
        assert_eq!(
            create_dir_all(p.join("below-a-file"))
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotADirectory
        );

        // Rename (directory with contents) and remove.
        rename("/fsfast-sim-only/x", "/fsfast-sim-only/y")
            .await
            .unwrap();
        assert_eq!(read("/fsfast-sim-only/y/a.txt").await.unwrap(), b"abZ");
        remove_file("/fsfast-sim-only/y/a.txt").await.unwrap();
        // An open handle keeps the unlinked data.
        f.seek(io::SeekFrom::Start(0)).await.unwrap();
        let mut v = Vec::new();
        r.seek(io::SeekFrom::Start(0)).await.unwrap();
        r.read_to_end(&mut v).await.unwrap();
        assert_eq!(v, b"abZ");
        assert_eq!(
            metadata("/fsfast-sim-only/y/a.txt")
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        drop(g);
        // Uninstalled: the real disk, where the path does not exist.
        assert_eq!(
            metadata("/fsfast-sim-only").await.unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[tokio::test]
    async fn faults_short_io_and_yield_points() {
        let (io, _g) = installed();
        io.insert_file("/d/f", vec![7u8; 100]);
        // Short reads: read_exact still works through the loop.
        io.set_max_io(Some(3));
        let mut f = open("/d/f").await.unwrap();
        let mut buf = [0u8; 10];
        assert_eq!(f.read(&mut buf).await.unwrap(), 3);
        f.read_exact(&mut buf).await.unwrap();
        io.set_max_io(None);

        // Faults: fail writes to one path, with no effect.
        io.set_fault(Some(|op: &LocalOp<'_>| {
            (op.kind == LocalOpKind::Write && op.path.ends_with("g"))
                .then(|| io::Error::other("injected"))
        }));
        let mut g = create("/d/g").await.unwrap();
        assert_eq!(g.write(b"x").await.unwrap_err().to_string(), "injected");
        assert_eq!(io.file("/d/g").unwrap(), b"");
        io.set_fault(None::<fn(&LocalOp<'_>) -> Option<io::Error>>);
        g.write_all(b"ok").await.unwrap();

        // Yield points: each operation is Pending once, so it can be
        // cancelled before it acts.
        io.set_yields(true);
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        {
            let mut fut = std::pin::pin!(remove_file("/d/g"));
            assert!(fut.as_mut().poll(&mut cx).is_pending());
        } // dropped: cancelled
        assert!(io.file("/d/g").is_some());
        let before = io.op_count();
        remove_file("/d/g").await.unwrap();
        assert!(io.file("/d/g").is_none());
        assert_eq!(io.op_count(), before + 1);
        // Poll-level operations yield too.
        let mut f = open("/d/f").await.unwrap();
        let mut b = [0u8; 4];
        let mut rd = std::pin::pin!(f.read(&mut b));
        assert!(rd.as_mut().poll(&mut cx).is_pending());
        assert!(matches!(
            rd.as_mut().poll(&mut cx),
            std::task::Poll::Ready(Ok(4))
        ));
    }

    /// ADR-0004 step 3 on `MemLocalIo`: everything the real-disk test
    /// checks, plus planted symlinks, foreign owners, group-writable
    /// files, the new op kinds in the fault hook and the uid seam.
    #[tokio::test]
    async fn extension_on_mem_local_io() {
        let (io, _g) = installed();
        assert_eq!(current_uid(), None);
        io.set_current_uid(Some(1000));
        assert_eq!(current_uid(), Some(1000));

        create_dir_all_mode("/store/frag", 0o700).await.unwrap();
        for p in ["/store", "/store/frag"] {
            let md = metadata(p).await.unwrap();
            assert_eq!((md.unix_uid(), md.unix_mode()), (Some(1000), Some(0o700)));
        }
        // The umask applies to creation modes.
        create_dir_all("/plain").await.unwrap();
        assert_eq!(metadata("/plain").await.unwrap().unix_mode(), Some(0o755));

        let mut o = OpenOptions::new();
        o.write(true).create_new(true).no_follow(true).mode(0o600);
        let f = o.open("/store/frag/a.tmp").await.unwrap();
        let md = f.metadata().await.unwrap();
        assert_eq!((md.unix_uid(), md.unix_mode()), (Some(1000), Some(0o600)));
        drop(f);
        write("/store/frag/plain", b"x").await.unwrap();
        assert_eq!(
            metadata("/store/frag/plain").await.unwrap().unix_mode(),
            Some(0o644)
        );

        // Planted symlink: no_follow refuses it with ELOOP; a plain open
        // and metadata follow it; symlink_metadata and read_dir do not.
        io.insert_file("/elsewhere/secret", b"s3cr3t".to_vec());
        io.insert_symlink("/store/frag/b", "/elsewhere/secret");
        let mut r = OpenOptions::new();
        r.read(true).no_follow(true);
        let e = r.open("/store/frag/b").await.unwrap_err();
        #[cfg(unix)]
        assert_eq!(e.raw_os_error(), Some(libc::ELOOP));
        let _ = e;
        assert_eq!(read("/store/frag/b").await.unwrap(), b"s3cr3t");
        assert_eq!(sync::read("/store/frag/b").unwrap(), b"s3cr3t");
        assert_eq!(
            metadata("/store/frag/b").await.unwrap().kind(),
            FileKind::File
        );
        assert_eq!(
            symlink_metadata("/store/frag/b").await.unwrap().kind(),
            FileKind::Symlink
        );
        // A symlink's own bits are 0o777, as on Linux (no umask).
        assert_eq!(
            symlink_metadata("/store/frag/b").await.unwrap().unix_mode(),
            Some(0o777)
        );
        // create_new refuses an existing (even dangling) symlink.
        io.insert_symlink("/store/frag/dangling", "nowhere");
        assert_eq!(
            o.open("/store/frag/dangling").await.unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        // A relative target resolves against the link's directory; a
        // plain create through a dangling link creates the target.
        let mut c = OpenOptions::new();
        c.write(true).create(true);
        c.open("/store/frag/dangling").await.unwrap();
        assert!(io.file("/store/frag/nowhere").is_some());
        // Loops end in ELOOP.
        io.insert_symlink("/loop1", "/loop2");
        io.insert_symlink("/loop2", "/loop1");
        #[cfg(unix)]
        assert_eq!(
            metadata("/loop1").await.unwrap_err().raw_os_error(),
            Some(libc::ELOOP)
        );
        // Symlinked parents are not modelled: an explicit error.
        io.insert_symlink("/linkdir", "/store");
        assert_eq!(
            metadata("/linkdir/frag").await.unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        // ... but a final symlink to a directory lists the directory.
        assert_eq!(read_dir("/linkdir").await.unwrap().len(), 1);

        // Foreign owner, group-writable: what A3's trust check reads with
        // fstat after a no_follow open.
        io.insert_file("/store/frag/c", b"c".to_vec());
        assert!(io.set_owner("/store/frag/c", 0));
        assert!(io.set_mode("/store/frag/c", 0o664));
        assert!(!io.set_owner("/store/frag/missing", 0));
        let f = r.open("/store/frag/c").await.unwrap();
        let md = f.metadata().await.unwrap();
        assert_eq!((md.unix_uid(), md.unix_mode()), (Some(0), Some(0o664)));
        // An open handle sees later ownership changes (fstat).
        io.set_owner("/store/frag/c", 1000);
        assert_eq!(f.metadata().await.unwrap().unix_uid(), Some(1000));

        // read_dir: sorted by name bytes, kinds without following links.
        io.insert_file("/store/frag/B", b"".to_vec());
        let entries = read_dir("/store/frag").await.unwrap();
        let listed: Vec<(String, FileKind)> = entries
            .iter()
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.kind()))
            .collect();
        assert_eq!(
            listed,
            [
                ("B".into(), FileKind::File),
                ("a.tmp".into(), FileKind::File),
                ("b".into(), FileKind::Symlink),
                ("c".into(), FileKind::File),
                ("dangling".into(), FileKind::Symlink),
                ("nowhere".into(), FileKind::File),
                ("plain".into(), FileKind::File),
            ]
        );
        let root: Vec<String> = read_dir("/")
            .await
            .unwrap()
            .iter()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            root,
            ["elsewhere", "linkdir", "loop1", "loop2", "plain", "store"]
        );
        assert_eq!(
            read_dir("/store/frag/c").await.unwrap_err().kind(),
            io::ErrorKind::NotADirectory
        );
        assert_eq!(
            read_dir("/nope").await.unwrap_err().kind(),
            io::ErrorKind::NotFound
        );

        // remove_file on a link removes the link, never the target.
        remove_file("/store/frag/b").await.unwrap();
        assert_eq!(io.file("/elsewhere/secret").unwrap(), b"s3cr3t");

        // The new operations reach the fault hook with their own kinds.
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let s2 = seen.clone();
        io.set_fault(Some(move |op: &LocalOp<'_>| {
            s2.lock().unwrap().push(op.kind);
            matches!(
                op.kind,
                LocalOpKind::ReadDir | LocalOpKind::SymlinkMetadata | LocalOpKind::CreateDirMode
            )
            .then(|| io::Error::other("injected"))
        }));
        assert!(read_dir("/store").await.is_err());
        assert!(symlink_metadata("/store").await.is_err());
        assert!(create_dir_all_mode("/new", 0o700).await.is_err());
        assert!(metadata("/new").await.is_err(), "a failed op has no effect");
        assert_eq!(
            *seen.lock().unwrap(),
            [
                LocalOpKind::ReadDir,
                LocalOpKind::SymlinkMetadata,
                LocalOpKind::CreateDirMode,
                LocalOpKind::Metadata
            ]
        );
        io.set_fault(None::<fn(&LocalOp<'_>) -> Option<io::Error>>);
        // And they are cancellation points.
        io.set_yields(true);
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        {
            let mut fut = std::pin::pin!(create_dir_all_mode("/new", 0o700));
            assert!(fut.as_mut().poll(&mut cx).is_pending());
        }
        assert!(io.paths().iter().all(|p| !p.starts_with("/new")));
    }

    /// The defaulted `LocalIo` methods: an implementer that predates
    /// ADR-0004 keeps compiling and gets conservative behaviour.
    #[tokio::test]
    async fn defaulted_methods_for_old_implementers() {
        #[derive(Debug)]
        struct Old(MemLocalIo);
        #[crate::async_trait]
        impl LocalIo for Old {
            async fn open(
                &self,
                path: &std::path::Path,
                opts: &OpenOptions,
            ) -> io::Result<Box<dyn LocalFile>> {
                self.0.open(path, opts).await
            }
            async fn metadata(&self, path: &std::path::Path) -> io::Result<Metadata> {
                self.0.metadata(path).await
            }
            async fn remove_file(&self, path: &std::path::Path) -> io::Result<()> {
                self.0.remove_file(path).await
            }
            async fn rename(&self, a: &std::path::Path, b: &std::path::Path) -> io::Result<()> {
                self.0.rename(a, b).await
            }
            async fn create_dir_all(&self, path: &std::path::Path) -> io::Result<()> {
                self.0.create_dir_all(path).await
            }
            fn read_sync(&self, path: &std::path::Path) -> io::Result<Vec<u8>> {
                self.0.read_sync(path)
            }
            fn metadata_sync(&self, path: &std::path::Path) -> io::Result<Metadata> {
                self.0.metadata_sync(path)
            }
        }
        let mem = MemLocalIo::new();
        mem.set_current_uid(Some(5));
        let _g = install(Arc::new(Old(mem.clone())));
        assert_eq!(
            read_dir("/").await.unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        assert_eq!(current_uid(), None);
        create_dir_all_mode("/x/y", 0o700).await.unwrap();
        assert_eq!(
            symlink_metadata("/x/y").await.unwrap().kind(),
            FileKind::Dir
        );
        assert_eq!(metadata("/x/y").await.unwrap().unix_mode(), Some(0o755));
    }

    /// Minimal in-memory remote side: one file, enough to drive the default
    /// `put_file`/`get_file` of the `FileSystem` trait.
    #[derive(Debug, Default)]
    struct OneFile {
        data: std::sync::Mutex<Option<Vec<u8>>>,
        aborts: AtomicUsize,
    }

    #[derive(Debug)]
    struct Reader(FileInfo, Bytes);

    #[crate::async_trait]
    impl ReadHandle for Reader {
        fn info(&self) -> &FileInfo {
            &self.0
        }
        fn io_hints(&self) -> crate::IoHints {
            crate::IoHints {
                request_size: 4,
                max_concurrency: 3,
                ..crate::IoHints::default()
            }
        }
        async fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
            let o = offset as usize;
            Ok(self.1.slice(o..(o + len).min(self.1.len())))
        }
    }

    #[derive(Debug)]
    struct Writer<'a>(&'a OneFile, Vec<u8>);

    #[crate::async_trait]
    impl WriteHandle for Writer<'static> {
        async fn write(&mut self, data: Bytes) -> Result<()> {
            self.1.extend_from_slice(&data);
            Ok(())
        }
        async fn close(&mut self) -> Result<()> {
            *self.0.data.lock().unwrap() = Some(std::mem::take(&mut self.1));
            Ok(())
        }
        async fn abort(&mut self) -> Result<()> {
            self.0.aborts.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn bytes_written(&self) -> u64 {
            self.1.len() as u64
        }
    }

    #[crate::async_trait]
    impl FileSystem for &'static OneFile {
        fn protocols(&self) -> &'static [&'static str] {
            &["onefile"]
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        async fn info(&self, path: &str) -> Result<FileInfo> {
            Err(Error::not_found(path))
        }
        async fn ls(&self, path: &str) -> Result<Vec<FileInfo>> {
            Err(Error::not_found(path))
        }
        async fn open_read(&self, path: &str, _: &ReadOptions) -> Result<Arc<dyn ReadHandle>> {
            let d = self.data.lock().unwrap().clone();
            let d = d.ok_or_else(|| Error::not_found(path))?;
            Ok(Arc::new(Reader(
                FileInfo::file(path, d.len() as u64),
                Bytes::from(d),
            )))
        }
        async fn open_write(&self, _: &str, _: &WriteOptions) -> Result<Box<dyn WriteHandle>> {
            Ok(Box::new(Writer(self, Vec::new())))
        }
        async fn rm_file(&self, _: &str) -> Result<()> {
            Ok(())
        }
        async fn mkdir(&self, _: &str, _: bool) -> Result<()> {
            Ok(())
        }
        async fn rmdir(&self, _: &str) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn core_put_file_and_get_file_use_localio() {
        let (io, _g) = installed();
        let remote: &'static OneFile = Box::leak(Box::default());
        let payload: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        io.insert_file("/local/src.bin", payload.clone());

        remote
            .put_file(
                std::path::Path::new("/local/src.bin"),
                "r",
                &WriteOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(remote.data.lock().unwrap().as_deref(), Some(&payload[..]));

        remote
            .get_file("r", std::path::Path::new("/local/dst.bin"))
            .await
            .unwrap();
        assert_eq!(io.file("/local/dst.bin").unwrap(), payload);

        // A failing local write removes the partial file (through localio).
        io.set_fault(Some(|op: &LocalOp<'_>| {
            (op.kind == LocalOpKind::Write).then(|| io::Error::other("disk full"))
        }));
        let e = remote
            .get_file("r", std::path::Path::new("/local/dst2.bin"))
            .await
            .unwrap_err();
        assert!(e.to_string().contains("disk full"), "{e}");
        assert!(io.file("/local/dst2.bin").is_none());

        // A failing local read aborts the upload.
        io.set_fault(Some(|op: &LocalOp<'_>| {
            (op.kind == LocalOpKind::Read).then(|| io::Error::other("bad sector"))
        }));
        let e = remote
            .put_file(
                std::path::Path::new("/local/src.bin"),
                "r",
                &WriteOptions::default(),
            )
            .await
            .unwrap_err();
        assert!(e.to_string().contains("bad sector"), "{e}");
        assert_eq!(remote.aborts.load(Ordering::SeqCst), 1);
        // Missing local source: NotFound, as from the real disk.
        io.set_fault(None::<fn(&LocalOp<'_>) -> Option<io::Error>>);
        let e = remote
            .put_file(
                std::path::Path::new("/local/nope"),
                "r",
                &WriteOptions::default(),
            )
            .await
            .unwrap_err();
        assert_eq!(e.kind(), crate::ErrorKind::NotFound);
    }
}
