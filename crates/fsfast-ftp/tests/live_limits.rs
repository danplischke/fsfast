//! What a real server does to a client that asks for too much, says nothing
//! for too long or has no account (plan 5.3), on the vsftpd of
//! `scripts/ftp-services`. In a test binary of its own, and one after the
//! other: these tests take the server's connections and end its sessions,
//! which would fail any other test that uses it meanwhile.
//!
//! Needs `FSFAST_TEST_FTP_{HOST,PORT,USER,PASSWORD}`, and
//! `FSFAST_TEST_FTP_CONTAINER` where a test acts inside the container.

// The helpers are test code as well; clippy.toml only covers the tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::collections::BTreeMap;
use std::process::Command;
use std::time::{Duration, Instant};

use bytes::Bytes;
use fsfast_core::{ByteRange, ErrorKind, FileSystem, Options, Value, WriteOptions};
use fsfast_ftp::FtpFileSystem;
use futures::StreamExt;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, MutexGuard};

/// `max_per_ip` in `scripts/ftp-services/vsftpd.conf`.
const PER_IP: usize = 16;

fn var(name: &str) -> Option<String> {
    let found = std::env::var(format!("FSFAST_TEST_FTP_{name}")).ok();
    if found.is_none() {
        eprintln!("skipped: FSFAST_TEST_FTP_{name} is not set");
    }
    found
}

async fn turn() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::const_new(());
    TURN.lock().await
}

/// A filesystem on the server, with its account or as nobody in particular.
fn filesystem(account: bool, more: &[(&str, Value)]) -> Option<FtpFileSystem> {
    let mut options: Options = BTreeMap::from([
        ("host".to_owned(), Value::from(var("HOST")?)),
        (
            "port".to_owned(),
            Value::Int(var("PORT")?.parse().expect("a port")),
        ),
    ]);
    if account {
        options.insert("username".to_owned(), Value::from(var("USER")?));
        options.insert("password".to_owned(), Value::from(var("PASSWORD")?));
    }
    for (name, value) in more {
        options.insert((*name).to_owned(), value.clone());
    }
    Some(FtpFileSystem::from_options(options).unwrap())
}

/// Run `script` with `sh` in the server's container.
fn inside(container: &str, script: &str) {
    let done = Command::new("docker")
        .args(["exec", container, "sh", "-c", script])
        .status()
        .expect("running docker");
    assert!(done.success(), "{script}");
}

/// Take sessions until `n` are held, and wait for those that others are
/// still giving back.
async fn hold(n: usize) -> Vec<BufReader<TcpStream>> {
    let address = format!("{}:{}", var("HOST").unwrap(), var("PORT").unwrap());
    let mut held = Vec::new();
    let started = Instant::now();
    while held.len() < n {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{}",
            held.len()
        );
        let mut session = BufReader::new(TcpStream::connect(&address).await.unwrap());
        let mut greeting = String::new();
        session.read_line(&mut greeting).await.unwrap();
        if greeting.starts_with("220") {
            held.push(session);
        } else {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    held
}

// spec: none
// vsftpd's `max_per_ip`: a filesystem that may open four connections and
// gets one does everything on that one (`ls`, because `info` may answer
// without a connection); with none left the caller gets an
// error in time, and the filesystem works again once there is room.
#[tokio::test]
async fn a_limit_per_address_is_lived_with() {
    let _turn = turn().await;
    let one = [("timeout", Value::Float(3.0))];
    let Some(fs) = filesystem(true, &one) else {
        return;
    };
    let mut held = hold(PER_IP - 1).await;
    let all = futures::future::join_all((0..40).map(|_| fs.ls("/home"))).await;
    for entries in all {
        assert!(!entries.unwrap().is_empty());
    }
    fs.close().await.unwrap();

    held.extend(hold(1).await);
    let started = Instant::now();
    let error = fs.ls("/home").await.unwrap_err();
    // An ordinary 4yz (RFC 1123, 4.1.2.11), after the retries.
    assert_eq!(error.kind(), ErrorKind::Io, "{error:?}");
    assert!(error.message().contains("421"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(30), "{error}");

    drop(held);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!fs.ls("/home").await.unwrap().is_empty());
}

// spec: none
// Without a user the login is anonymous, as in fsspec: what is public can be
// listed and read, and an upload is refused for lack of permission.
#[tokio::test]
async fn an_anonymous_login_reads_only() {
    let _turn = turn().await;
    let Some(fs) = filesystem(false, &[]) else {
        return;
    };
    let names: Vec<_> = fs.ls("/pub").await.unwrap();
    assert_eq!(names.len(), 1);
    assert_eq!(names[0].name, "/pub/README");
    let text = fs.cat_file("/pub/README", ByteRange::Full).await.unwrap();
    assert_eq!(text, "anonymous read-only area\n");
    let new = Bytes::from_static(b"x");
    let options = WriteOptions::default();
    let error = fs.pipe_file("/pub/new", new, &options).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::PermissionDenied, "{error}");
    assert!(!fs.exists("/pub/new").await.unwrap());
}

