//! Writing files against the server in `common`: what is on the server
//! afterwards, what was sent to get it there, and that no write is reported
//! as done that is not.

// The helpers are test code as well; clippy.toml only covers the tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use bytes::Bytes;
use common::{Behaviour, Fake, Fault, pattern};
use fsfast_core::{
    ByteRange, Detail, Error, ErrorKind, FileSystem, Options, Value, WriteHandle, WriteMode,
    WriteOptions,
};
use fsfast_ftp::FtpFileSystem;

fn filesystem(fake: &Fake, more: &[(&str, Value)]) -> FtpFileSystem {
    let mut all: Options = BTreeMap::from([
        ("host".to_owned(), Value::from("127.0.0.1")),
        ("port".to_owned(), Value::Int(fake.address.port().into())),
        ("username".to_owned(), Value::from("user")),
        ("password".to_owned(), Value::from(common::password())),
    ]);
    all.extend(more.iter().map(|(k, v)| (k.to_string(), v.clone())));
    FtpFileSystem::from_options(all).unwrap()
}

fn tree() -> Behaviour {
    Behaviour::default()
        .directory("/a")
        .directory("/a/sub")
        .file("/a/f", pattern(1, 3))
        .file("/a/old", pattern(2, 1000))
}

/// A server and a filesystem with one connection, which is open; default
/// options but those of `more`.
async fn start(behaviour: Behaviour, more: &[(&str, Value)]) -> (Fake, FtpFileSystem) {
    let fake = Fake::start(behaviour).await;
    let fs = filesystem(&fake, more);
    // Fails on some of the servers; only the connection is wanted.
    let _ = fs.mkdir("/connect/ed", false).await;
    fake.take_commands();
    (fake, fs)
}

fn atomic() -> (&'static str, Value) {
    ("atomic_writes", Value::Bool(true))
}

fn mode(mode: WriteMode) -> WriteOptions {
    WriteOptions::default().with_mode(mode)
}

async fn put(fs: &FtpFileSystem, path: &str, data: &[u8], how: WriteMode) -> Result<(), Error> {
    let data = Bytes::copy_from_slice(data);
    fs.pipe_file(path, data, &mode(how)).await
}

async fn writer(fs: &FtpFileSystem, path: &str, how: WriteMode) -> Box<dyn WriteHandle> {
    fs.open_write(path, &mode(how)).await.unwrap()
}

/// Command lines with the random part of scratch names replaced.
fn commands(fake: &Fake) -> Vec<String> {
    let lines = fake.take_commands().into_iter();
    lines
        .map(|line| match line.split_once("/.") {
            Some((before, after)) if after.ends_with(".fsfast-tmp") => {
                let name = after.rsplitn(3, '.').nth(2).unwrap();
                format!("{before}/.{name}.*.fsfast-tmp")
            }
            _ => line,
        })
        .collect()
}

fn files(fake: &Fake) -> Vec<String> {
    let mut paths = fake.paths();
    paths.retain(|p| p.starts_with("/a/") && !p.ends_with('/'));
    paths
}

/// The connection is in step: the next reply is the next command's own.
async fn still_in_step(fs: &FtpFileSystem) {
    for _ in 0..2 {
        assert_eq!(fs.info("/a/f").await.unwrap().size, 3);
        assert!(fs.info("/a/sub").await.unwrap().is_dir());
    }
}

