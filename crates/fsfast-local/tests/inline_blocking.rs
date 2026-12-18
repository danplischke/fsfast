//! The local backend driven the way the Python bindings drive synchronous
//! calls: polled on a plain (non-worker) thread that allows inline blocking
//! (`fsfast_core::blocking::allow_inline`). Short operations must then
//! complete in their first poll, on the calling thread, and everything else
//! (fan-out, large transfers) must still work through the blocking pool.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use bytes::Bytes;
use fsfast_core::blocking::allow_inline;
use fsfast_core::{ByteRange, FileSystem, FindOptions, WriteOptions};
use fsfast_local::LocalFileSystem;
use fsfast_testkit::{SuiteConfig, assert_suite, check_names};

struct Unpark(std::thread::Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// A minimal sync executor like the bindings' one: polls on this thread with
/// inline blocking allowed, parks between wake-ups.
fn block_on_inline<F: Future>(rt: &tokio::runtime::Runtime, fut: F) -> F::Output {
    let _ctx = rt.enter();
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut fut = pin!(fut);
    loop {
        if let Poll::Ready(v) = allow_inline(true, || fut.as_mut().poll(&mut cx)) {
            return v;
        }
        std::thread::park_timeout(Duration::from_millis(50));
    }
}

/// Poll `fut` once with inline blocking allowed and a no-op waker.
fn first_poll<F: Future>(rt: &tokio::runtime::Runtime, fut: F) -> Poll<F::Output> {
    let _ctx = rt.enter();
    let mut cx = Context::from_waker(Waker::noop());
    let mut fut = pin!(fut);
    allow_inline(true, || fut.as_mut().poll(&mut cx))
}

/// A runtime whose blocking pool has a single thread, so that a test can
/// occupy it ([`occupy_pool`]): work sent to the pool then cannot finish,
/// while inline work still can.
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap()
}

/// Occupy the pool's only thread until the returned guard is dropped.
fn occupy_pool(rt: &tokio::runtime::Runtime) -> impl Drop {
    struct Release(Option<std::sync::mpsc::Sender<()>>);
    impl Drop for Release {
        fn drop(&mut self) {
            let _ = self.0.take().unwrap().send(());
        }
    }
    let (busy_tx, busy_rx) = std::sync::mpsc::channel::<()>();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    rt.spawn_blocking(move || {
        busy_tx.send(()).unwrap();
        let _ = rx.recv();
    });
    busy_rx.recv().unwrap();
    Release(Some(tx))
}

fn root_of(dir: &tempfile::TempDir) -> String {
    let p = dir.path().to_str().expect("UTF-8 temp dir").to_owned();
    fsfast_local::strip_protocol(&p).into_owned()
}

