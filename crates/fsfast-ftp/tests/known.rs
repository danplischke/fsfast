//! The parent listings that `info` keeps on a server with only `LIST`
//! (`docs/phases/ftp-plan.md`, 6.5), one test per rule.

// The helpers are test code as well; clippy.toml only covers the tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use bytes::Bytes;
use common::{Behaviour, Fake, pattern};
use fsfast_core::{ByteRange, ErrorKind, FileSystem, ReadOptions, Value, WriteMode, WriteOptions};
use fsfast_ftp::{FtpConfig, FtpFileSystem};

const LISTED: [&str; 3] = ["TYPE A", "EPSV", "LIST /a"];

/// Long enough that no test sees the end of it.
const LONG: Value = Value::Int(3600);

fn tree() -> Behaviour {
    Behaviour::default()
        .directory("/a")
        .directory("/a/sub")
        .file("/a/f", pattern(1, 3))
        .file("/a/g", pattern(1, 5))
        .list_only()
}

fn filesystem(fake: &Fake, more: &[(&str, Value)]) -> FtpFileSystem {
    let mut all = BTreeMap::from([
        ("host".to_owned(), Value::from("127.0.0.1")),
        ("port".to_owned(), Value::Int(fake.address.port().into())),
        ("username".to_owned(), Value::from("user")),
        ("password".to_owned(), Value::from(common::password())),
    ]);
    all.extend(more.iter().map(|(k, v)| (k.to_string(), v.clone())));
    FtpFileSystem::from_options(all).unwrap()
}

async fn start(behaviour: Behaviour, more: &[(&str, Value)]) -> (Fake, FtpFileSystem) {
    let fake = Fake::start(behaviour).await;
    let fs = filesystem(&fake, more);
    fs.connect().await.unwrap();
    fake.take_commands();
    (fake, fs)
}

fn listings(fake: &Fake) -> usize {
    let commands = fake.take_commands();
    commands.iter().filter(|c| c.starts_with("LIST")).count()
}

async fn size(fs: &FtpFileSystem, path: &str) -> u64 {
    fs.info(path).await.unwrap().size
}

// spec: none
// Plan, 6.5: one listing answers for every name in it, also for calls made at
// the same time.
#[tokio::test]
async fn one_listing_answers_for_all_its_names() {
    let mut behaviour = tree();
    for i in 0..1000 {
        behaviour = behaviour.file(format!("/a/{i}").leak(), pattern(1, i));
    }
    let (fake, fs) = start(behaviour, &[("info_expiry_time", LONG)]).await;
    for i in 0..1000 {
        assert_eq!(size(&fs, &format!("/a/{i}")).await, i);
    }
    assert!(fs.info("/a/sub").await.unwrap().is_dir());
    let commands = fake.take_commands();
    assert_eq!(commands, LISTED);
    let gate = fsfast_testkit::ledger::gate;
    gate(
        "ftp.info.list_server.1000_files.commands",
        commands.len() as u64,
    );
    gate(
        "ftp.info.list_server.1000_files.data_connections",
        fake.data_connections(),
    );

    fs.invalidate_cache(Some("/a/1"));
    let paths: Vec<_> = (0..1000).map(|i| format!("/a/{i}")).collect();
    let infos = futures::future::join_all(paths.iter().map(|p| fs.info(p))).await;
    for (i, info) in infos.into_iter().enumerate() {
        assert_eq!(info.unwrap().size, i as u64);
    }
    assert_eq!(listings(&fake), 1);
}

// spec: none
// Plan, 6.5: the default is one second, 0 is off, and so is
// `use_listings_cache=False` where the option is not given.
#[test]
fn the_option_and_its_default() {
    let time = |more: &[(&str, Value)]| {
        let mut all = BTreeMap::from([("host".to_owned(), Value::from("h"))]);
        all.extend(more.iter().map(|(k, v)| (k.to_string(), v.clone())));
        FtpConfig::from_options(all).map(|config| config.info_expiry_time.as_millis())
    };
    let off = ("use_listings_cache", Value::Bool(false));
    let on = ("use_listings_cache", Value::Bool(true));
    assert_eq!(time(&[]).unwrap(), 1000);
    assert_eq!(time(&[on]).unwrap(), 1000);
    assert_eq!(time(std::slice::from_ref(&off)).unwrap(), 0);
    let own = |v: Value| ("info_expiry_time", v);
    assert_eq!(time(&[off, own(Value::Int(2))]).unwrap(), 2000);
    assert_eq!(time(&[own(Value::Float(0.25))]).unwrap(), 250);
    let error = time(&[own(Value::Int(-1))]).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
}

// spec: none
// Plan, 6.5: with 0 every call asks, as before there was a cache.
#[tokio::test]
async fn zero_asks_every_time() {
    let (fake, fs) = start(tree(), &[("info_expiry_time", Value::Int(0))]).await;
    for (len, commands) in [(3, &LISTED[..]), (4, &LISTED[1..])] {
        assert_eq!(size(&fs, "/a/f").await, len);
        assert_eq!(fake.take_commands(), commands);
        fake.set_file("/a/f", pattern(1, 4));
    }
}