// spec: RFC959:4.1.3:7, RFC959:4.1.3:8, RFC959:4.1.3:9, RFC959:3.2:7
// spec: RFC959:5.3.1:15, RFC959:5.4:18, RFC3659:5.3:7, RFC3659:5.3:11
// RFC 959, 4.1.3: `STOR` creates a file or replaces it; in stream mode the
// close of the data connection ends it. No `REST` is sent (RFC 3659, 5.3).
#[tokio::test]
async fn a_file_is_one_stor() {
    let (fake, fs) = start(tree(), &[]).await;
    put(&fs, "/a/new", b"hello", WriteMode::Overwrite)
        .await
        .unwrap();
    let sent = commands(&fake);
    assert_eq!(sent, ["EPSV", "STOR /a/new"]);
    assert_eq!(fake.content("/a/new"), b"hello");
    fsfast_testkit::ledger::gate("ftp.pipe_file.small.commands", sent.len() as u64);

    put(&fs, "/a/old", b"short", WriteMode::Overwrite)
        .await
        .unwrap();
    assert_eq!(fake.content("/a/old"), b"short");

    // Many writes, one transfer.
    let content = pattern(3, 6 << 20);
    fake.take_commands();
    let mut w = writer(&fs, "/a/big", WriteMode::Overwrite).await;
    for piece in content.chunks(100_001) {
        w.write(Bytes::copy_from_slice(piece)).await.unwrap();
    }
    w.write(Bytes::new()).await.unwrap();
    assert_eq!(w.bytes_written(), content.len() as u64);
    w.close().await.unwrap();
    w.close().await.unwrap();
    w.abort().await.unwrap();
    assert_eq!(commands(&fake), ["EPSV", "STOR /a/big"]);
    assert!(fake.content("/a/big") == content);
    assert_eq!(
        w.write(Bytes::from_static(b"x")).await.unwrap_err().kind(),
        ErrorKind::Io
    );

    put(&fs, "/a/empty", b"", WriteMode::Overwrite)
        .await
        .unwrap();
    assert_eq!(fake.content("/a/empty"), b"");
    fs.touch("/a/touched", true).await.unwrap();
    assert_eq!(fake.content("/a/touched"), b"");
}

// spec: RFC959:5.4:18
// A server may answer 125 before the data and 250 after it.
#[tokio::test]
async fn other_codes_of_success() {
    let mut behaviour = tree().fault(Fault::Reply("250 stored\r\n"));
    behaviour.store_preliminary = "125 go on\r\n";
    let (fake, fs) = start(behaviour, &[]).await;
    put(&fs, "/a/new", b"hello", WriteMode::Overwrite)
        .await
        .unwrap();
    assert_eq!(fake.content("/a/new"), b"hello");
    still_in_step(&fs).await;
}

// spec: none
// `atomic_writes`: until the close the file has its old content, and nothing
// is left beside it.
#[tokio::test]
async fn an_atomic_write_is_renamed_into_place() {
    let (fake, fs) = start(tree(), &[atomic()]).await;
    let mut w = writer(&fs, "/a/old", WriteMode::Overwrite).await;
    w.write(Bytes::from_static(b"new content")).await.unwrap();
    assert!(fake.content("/a/old") == pattern(2, 1000), "half a file");
    w.close().await.unwrap();
    let sent = commands(&fake);
    assert_eq!(
        sent,
        [
            "EPSV",
            "STOR /a/.old.*.fsfast-tmp",
            "RNFR /a/.old.*.fsfast-tmp",
            "RNTO /a/old"
        ]
    );
    assert_eq!(fake.content("/a/old"), b"new content");
    assert_eq!(files(&fake), ["/a/f", "/a/old"]);
    fsfast_testkit::ledger::gate("ftp.pipe_file.small.atomic.commands", sent.len() as u64);

    let mut behaviour = tree();
    behaviour.replaces = false;
    let (fake, fs) = start(behaviour, &[atomic()]).await;
    put(&fs, "/a/old", b"new", WriteMode::Overwrite)
        .await
        .unwrap();
    assert_eq!(fake.content("/a/old"), b"new");
    assert_eq!(files(&fake), ["/a/f", "/a/old"]);
}

// spec: none
// `xb` is a check followed by a store; FTP has nothing better.
#[tokio::test]
async fn create_new_looks_first() {
    let (fake, fs) = start(tree(), &[]).await;
    put(&fs, "/a/new", b"x", WriteMode::CreateNew)
        .await
        .unwrap();
    let sent = commands(&fake);
    assert_eq!(sent, ["MLST /a/new", "EPSV", "STOR /a/new"]);
    fsfast_testkit::ledger::gate("ftp.pipe_file.create_new.commands", sent.len() as u64);

    for path in ["/a/old", "/a/sub"] {
        let error = put(&fs, path, b"x", WriteMode::CreateNew)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AlreadyExists, "{path}");
    }
    assert!(fake.content("/a/old") == pattern(2, 1000));
    assert!(commands(&fake).iter().all(|c| c.starts_with("MLST")));

    // Not knowing is not the same as nothing there.
    fake.arm(vec![("MLST", "530 log in again\r\n")]);
    let error = put(&fs, "/a/old", b"x", WriteMode::CreateNew)
        .await
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    assert!(!commands(&fake).iter().any(|c| c.starts_with("STOR")));
}

