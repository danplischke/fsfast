//! No socket is left open (plan, exit criterion 10): after `close()`, after a
//! dropped read, after a cancelled upload and after the last handle of a
//! parked stream is dropped.
//!
//! The fake server counts its open control connections on every system. Data
//! connections are seen in the sockets of this process, which holds both ends
//! of every connection: that census needs `/proc`, so it runs on Linux only.
//! The tests take turns, because they count the same process's sockets.

// The helpers are test code as well; clippy.toml only covers the tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use common::{Behaviour, Fake, Fault, pattern};
use fsfast_core::{FileSystem, Options, ReadHandle, ReadOptions, Value, WriteMode, WriteOptions};
use fsfast_ftp::FtpFileSystem;

/// Larger than what the sockets between the two ends can hold, so that a
/// download that is not read stays open.
const LARGE: usize = 8 << 20;

/// For what has to happen at once. A parked stream that nobody ends is ended
/// after a second anyway, which must not pass for this.
const AT_ONCE: Duration = Duration::from_millis(700);

/// For an upload whose server first has to read what was already sent.
/// Shorter than the client's `timeout`, which would close a socket too.
const DRAINED: Duration = Duration::from_secs(5);

fn alone<F: Future<Output = ()>>(test: impl FnOnce() -> F) {
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(test());
}

/// The open sockets of this process; `None` where they cannot be counted.
fn sockets() -> Option<usize> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let open = std::fs::read_dir("/proc/self/fd").unwrap();
    let is_socket = |entry: std::io::Result<std::fs::DirEntry>| {
        std::fs::read_link(entry.ok()?.path())
            .ok()?
            .to_str()?
            .starts_with("socket:")
            .then_some(())
    };
    Some(open.filter_map(is_socket).count())
}

/// A server, a filesystem and the sockets there were before both.
struct Setup {
    fake: Fake,
    fs: FtpFileSystem,
    before: Option<usize>,
}

impl Setup {
    async fn new(behaviour: Behaviour) -> Setup {
        let before = sockets();
        let fake = Fake::start(behaviour.file("/f", pattern(7, LARGE))).await;
        let options: Options = BTreeMap::from([
            ("host".to_owned(), Value::from("127.0.0.1")),
            ("port".to_owned(), Value::Int(fake.address.port().into())),
            ("username".to_owned(), Value::from("user")),
            ("password".to_owned(), Value::from(common::password())),
            ("timeout".to_owned(), Value::Float(30.0)),
        ]);
        let fs = FtpFileSystem::from_options(options).unwrap();
        Setup { fake, fs, before }
    }

    /// The sockets that are not the listener or an end of one of the
    /// `control` connections.
    fn others(&self, control: usize) -> Option<usize> {
        let open = sockets()?;
        Some(open.saturating_sub(self.before? + 1 + 2 * control))
    }