// spec: none
// Plan, 6.5: somebody else's change shows when the time is over.
#[tokio::test]
async fn a_listing_is_used_for_the_time_given() {
    let (fake, fs) = start(tree(), &[("info_expiry_time", LONG)]).await;
    assert_eq!(size(&fs, "/a/f").await, 3);
    fake.set_file("/a/f", pattern(1, 4));
    assert_eq!(size(&fs, "/a/f").await, 3);
    assert_eq!(listings(&fake), 1);

    let fs = filesystem(&fake, &[("info_expiry_time", Value::Float(0.05))]);
    assert_eq!(size(&fs, "/a/f").await, 4);
    fake.set_file("/a/f", pattern(1, 5));
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(size(&fs, "/a/f").await, 5);
}

// spec: none
// Plan, 6.5: a name that was not there is asked for again, so a new file
// shows at once.
#[tokio::test]
async fn a_missing_name_is_asked_for_every_time() {
    let (fake, fs) = start(tree(), &[("info_expiry_time", LONG)]).await;
    assert_eq!(size(&fs, "/a/f").await, 3);
    for _ in 0..2 {
        let error = fs.info("/a/new").await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
    }
    assert_eq!(listings(&fake), 3);
    fake.set_file("/a/new", pattern(1, 7));
    assert_eq!(size(&fs, "/a/new").await, 7);
    assert_eq!(listings(&fake), 1);
}

// spec: none
// Plan, 6.5: the filesystem's own changes show at once, whatever they are.
#[tokio::test]
async fn own_changes_show_at_once() {
    for atomic in [false, true] {
        let more = [
            ("info_expiry_time", LONG),
            ("atomic_writes", Value::Bool(atomic)),
        ];
        let (_fake, fs) = start(tree(), &more).await;
        let write = async |path: &str, mode: WriteMode, len: usize| {
            let options = WriteOptions {
                mode,
                ..WriteOptions::default()
            };
            let mut handle = fs.open_write(path, &options).await.unwrap();
            let mut data = Bytes::from(pattern(1, len));
            handle.write(data.split_to(len / 2)).await.unwrap();
            // Looked at in between, so that a listing from the middle of
            // the write is there to be used by mistake.
            let _ = fs.info(path).await;
            handle.write(data).await.unwrap();
            handle.close().await.unwrap();
        };
        assert_eq!(size(&fs, "/a/f").await, 3);
        write("/a/f", WriteMode::Overwrite, 10).await;
        assert_eq!(size(&fs, "/a/f").await, 10);
        write("/a/f", WriteMode::Append, 5).await;
        assert_eq!(size(&fs, "/a/f").await, 15);
        write("/a/n", WriteMode::CreateNew, 2).await;
        assert_eq!(size(&fs, "/a/n").await, 2);
        fs.cp_file("/a/f", "/a/g").await.unwrap();
        assert_eq!(size(&fs, "/a/g").await, 15);
        fs.mv_file("/a/n", "/a/g").await.unwrap();
        assert_eq!(size(&fs, "/a/g").await, 2);
        assert_eq!(
            fs.info("/a/n").await.unwrap_err().kind(),
            ErrorKind::NotFound
        );
        assert_eq!(size(&fs, "/a/f").await, 15);
        fs.rm_file("/a/f").await.unwrap();
        assert_eq!(
            fs.info("/a/f").await.unwrap_err().kind(),
            ErrorKind::NotFound
        );
        fs.mkdir("/a/d", false).await.unwrap();
        assert!(fs.info("/a/d").await.unwrap().is_dir());
        fs.rmdir("/a/d").await.unwrap();
        assert_eq!(
            fs.info("/a/d").await.unwrap_err().kind(),
            ErrorKind::NotFound
        );
    }
}

// spec: none
// Plan, 6.5: a listing that was under way during a change is not kept. The
// change starts at another moment of the listing in each round.
#[tokio::test]
async fn a_listing_from_before_a_change_is_not_kept() {
    let mut behaviour = tree();
    behaviour.latency = Duration::from_millis(5);
    let (_fake, fs) = start(behaviour, &[("info_expiry_time", LONG)]).await;
    for round in 0..15_u64 {
        let change = async {
            tokio::time::sleep(Duration::from_millis(2 * round)).await;
            match round % 2 {
                0 => fs.rm_file("/a/f").await,
                _ => fs.mv_file("/a/g", "/a/f").await,
            }
        };
        let (_, changed) = tokio::join!(fs.info("/a/sub"), change);
        changed.unwrap();
        let is_there = fs.info("/a/f").await.is_ok();
        assert_eq!(is_there, round % 2 == 1, "round {round}");
        if round % 2 == 1 {
            fs.cp_file("/a/f", "/a/g").await.unwrap();
        }
    }
}