// spec: none
// A `LIST` can leave a file out: names with a dot, or a directory that may be
// written and not read. `SIZE` still knows it.
#[tokio::test]
async fn create_new_on_a_server_that_hides_the_file() {
    let behaviour = tree().list_only().listing("/a", b"");
    let (fake, fs) = start(behaviour, &[]).await;
    let error = put(&fs, "/a/old", b"x", WriteMode::CreateNew)
        .await
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::AlreadyExists, "{error}");
    assert!(fake.content("/a/old") == pattern(2, 1000), "overwritten");
    put(&fs, "/a/new", b"x", WriteMode::CreateNew)
        .await
        .unwrap();
}

// spec: none
// Two writers of this filesystem cannot both create a file.
#[tokio::test]
async fn one_create_new_at_a_time() {
    for more in [vec![], vec![atomic()]] {
        let mut options = more.clone();
        options.push(("connections", Value::Int(4)));
        let fake = Fake::start(tree()).await;
        let fs = filesystem(&fake, &options);
        let mut first = writer(&fs, "/a/new", WriteMode::CreateNew).await;
        first.write(Bytes::from_static(b"first")).await.unwrap();
        let second = fs.open_write("a//new", &mode(WriteMode::CreateNew)).await;
        assert_eq!(second.unwrap_err().kind(), ErrorKind::AlreadyExists);
        first.close().await.unwrap();
        assert_eq!(fake.content("/a/new"), b"first");

        // After an abort the name is free again.
        let mut w = writer(&fs, "/a/later", WriteMode::CreateNew).await;
        w.abort().await.unwrap();
        put(&fs, "/a/later", b"l", WriteMode::CreateNew)
            .await
            .unwrap();
    }
}

// spec: none
// With `atomic_writes` the look is repeated before the rename: a file that
// another client made in the meantime stays.
#[tokio::test]
async fn an_atomic_create_new_leaves_a_second_writers_file() {
    for replaces in [true, false] {
        let mut behaviour = tree();
        behaviour.replaces = replaces;
        let (fake, fs) = start(behaviour, &[atomic()]).await;
        let mut w = writer(&fs, "/a/new", WriteMode::CreateNew).await;
        w.write(Bytes::from_static(b"mine")).await.unwrap();
        fake.set_file("/a/new", b"theirs".to_vec());
        let error = w.close().await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        w.abort().await.unwrap();
        assert_eq!(fake.content("/a/new"), b"theirs");
        assert_eq!(files(&fake), ["/a/f", "/a/new", "/a/old"]);
        still_in_step(&fs).await;
    }
}

// spec: none
// An abort leaves no new file; an atomic overwrite keeps the old one.
#[tokio::test]
async fn abort_removes_what_was_written() {
    let (fake, fs) = start(tree(), &[]).await;
    let mut w = writer(&fs, "/a/new", WriteMode::Overwrite).await;
    w.write(pattern(4, 300_000).into()).await.unwrap();
    w.abort().await.unwrap();
    w.abort().await.unwrap();
    assert_eq!(commands(&fake), ["EPSV", "STOR /a/new", "DELE /a/new"]);
    assert_eq!(files(&fake), ["/a/f", "/a/old"]);
    assert!(w.close().await.is_err(), "aborted and then done");

    let (fake, fs) = start(tree(), &[atomic()]).await;
    let mut w = writer(&fs, "/a/old", WriteMode::Overwrite).await;
    w.write(Bytes::from_static(b"half")).await.unwrap();
    w.abort().await.unwrap();
    assert!(fake.content("/a/old") == pattern(2, 1000));
    assert_eq!(files(&fake), ["/a/f", "/a/old"]);
    still_in_step(&fs).await;
}

// spec: none
// A `STOR` that the server refused has written nothing: there is nothing to
// delete, and what is there may be someone else's.
#[tokio::test]
async fn a_refused_stor_deletes_nothing() {
    let (fake, fs) = start(tree(), &[]).await;
    fake.arm(vec![("STOR", "553 no\r\n")]);
    let error = put(&fs, "/a/old", b"x", WriteMode::Overwrite)
        .await
        .unwrap_err();
    // RFC 959, 4.2.2: "File name not allowed", which the probe does not undo.
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    let sent = commands(&fake);
    // RFC 959, 4.2: a 5yz is not asked again.
    assert_eq!(sent.iter().filter(|c| c.starts_with("STOR")).count(), 1);
    assert!(!sent.iter().any(|c| c.starts_with("DELE")), "{sent:?}");
    assert!(fake.content("/a/old") == pattern(2, 1000));
}