    /// Wait until no data connection is open.
    async fn no_data_connection(&self, after: &str, within: Duration) {
        let settled = async {
            while self.others(self.fake.sessions()).is_some_and(|n| n > 0) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let done = tokio::time::timeout(within, settled).await;
        assert!(
            done.is_ok(),
            "after {after}: {:?} data sockets are open",
            self.others(self.fake.sessions())
        );
    }

    /// `close()` leaves no connection of any kind.
    async fn closes_everything(&self, within: Duration) {
        self.fs.close().await.unwrap();
        self.nothing_open(within).await;
    }

    async fn nothing_open(&self, within: Duration) {
        let settled = async {
            while self.fake.sessions() > 0 || self.others(0).is_some_and(|n| n > 0) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let done = tokio::time::timeout(within, settled).await;
        assert!(
            done.is_ok(),
            "after close(): {} control connections, {:?} other sockets",
            self.fake.sessions(),
            self.others(0)
        );
    }

    /// A handle that has read the start of the file and whose stream stays
    /// open for what follows.
    async fn parked(&self) -> Arc<dyn ReadHandle> {
        let reader = self.fs.open_read("/f", &ReadOptions::default()).await;
        let reader = reader.unwrap();
        assert_eq!(reader.read_at(0, 4096).await.unwrap().len(), 4096);
        // What the census is for: it sees the stream, its two ends and the
        // passive listener that the fake holds while it sends.
        assert_eq!(self.others(self.fake.sessions()).unwrap_or(3), 3);
        reader
    }
}

/// Poll `work` until the server has sent some of the file, then drop it.
async fn cut_off<T>(fake: &Fake, work: impl Future<Output = T>) {
    let started = fake.data_bytes();
    let some_sent = async {
        while fake.data_bytes() == started {
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        biased;
        () = some_sent => {}
        _ = work => panic!("done before it could be dropped"),
    }
}

// spec: none
// Plan, exit criterion 10: `close()` ends the parked stream of a handle that
// is still there, and says goodbye on the idle connections.
#[test]
fn close_leaves_no_socket() {
    alone(|| async {
        let setup = Setup::new(Behaviour::default()).await;
        let reader = setup.parked().await;
        setup.closes_everything(AT_ONCE).await;
        drop(reader);
    });
}

// spec: none
// Plan, exit criterion 10: the last handle of a parked stream takes it along.
#[test]
fn dropping_the_handle_ends_its_parked_stream() {
    alone(|| async {
        let setup = Setup::new(Behaviour::default()).await;
        drop(setup.parked().await);
        setup
            .no_data_connection("the handle was dropped", AT_ONCE)
            .await;
        setup.closes_everything(AT_ONCE).await;
    });
}

// spec: none
// Plan, H27: what is still at work when `close()` is called does not put its
// connection back afterwards: a download that is being ended, and an open
// write handle.
#[test]
fn a_connection_in_use_at_close_is_not_kept() {
    alone(|| async {
        let setup = Setup::new(Behaviour::default()).await;
        drop(setup.parked().await);
        setup.closes_everything(AT_ONCE).await;

        let setup = Setup::new(Behaviour::default()).await;
        let mut writer = setup
            .fs
            .open_write("/new", &WriteOptions::default())
            .await
            .unwrap();
        writer.write(Bytes::from(pattern(6, LARGE))).await.unwrap();
        setup.fs.close().await.unwrap();
        writer.close().await.unwrap();
        setup.nothing_open(AT_ONCE).await;

        // The filesystem is still good, and keeps connections again.
        setup.fs.info("/f").await.unwrap();
        assert_eq!(setup.fake.sessions(), 1);
        setup.closes_everything(AT_ONCE).await;
    });
}

// spec: none
// Plan, exit criterion 10: a read that is dropped while its data arrives
// leaves no data connection, with a handle and without one.
#[test]
fn a_dropped_read_leaves_no_data_connection() {
    alone(|| async {
        let setup = Setup::new(Behaviour::default()).await;
        cut_off(
            &setup.fake,
            setup.fs.cat_file("/f", fsfast_core::ByteRange::Full),
        )
        .await;
        setup
            .no_data_connection("cat_file was dropped", AT_ONCE)
            .await;

        let reader = setup.fs.open_read("/f", &ReadOptions::default()).await;
        let reader = reader.unwrap();
        cut_off(&setup.fake, reader.read_at(0, LARGE)).await;
        drop(reader);
        setup
            .no_data_connection("read_at was dropped", AT_ONCE)
            .await;
        setup.closes_everything(AT_ONCE).await;
    });
}

// spec: none
// Plan, exit criterion 10: an upload that is cancelled and whose handle is
// dropped, or aborted, leaves no data connection.
#[test]
fn a_cancelled_upload_leaves_no_data_connection() {
    for abort in [false, true] {
        alone(|| async {
            let setup = Setup::new(Behaviour::default().fault(Fault::Slow)).await;
            let data = Bytes::from(pattern(6, 4 * LARGE));
            let options = WriteOptions {
                mode: WriteMode::Overwrite,
                ..WriteOptions::default()
            };
            let mut writer = setup.fs.open_write("/new", &options).await.unwrap();
            let cut = tokio::time::timeout(Duration::from_millis(100), writer.write(data)).await;
            assert!(cut.is_err(), "done before it could be cancelled: {cut:?}");
            if abort {
                writer.abort().await.unwrap();
            }
            drop(writer);
            setup
                .no_data_connection("the upload was cancelled", DRAINED)
                .await;
            setup.closes_everything(DRAINED).await;
        });
    }
}