// spec: none
// Plan, 6.5: what decides over a write asks the server. A kept listing without
// the file must not let `CreateNew` replace it, nor one with it refuse.
#[tokio::test]
async fn decisions_do_not_use_a_kept_listing() {
    let (fake, fs) = start(tree(), &[("info_expiry_time", LONG)]).await;
    let create = WriteOptions {
        mode: WriteMode::CreateNew,
        ..WriteOptions::default()
    };
    assert_eq!(size(&fs, "/a/f").await, 3);
    fake.set_file("/a/other", pattern(1, 7));
    let error = fs.open_write("/a/other", &create).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::AlreadyExists);
    assert_eq!(fake.content("/a/other").len(), 7);

    // Deleted by another client, whose listing this one does not have.
    let other = filesystem(&fake, &[]);
    assert_eq!(size(&fs, "/a/f").await, 3);
    other.rm_file("/a/f").await.unwrap();
    let mut handle = fs.open_write("/a/f", &create).await.unwrap();
    handle.close().await.unwrap();
    assert_eq!(size(&fs, "/a/f").await, 0);
}

// spec: none
// Plan, 6.5: a file is opened with the size it has now, also where the server
// has no `SIZE`; what is gone is an error at the open.
#[tokio::test]
async fn opening_does_not_trust_a_kept_listing() {
    for with_size in [true, false] {
        let mut behaviour = tree();
        if !with_size {
            behaviour = behaviour.reply("SIZE", "502 No.\r\n");
        }
        let (fake, fs) = start(behaviour, &[("info_expiry_time", LONG)]).await;
        assert_eq!(size(&fs, "/a/f").await, 3);
        fake.set_file("/a/f", pattern(1, 9));
        let options = ReadOptions::default();
        let handle = fs.open_read("/a/f", &options).await.unwrap();
        assert_eq!(handle.size(), 9, "SIZE: {with_size}");
        assert_eq!(fs.cat_file("/a/f", ByteRange::Full).await.unwrap().len(), 9);
        assert_eq!(size(&fs, "/a/f").await, if with_size { 3 } else { 9 });

        filesystem(&fake, &[]).rm_file("/a/f").await.unwrap();
        let error = fs.open_read("/a/f", &options).await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound, "SIZE: {with_size}");
    }
}

// spec: none
// Plan, 6.5: opening the files of a directory costs one listing and a `SIZE`
// each.
#[tokio::test]
async fn opening_uses_a_kept_listing_with_size() {
    let (fake, fs) = start(tree(), &[("info_expiry_time", LONG)]).await;
    for path in ["/a/f", "/a/g", "/a/f"] {
        fs.open_read(path, &ReadOptions::default()).await.unwrap();
    }
    let mut commands = LISTED.to_vec();
    commands.extend(["TYPE I", "SIZE /a/f", "SIZE /a/g", "SIZE /a/f"]);
    assert_eq!(fake.take_commands(), commands);
}

// spec: none
// Plan, 6.5: a parent that is a file is not a directory with itself in it, and
// a listing of one line, which may be such a file, is not kept.
#[tokio::test]
async fn a_file_as_the_parent() {
    let (_fake, fs) = start(tree(), &[("info_expiry_time", LONG)]).await;
    for path in ["/a/f/f", "/a/f/x", "/a/f/f"] {
        let error = fs.info(path).await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound, "{path}");
    }
}

// spec: none
// Plan, 6.5: a listing longer than what is kept is read up to the file.
#[tokio::test]
async fn long_listings_are_not_kept() {
    let mut text = String::new();
    for i in 0..30_000 {
        text += &format!("-rw-r--r-- 1 u g {i} Jan 01 2020 {i:05}\r\n");
    }
    let behaviour = tree().listing("/a", text.as_bytes());
    let (fake, fs) = start(behaviour, &[("info_expiry_time", LONG)]).await;
    for i in [20, 29_999, 20] {
        assert_eq!(size(&fs, &format!("/a/{i:05}")).await, i);
    }
    assert_eq!(listings(&fake), 3);
}

// spec: none
// Plan, 6.5: a server with `MLST` is asked every time.
#[tokio::test]
async fn servers_with_mlst_are_always_asked() {
    let mut behaviour = Behaviour::default()
        .directory("/a")
        .file("/a/f", pattern(1, 3))
        .file("/a/x1", pattern(1, 4))
        .file("/a/x[1]", pattern(1, 5));
    // The answer for `x[1]` is about `x1`, so the parent is listed.
    behaviour.patterns = true;
    let (fake, fs) = start(behaviour, &[("info_expiry_time", LONG)]).await;
    for path in ["/a/f", "/a/x[1]"] {
        for len in [21, 22] {
            fake.set_file(path, pattern(1, len));
            assert_eq!(size(&fs, path).await, len as u64);
        }
    }
}