// spec: none
#[tokio::test]
async fn why_a_file_cannot_be_written() {
    for unix in [false, true] {
        let mut behaviour = tree().directory("/locked");
        behaviour.unix = unix;
        let (_, fs) = start(behaviour, &[]).await;
        for (path, kind) in [
            ("/a/sub", ErrorKind::IsADirectory),
            ("/", ErrorKind::IsADirectory),
            ("/a/none/x", ErrorKind::NotFound),
            ("/a/f/x", ErrorKind::NotADirectory),
            ("/locked/x", ErrorKind::PermissionDenied),
        ] {
            for how in [WriteMode::Overwrite, WriteMode::Append] {
                let error = put(&fs, path, b"x", how).await.unwrap_err();
                // vsftpd answers 553 where access is denied, which is kept:
                // the code speaks of the name.
                let kind = match (path, unix) {
                    ("/locked/x", false) => ErrorKind::InvalidInput,
                    _ => kind,
                };
                assert_eq!(error.kind(), kind, "{path} {how:?} {unix}: {error}");
            }
        }
        still_in_step(&fs).await;
    }
}

// spec: RFC959:4.2.2:28, RFC959:4.2.2:38, RFC959:5.4:18
// A final reply that is not a 2yz fails the write: 452 and 552 say that the
// space is used up. Nothing of it is sent again.
#[tokio::test]
async fn a_refusal_after_the_data_fails_the_write() {
    for (reply, errno) in [
        ("452 full\r\n", true),
        ("552 over quota\r\n", true),
        ("451 local error\r\n", false),
        ("426 aborted\r\n", false),
        ("551 page type unknown\r\n", false),
    ] {
        for more in [vec![], vec![atomic()]] {
            let (fake, fs) = start(tree().fault(Fault::Reply(reply)), &more).await;
            let error = put(&fs, "/a/new", b"hello", WriteMode::Overwrite)
                .await
                .unwrap_err();
            assert!(!error.is_retryable(), "{reply}: {error}");
            let no_space = error.details().contains(&Detail::Errno(28));
            assert_eq!(no_space, errno, "{reply}: {error}");
            let sent = commands(&fake);
            assert_eq!(sent.iter().filter(|c| c.starts_with("STOR")).count(), 1);
            assert_eq!(files(&fake), ["/a/f", "/a/old"], "{reply}");
            still_in_step(&fs).await;
        }
    }
}

// spec: none
// A server that stops taking data half way and closes, whatever it then says:
// the file is not there, so the write has not succeeded.
#[tokio::test]
async fn a_server_that_drops_data_fails_the_write() {
    for size in [1000, 8 << 20] {
        for last in ["226 done\r\n", "452 full\r\n"] {
            for more in [vec![], vec![atomic()]] {
                let fault = Fault::Truncate(100, last);
                let (fake, fs) = start(tree().fault(fault), &more).await;
                let data = pattern(5, size);
                let result = put(&fs, "/a/old", &data, WriteMode::Overwrite).await;
                let error = result.expect_err("reported as written");
                if !more.is_empty() {
                    assert!(fake.content("/a/old") == pattern(2, 1000), "half a file");
                    assert_eq!(files(&fake), ["/a/f", "/a/old"]);
                } else {
                    // Its content was replaced by the part; that part goes.
                    assert_eq!(files(&fake), ["/a/f"], "{size} {last}: {error}");
                }
                still_in_step(&fs).await;
            }
        }
    }
}

// spec: none
// A `write` that was cancelled has sent an unknown part of its data: the
// handle never reports the file as written.
#[tokio::test]
async fn a_cancelled_write_cannot_be_closed() {
    let (fake, fs) = start(tree().fault(Fault::Slow), &[]).await;
    // Made before the server starts to wait: making it takes a while.
    let data = Bytes::from(pattern(6, 32 << 20));
    let mut w = writer(&fs, "/a/new", WriteMode::Overwrite).await;
    let cut = tokio::time::timeout(Duration::from_millis(100), w.write(data)).await;
    assert!(cut.is_err(), "the write was not cancelled: {cut:?}");
    assert!(w.close().await.is_err(), "a part reported as the whole");
    w.abort().await.unwrap();
    assert_eq!(files(&fake), ["/a/f", "/a/old"]);
    still_in_step(&fs).await;
}

