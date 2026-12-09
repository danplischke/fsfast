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