// spec: none
// Sessions that the server ended while they were idle are replaced, and no
// caller notices. The server's own timeout is five minutes, so the test ends
// the sessions' processes: all but the listener, whose parent is process 1.
#[tokio::test]
async fn sessions_ended_while_idle_are_replaced() {
    let _turn = turn().await;
    let (Some(fs), Some(container)) = (filesystem(true, &[]), var("CONTAINER")) else {
        return;
    };
    let home = format!("/home/{}", var("USER").unwrap());
    let path = format!("{home}/fsfast-idle-{}", std::process::id());
    // `ls` and not `info`, which may answer without a connection.
    let several = || futures::future::join_all((0..8).map(|_| fs.ls(&home)));
    for entries in several().await {
        entries.unwrap();
    }
    for _ in 0..2 {
        inside(
            &container,
            // Collected first: a session's second process gets process 1 as
            // its parent when the first is gone.
            "all=
             for p in /proc/[0-9]*; do
               [ \"$(cat $p/comm 2>/dev/null)\" = vsftpd ] || continue
               grep -q '^PPid:[[:space:]]1$' $p/status || all=\"$all ${p#/proc/}\"
             done
             kill -9 $all",
        );
        // A command that is not sent twice comes first.
        let data = Bytes::from_static(b"still here");
        fs.pipe_file(&path, data.clone(), &WriteOptions::default())
            .await
            .unwrap();
        assert_eq!(fs.cat_file(&path, ByteRange::Full).await.unwrap(), data);
        for entries in several().await {
            entries.unwrap();
        }
    }
    fs.rm_file(&path).await.unwrap();
}

// spec: none
// A directory of 10,000 files arrives in pages of bounded size, each entry
// once, and the first page before the listing is over.
#[tokio::test]
async fn a_large_directory_arrives_in_pages() {
    const ENTRIES: usize = 10_000;
    let _turn = turn().await;
    let (Some(fs), Some(container)) = (filesystem(true, &[]), var("CONTAINER")) else {
        return;
    };
    let user = var("USER").unwrap();
    let root = format!("/home/{user}/fsfast-pages-{}", std::process::id());
    let last = ENTRIES - 1;
    inside(
        &container,
        &format!("mkdir {root} && cd {root} && seq -f f%05g 0 {last} | xargs touch"),
    );
    let listed = tokio::spawn({
        let root = root.clone();
        async move {
            let mut names = Vec::with_capacity(ENTRIES);
            let mut largest = 0;
            let mut pages = fs.ls_pages(&root);
            while let Some(page) = pages.next().await {
                let page = page.unwrap();
                largest = largest.max(page.len());
                names.extend(page.into_iter().map(|entry| entry.name));
            }
            (names, largest)
        }
    })
    .await;
    inside(&container, &format!("rm -r {root}"));
    let (mut names, largest) = listed.unwrap();
    names.sort_unstable();
    let expected: Vec<_> = (0..ENTRIES).map(|i| format!("{root}/f{i:05}")).collect();
    assert_eq!(names, expected);
    assert!(largest <= ENTRIES / 4, "a page of {largest}");
}