// spec: none
// A 226 before the end of the file was marked cannot be about all of it.
#[tokio::test]
async fn a_reply_before_the_end_of_the_data_is_not_believed() {
    let (fake, fs) = start(tree().fault(Fault::Early), &[]).await;
    let error = put(&fs, "/a/new", b"hello", WriteMode::Overwrite)
        .await
        .expect_err("reported as written");
    assert_eq!(error.kind(), ErrorKind::ConnectionFailed, "{error}");
    assert_eq!(files(&fake), ["/a/f", "/a/old"]);
    still_in_step(&fs).await;
}

// spec: none
// One reply too many must not be read as the answer to the next command.
#[tokio::test]
async fn a_second_reply_costs_the_connection() {
    let twice = Fault::Reply("226 done\r\n226 done\r\n");
    let (_, fs) = start(tree().fault(twice), &[]).await;
    put(&fs, "/a/new", b"x", WriteMode::Overwrite)
        .await
        .unwrap();
    still_in_step(&fs).await;
}

// spec: RFC3659:4:3
// The verdict is lost. A name that had nothing before and now has as many
// bytes as were sent is the file (`SIZE` is exact, RFC 3659, 4); over an
// existing file that proves nothing, and nothing is deleted or sent again.
#[tokio::test]
async fn a_lost_226() {
    let quick = ("timeout", Value::Float(0.5));
    for fault in [Fault::Silent, Fault::Hangup] {
        for more in [vec![quick.clone()], vec![quick.clone(), atomic()]] {
            // A new file: `CreateNew`, or stored beside.
            let (fake, fs) = start(tree().fault(fault), &more).await;
            put(&fs, "/a/new", b"hello", WriteMode::CreateNew)
                .await
                .unwrap();
            assert_eq!(fake.content("/a/new"), b"hello");
            still_in_step(&fs).await;
        }
        // Over a file of the same length.
        let (fake, fs) = start(tree().fault(fault), std::slice::from_ref(&quick)).await;
        let data = pattern(7, 1000);
        let error = put(&fs, "/a/old", &data, WriteMode::Overwrite)
            .await
            .expect_err("a guess");
        assert!(error.to_string().contains("unknown"), "{error}");
        assert!(!error.is_retryable());
        assert!(
            fake.content("/a/old") == data,
            "a complete file was deleted"
        );
        let sent = commands(&fake);
        assert_eq!(sent.iter().filter(|c| c.starts_with("STOR")).count(), 1);
        assert!(!sent.iter().any(|c| c.starts_with("DELE")), "{sent:?}");
        still_in_step(&fs).await;

        // No `SIZE`, no knowledge.
        let behaviour = tree().reply("SIZE", "502 no\r\n").fault(fault);
        let (_, fs) = start(behaviour, std::slice::from_ref(&quick)).await;
        let result = put(&fs, "/a/new", b"hello", WriteMode::CreateNew).await;
        assert!(result.is_err());
    }
}

// spec: RFC959:4.1.3:11, RFC959:5.3.1:17, RFC959:5.4:21
// RFC 959, 4.1.3: `APPE` appends to a file and creates a missing one. The
// data is sent in one `APPE`, at the close.
#[tokio::test]
async fn an_append_is_one_appe_at_close() {
    let (fake, fs) = start(tree(), &[]).await;
    assert!(fs.capabilities().append);
    let mut w = writer(&fs, "/a/f", WriteMode::Append).await;
    w.write(Bytes::from_static(b"ab")).await.unwrap();
    w.write(Bytes::from_static(b"cd")).await.unwrap();
    assert!(commands(&fake).is_empty(), "sent before the close");
    w.close().await.unwrap();
    let sent = commands(&fake);
    assert_eq!(sent, ["EPSV", "APPE /a/f"]);
    fsfast_testkit::ledger::gate("ftp.append.small.commands", sent.len() as u64);
    let mut expected = pattern(1, 3);
    expected.extend_from_slice(b"abcd");
    assert_eq!(fake.content("/a/f"), expected);

    put(&fs, "/a/new", b"made", WriteMode::Append)
        .await
        .unwrap();
    assert_eq!(fake.content("/a/new"), b"made");
    let mut w = writer(&fs, "/a/none", WriteMode::Append).await;
    w.close().await.unwrap();
    assert_eq!(fake.content("/a/none"), b"");

    // An abort sends nothing and leaves what was there.
    fake.take_commands();
    let mut w = writer(&fs, "/a/old", WriteMode::Append).await;
    w.write(Bytes::from_static(b"never")).await.unwrap();
    w.abort().await.unwrap();
    assert!(commands(&fake).is_empty());
    assert!(fake.content("/a/old") == pattern(2, 1000));
}