#[test]
fn local_passes_the_suite_under_an_inline_executor() {
    let rt = runtime();
    let dir = tempfile::tempdir().unwrap();
    let root = root_of(&dir);
    let fs = LocalFileSystem::new();
    let cfg = SuiteConfig::default().large_file_bytes(12 << 20);
    let report = block_on_inline(&rt, assert_suite(Arc::new(fs), &root, cfg));
    assert_eq!(report.skipped().count(), 0, "{report}");
    assert_eq!(report.passed().count(), check_names().len());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn short_operations_complete_inline_in_the_first_poll() {
    let rt = runtime();
    let dir = tempfile::tempdir().unwrap();
    let root = root_of(&dir);
    let fs = LocalFileSystem::new();
    let f = format!("{root}/a.bin");
    let d = format!("{root}/sub");
    let wo = WriteOptions::default();
    // Nothing could complete through the pool: Ready means inline.
    let _busy = occupy_pool(&rt);

    let ready = |p: Poll<fsfast_core::Result<()>>, what: &str| match p {
        Poll::Ready(r) => r.unwrap_or_else(|e| panic!("{what}: {e}")),
        Poll::Pending => panic!("{what} did not complete inline"),
    };
    ready(
        first_poll(&rt, fs.pipe_file(&f, Bytes::from_static(b"hello"), &wo)),
        "pipe_file",
    );
    match first_poll(&rt, fs.info(&f)) {
        Poll::Ready(Ok(i)) => assert_eq!(i.size, 5),
        other => panic!("info: {other:?}"),
    }
    match first_poll(&rt, fs.cat_file(&f, ByteRange::Full)) {
        Poll::Ready(Ok(b)) => assert_eq!(&b[..], b"hello"),
        other => panic!("cat_file: {other:?}"),
    }
    match first_poll(&rt, fs.exists(&f)) {
        Poll::Ready(Ok(true)) => {}
        other => panic!("exists: {other:?}"),
    }
    ready(first_poll(&rt, fs.mkdir(&d, false)), "mkdir");
    match first_poll(&rt, fs.ls(&root)) {
        Poll::Ready(Ok(v)) => assert_eq!(v.len(), 2),
        other => panic!("ls: {other:?}"),
    }
    ready(first_poll(&rt, fs.rmdir(&d)), "rmdir");
    ready(first_poll(&rt, fs.touch(&f, false)), "touch");
    ready(first_poll(&rt, fs.rm_file(&f)), "rm_file");
    // Errors come back inline too.
    match first_poll(&rt, fs.info(&f)) {
        Poll::Ready(Err(e)) => assert_eq!(e.kind(), fsfast_core::ErrorKind::NotFound),
        other => panic!("info of a missing file: {other:?}"),
    }
}

#[test]
fn long_or_parallel_work_still_uses_the_pool() {
    let rt = runtime();
    let dir = tempfile::tempdir().unwrap();
    let root = root_of(&dir);
    let fs = LocalFileSystem::new();
    let wo = WriteOptions::default();

    // A payload above the inline limit is written on the pool.
    let big = Bytes::from(vec![7u8; 5 << 20]);
    let f = format!("{root}/big.bin");
    let g = format!("{root}/copy.bin");
    std::fs::write(dir.path().join("big.bin"), b"seed").unwrap();
    {
        // While the pool is busy, work sent to it stays pending (the
        // first polls below queue it; it runs once the pool is released).
        let _busy = occupy_pool(&rt);
        assert!(first_poll(&rt, fs.pipe_file(&f, big.clone(), &wo)).is_pending());
        // Copies of unknown size run on the pool.
        assert!(first_poll(&rt, fs.cp_file(&f, &g)).is_pending());
    }
    block_on_inline(&rt, fs.pipe_file(&f, big.clone(), &wo)).unwrap();
    block_on_inline(&rt, fs.cp_file(&f, &g)).unwrap();
    assert_eq!(std::fs::read(dir.path().join("copy.bin")).unwrap(), big);
    // A large cat_file opens inline, then reads its pieces in parallel.
    let big_read = Bytes::from(vec![9u8; 20 << 20]);
    block_on_inline(&rt, fs.pipe_file(&f, big_read.clone(), &wo)).unwrap();
    let got = block_on_inline(&rt, fs.cat_file(&f, ByteRange::Full)).unwrap();
    assert_eq!(got, big_read);

    // find lists sub-directories on the pool, in parallel.
    for i in 0..5 {
        std::fs::create_dir_all(dir.path().join(format!("d{i}/e"))).unwrap();
        std::fs::write(dir.path().join(format!("d{i}/e/f")), b"x").unwrap();
    }
    let opts = FindOptions {
        maxdepth: None,
        withdirs: false,
    };
    let found = block_on_inline(&rt, fs.find(&root, &opts)).unwrap();
    assert_eq!(found.len(), 2 + 5);
    // Several rm_files batches run on the pool; one batch runs inline.
    let make = |prefix: &str, n: usize| -> Vec<String> {
        (0..n)
            .map(|i| {
                let p = format!("{root}/{prefix}{i}");
                std::fs::write(&p, b"").unwrap();
                p
            })
            .collect()
    };
    {
        // (The pending first poll queues its batches on the pool; they
        // finish in the background once it is released.)
        let p = make("p", 100);
        let _busy = occupy_pool(&rt);
        assert!(first_poll(&rt, fs.rm_files(&p)).is_pending());
    }
    let r = block_on_inline(&rt, fs.rm_files(&make("m", 100)));
    assert!(r.iter().all(|r| r.is_ok()), "{r:?}");
    let s = make("s", 30);
    let _busy = occupy_pool(&rt);
    match first_poll(&rt, fs.rm_files(&s)) {
        Poll::Ready(v) => assert!(v.iter().all(|r| r.is_ok()), "{v:?}"),
        Poll::Pending => panic!("a single rm_files batch did not run inline"),
    }
}

/// Opening a named pipe waits for the other end, possibly forever: inline,
/// the caller could no longer see Ctrl-C. Such opens must go to the pool
/// (the first poll stays pending) and still work once the other end shows
/// up.
#[cfg(unix)]
#[test]
fn opening_a_named_pipe_is_never_inline() {
    use std::io::{Read, Write};
    let rt = runtime();
    let dir = tempfile::tempdir().unwrap();
    let root = root_of(&dir);
    let fs = Arc::new(LocalFileSystem::new());
    let fifo = dir.path().join("fifo");
    let st = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("mkfifo");
    assert!(st.success());
    let path = format!("{root}/fifo");

    // cat_file: the pool opens it once a writer appears. (It reads the
    // size `fstat` reports, 0 for a pipe; only the open matters here.)
    let mut cat = Box::pin(fs.cat_file(&path, ByteRange::Full));
    assert!(first_poll(&rt, cat.as_mut()).is_pending());
    let writer = {
        let fifo = fifo.clone();
        std::thread::spawn(move || {
            let mut w = std::fs::OpenOptions::new().write(true).open(fifo).unwrap();
            let _ = w.write_all(b"through the pipe"); // EPIPE once the reader closes
        })
    };
    block_on_inline(&rt, cat).unwrap();
    writer.join().unwrap();

    // pipe_file / touch / open_write / open_read: pending too (each would
    // block in open until a peer appears).
    let wo = WriteOptions::default();
    let mut pipe = Box::pin(fs.pipe_file(&path, Bytes::from_static(b"x"), &wo));
    assert!(first_poll(&rt, pipe.as_mut()).is_pending());
    let reader = {
        let fifo = fifo.clone();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            std::fs::File::open(fifo)
                .unwrap()
                .read_to_end(&mut buf)
                .unwrap();
            buf
        })
    };
    block_on_inline(&rt, pipe).unwrap();
    assert_eq!(reader.join().unwrap(), b"x");
    // (touch without truncate does not open the pipe and would finish on
    // the pool at once: keep the pool busy so that Ready could only mean
    // inline.)
    let busy = occupy_pool(&rt);
    let mut touch = Box::pin(fs.touch(&path, false));
    assert!(first_poll(&rt, touch.as_mut()).is_pending());
    drop(busy);
    block_on_inline(&rt, touch).unwrap();
    let ro = fsfast_core::ReadOptions::default();
    let mut open = Box::pin(fs.open_read(&path, &ro));
    assert!(first_poll(&rt, open.as_mut()).is_pending());
    // A writer that keeps its end open until the reader is open.
    let writer = {
        let fifo = fifo.clone();
        std::thread::spawn(move || {
            let w = std::fs::OpenOptions::new().write(true).open(fifo).unwrap();
            std::thread::sleep(Duration::from_millis(100));
            drop(w);
        })
    };
    let handle = block_on_inline(&rt, open).unwrap();
    writer.join().unwrap();
    drop(handle);
}