fn spool_files() -> usize {
    let prefix = format!("fsfast-ftp-spool-{}-", std::process::id());
    let entries = std::fs::read_dir(std::env::temp_dir()).unwrap();
    entries
        .filter(|e| {
            let name = e.as_ref().unwrap().file_name();
            name.to_string_lossy().starts_with(&prefix)
        })
        .count()
}

// spec: none
// More than memory takes goes through a temporary file, which is removed
// with the handle. (The only test here that spills: it counts them.)
#[tokio::test]
async fn a_large_append_is_kept_in_a_file() {
    let (fake, fs) = start(tree(), &[]).await;
    let content = pattern(8, 20 << 20);
    for abort in [false, true] {
        let mut w = writer(&fs, "/a/big", WriteMode::Append).await;
        for piece in content.chunks(3 << 20) {
            w.write(Bytes::copy_from_slice(piece)).await.unwrap();
        }
        assert_eq!(spool_files(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let prefix = format!("fsfast-ftp-spool-{}-", std::process::id());
            for entry in std::fs::read_dir(std::env::temp_dir()).unwrap() {
                let entry = entry.unwrap();
                if entry.file_name().to_string_lossy().starts_with(&prefix) {
                    let mode = entry.metadata().unwrap().permissions().mode();
                    assert_eq!(mode & 0o077, 0, "others can read the data");
                }
            }
        }
        match abort {
            false => w.close().await.unwrap(),
            true => w.abort().await.unwrap(),
        }
        assert_eq!(spool_files(), 0);
    }
    assert!(fake.content("/a/big") == content);
}

// spec: none
// What an `APPE` that broke off has added cannot be taken back, so it is not
// repeated and nothing is deleted.
#[tokio::test]
async fn a_failed_append_is_not_repeated() {
    let quick = ("timeout", Value::Float(0.5));
    for fault in [
        Fault::Reply("451 local error\r\n"),
        Fault::Reply("426 aborted\r\n"),
        Fault::Truncate(2, "226 done\r\n"),
        Fault::Silent,
        Fault::Hangup,
    ] {
        let (fake, fs) = start(tree().fault(fault), std::slice::from_ref(&quick)).await;
        let result = put(&fs, "/a/f", b"abcd", WriteMode::Append).await;
        assert!(result.is_err(), "{fault:?}");
        let sent = commands(&fake);
        let appends = sent.iter().filter(|c| c.starts_with("APPE")).count();
        assert_eq!(appends, 1, "{fault:?}: {sent:?}");
        assert!(!sent.iter().any(|c| c.starts_with("DELE")));
        assert!(fake.content("/a/f").starts_with(&pattern(1, 3)));
    }
}

// spec: RFC959:4.2:18, RFC959:4.2:19, RFC959:4.2:20
// RFC 959, 4.2: after a 4yz in place of the 1yz nothing was done, and the
// sequence starts again with `EPSV`. Not for a 451 to a write.
#[tokio::test]
async fn a_stor_that_was_put_off_is_sent_again() {
    for verb in ["STOR", "APPE"] {
        let how = match verb {
            "STOR" => WriteMode::Overwrite,
            _ => WriteMode::Append,
        };
        let (fake, fs) = start(tree(), &[]).await;
        fake.arm(vec![(verb, "425 no data connection\r\n")]);
        put(&fs, "/a/new", b"hello", how).await.unwrap();
        let line = format!("{verb} /a/new");
        assert_eq!(commands(&fake), ["EPSV", &line, "EPSV", &line]);
        assert_eq!(fake.content("/a/new"), b"hello");

        fake.arm(vec![(verb, "451 local error\r\n")]);
        let error = put(&fs, "/a/other", b"x", how).await.unwrap_err();
        assert!(!error.is_retryable());
        let sent = commands(&fake);
        assert_eq!(sent.iter().filter(|c| c.starts_with(verb)).count(), 1);
    }
}

// spec: none
// A server that stops reading: the write times out and nothing is left.
#[tokio::test]
async fn an_upload_that_stalls_times_out() {
    let quick = ("timeout", Value::Float(0.5));
    let (fake, fs) = start(tree().fault(Fault::Stall), &[quick]).await;
    let mut w = writer(&fs, "/a/new", WriteMode::Overwrite).await;
    let error = w.write(pattern(9, 32 << 20).into()).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Timeout, "{error}");
    assert!(w.close().await.is_err());
    w.abort().await.unwrap();
    assert_eq!(files(&fake), ["/a/f", "/a/old"]);
}

// spec: none
// A handle that is dropped removes the name beside the file, so that no
// partial file is left where `atomic_writes` promises there is none.
#[tokio::test]
async fn a_dropped_atomic_writer_leaves_nothing() {
    let (fake, fs) = start(tree(), &[atomic()]).await;
    let mut w = writer(&fs, "/a/old", WriteMode::Overwrite).await;
    w.write(Bytes::from_static(b"half")).await.unwrap();
    drop(w);
    for _ in 0..100 {
        if files(&fake) == ["/a/f", "/a/old"] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(files(&fake), ["/a/f", "/a/old"]);
    assert!(fake.content("/a/old") == pattern(2, 1000));
}

// spec: none
// One connection feeds the other; a pool of one keeps the file here in
// between, with one download and then one upload.
#[tokio::test]
async fn copying() {
    let content = pattern(10, 3 << 20);
    for connections in [1, 2, 4] {
        for more in [vec![], vec![atomic()]] {
            let mut options = more.clone();
            options.push(("connections", Value::Int(connections)));
            let fake = Fake::start(tree().file("/a/big", content.clone())).await;
            let fs = filesystem(&fake, &options);
            fs.info("/a/f").await.unwrap();
            fake.take_commands();
            fs.cp_file("/a/big", "/a/copy").await.unwrap();
            assert!(fake.content("/a/copy") == content);
            let sent = commands(&fake);
            if connections == 1 && more.is_empty() {
                assert_eq!(sent, ["EPSV", "RETR /a/big", "EPSV", "STOR /a/copy"]);
                fsfast_testkit::ledger::gate(
                    "ftp.cp_file.small.connections1.commands",
                    sent.len() as u64,
                );
            }
            // Onto itself: nothing may be truncated.
            fake.take_commands();
            fs.cp_file("/a/big", "a//big").await.unwrap();
            assert!(fake.content("/a/big") == content);
            assert!(!commands(&fake).iter().any(|c| c.starts_with("STOR")));

            for (from, to, kind) in [
                ("/a/none", "/a/x", ErrorKind::NotFound),
                ("/a/sub", "/a/x", ErrorKind::IsADirectory),
                ("/a/f", "/a/none/x", ErrorKind::NotFound),
                ("/a/f", "/a/sub", ErrorKind::IsADirectory),
            ] {
                let error = fs.cp_file(from, to).await.unwrap_err();
                assert_eq!(error.kind(), kind, "{from} {to} {connections}: {error}");
                assert!(fs.info("/a/x").await.is_err());
            }
            still_in_step(&fs).await;
        }
    }
}

// spec: none
// The data of a download that ended early looks like a whole file; only its
// reply tells. The copy must not be reported or left as one.
#[tokio::test]
async fn a_source_that_breaks_off_fails_the_copy() {
    for connections in [1, 2] {
        for more in [vec![], vec![atomic()]] {
            let mut options = more;
            options.push(("connections", Value::Int(connections)));
            let mut behaviour = tree();
            behaviour.cuts = vec![(10, "451 read error\r\n")];
            let fake = Fake::start(behaviour).await;
            let fs = filesystem(&fake, &options);
            let result = fs.cp_file("/a/old", "/a/copy").await;
            assert!(result.is_err(), "{connections}");
            assert_eq!(files(&fake), ["/a/f", "/a/old"]);
            still_in_step(&fs).await;
        }
    }
}

// spec: none
#[tokio::test]
async fn files_of_the_machine_go_up_whole() {
    let (fake, fs) = start(tree(), &[]).await;
    let local = std::env::temp_dir().join(format!("fsfast-ftp-put-{}", std::process::id()));
    let content = pattern(11, 5 << 20);
    std::fs::write(&local, &content).unwrap();
    let result = fs
        .put_file(&local, "/a/put", &WriteOptions::default())
        .await;
    std::fs::remove_file(&local).unwrap();
    result.unwrap();
    assert!(fake.content("/a/put") == content);
    let back = fs.cat_file("/a/put", ByteRange::Full).await.unwrap();
    assert!(back == content);
}