/// `read_at_into` returns what `read_at` returns: small reads (one inline
/// `pread` into the destination, done in the first poll), reads at and past
/// the end, large reads through the pool, and from a runtime worker.
// spec: none
// The read contract of fsfast-core (`ReadHandle::read_at_into`).
#[test]
fn read_at_into_is_an_inline_pread_for_small_reads() {
    let rt = runtime();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f.bin");
    let data: Vec<u8> = (0..(3u32 << 20) + 11).map(|i| (i * 13) as u8).collect();
    std::fs::write(&path, &data).unwrap();
    let fs = LocalFileSystem::new();
    let p = path.to_str().unwrap();
    let h = block_on_inline(&rt, fs.open_read(p, &fsfast_core::ReadOptions::default())).unwrap();
    let n = data.len();

    // Small: complete in the first poll, on this thread.
    let mut dst = vec![0xEEu8; 4096];
    let dispatched = fsfast_core::blocking::pool_dispatches();
    match first_poll(&rt, h.read_at_into(1000, &mut dst)) {
        Poll::Ready(r) => assert_eq!(r.unwrap(), 4096),
        Poll::Pending => panic!("a small read_at_into must complete inline"),
    }
    fsfast_testkit::ledger::gate(
        "local.read_at_into.small.pool_dispatches",
        fsfast_core::blocking::pool_dispatches().wrapping_sub(dispatched),
    );
    assert_eq!(&dst[..], &data[1000..5096]);

    for (off, len) in [
        (0usize, 10usize),
        (n - 3, 100),
        (n, 10),
        (n + 5, 10),
        (7, 0),
        (5, n),
        (0, n + 77),
    ] {
        let want = block_on_inline(&rt, h.read_at(off as u64, len)).unwrap();
        let mut dst = vec![0xEEu8; len];
        let got = block_on_inline(&rt, h.read_at_into(off as u64, &mut dst)).unwrap();
        assert_eq!(got, want.len(), "offset {off} len {len}");
        assert_eq!(&dst[..got], &want[..], "offset {off} len {len}");
        assert!(
            dst[got..].iter().all(|b| *b == 0xEE),
            "offset {off} len {len}"
        );
        // On a runtime worker (inline blocking not allowed): the same bytes.
        let h2 = h.clone();
        let (got2, dst2) = rt.block_on(async move {
            tokio::spawn(async move {
                let mut dst = vec![0xEEu8; len];
                let got = h2.read_at_into(off as u64, &mut dst).await.unwrap();
                (got, dst)
            })
            .await
            .unwrap()
        });
        assert_eq!(
            (got2, &dst2[..got2]),
            (got, &dst[..got]),
            "offset {off} len {len}"
        );
    }
}
