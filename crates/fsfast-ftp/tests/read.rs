//! Reading files with [`FtpFileSystem`] from the server in `common`: the
//! bytes are right on every kind of server, and cost what they should.

// The helpers are test code as well; clippy.toml only covers the tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use common::{Behaviour, Early, Fake, pattern};
use fsfast_core::{ByteRange, ErrorKind, FileSystem, ReadHandle, ReadOptions, Value};
use fsfast_engine::reader::{CacheMode, FileReader, ReaderConfig};
use fsfast_ftp::FtpFileSystem;
use fsfast_testkit::ledger::gate;
use futures::future::join_all;

const MIB: usize = 1 << 20;
/// The slowest answers of a server that has latency. Reads that are started
/// together all arrive while the first waits for one.
const LATENCY: Duration = Duration::from_millis(40);

fn filesystem(fake: &Fake, connections: i64, timeout: f64) -> FtpFileSystem {
    let options = [
        ("host", Value::from("127.0.0.1")),
        ("port", Value::Int(fake.address.port().into())),
        ("username", Value::from("user")),
        ("password", Value::from(common::password())),
        ("connections", Value::Int(connections)),
        ("timeout", Value::Float(timeout)),
    ];
    let options = options.into_iter().map(|(k, v)| (k.to_owned(), v));
    FtpFileSystem::from_options(options.collect::<BTreeMap<_, _>>()).unwrap()
}

/// A server with `/f` of `len` bytes, its content, and a filesystem that has
/// one connection to it and may open `connections`.
async fn start(
    behaviour: Behaviour,
    len: usize,
    connections: i64,
) -> (Fake, FtpFileSystem, Vec<u8>) {
    start_impatient(behaviour, len, connections, 20.0).await
}

async fn start_impatient(
    mut behaviour: Behaviour,
    len: usize,
    connections: i64,
    timeout: f64,
) -> (Fake, FtpFileSystem, Vec<u8>) {
    let content = pattern(7, len);
    let once = std::mem::take(&mut behaviour.once);
    let behaviour = behaviour.file("/f", content.clone()).directory("/d");
    let fake = Fake::start(behaviour).await;
    let fs = filesystem(&fake, connections, timeout);
    fs.mkdir("/connected", false).await.unwrap();
    fake.take_commands();
    fake.arm(once);
    (fake, fs, content)
}

async fn open(fs: &FtpFileSystem) -> Arc<dyn ReadHandle> {
    fs.open_read("/f", &ReadOptions::default()).await.unwrap()
}

/// The commands with their number, without those of a login.
fn count(commands: &[String], verb: &str) -> usize {
    let is = |c: &&String| c.split(' ').next() == Some(verb);
    commands.iter().filter(is).count()
}

/// Wait for what happens in the background.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never happened: {what}");
}

/// `data` is `content[offset..][..len]`, as far as that exists.
#[track_caller]
fn check(content: &[u8], offset: usize, len: usize, data: &[u8]) {
    let end = (offset + len).min(content.len());
    let expected = &content[offset.min(end)..end];
    assert_eq!(data.len(), expected.len(), "length from {offset}");
    let wrong = data.iter().zip(expected).position(|(a, b)| a != b);
    assert_eq!(
        wrong, None,
        "position of the first wrong byte from {offset}"
    );
}

/// Servers that differ in how files are read from them.
fn servers() -> Vec<(&'static str, Behaviour)> {
    let plain = Behaviour::default;
    let no_rest = "211-x\r\n SIZE\r\n MLST type*;size*;modify*;\r\n211 End\r\n";
    vec![
        ("plain", plain()),
        (
            "ProFTPD",
            Behaviour {
                unix: true,
                ..plain()
            },
        ),
        ("LIST", plain().list_only()),
        ("no SIZE", plain().reply("SIZE", "502 what?\r\n")),
        ("SIZE fails", plain().reply("SIZE", "550 too much work\r\n")),
        ("no REST", plain().reply("REST", "502 what?\r\n")),
        ("REST not listed", plain().reply("FEAT", no_rest)),
        (
            "REST not listed, ProFTPD",
            Behaviour {
                unix: true,
                ..plain()
            }
            .reply("FEAT", no_rest),
        ),
        (
            "REST ignored",
            Behaviour {
                ignores_restart: true,
                ..plain()
            }
            .reply("FEAT", no_rest),
        ),
        (
            "neither",
            plain()
                .reply("REST", "500 what?\r\n")
                .reply("SIZE", "500 what?\r\n"),
        ),
        (
            "200 first",
            Behaviour {
                before_preliminary: b"200 ok\r\n".to_vec(),
                ..plain()
            },
        ),
        ("only PASV", plain().reply("EPSV", "500 what?\r\n")),
        (
            "slow",
            Behaviour {
                latency: Duration::from_millis(3),
                ..plain()
            },
        ),
    ]
}

// spec: RFC959:4.1.3:5, RFC959:5.3.1:14, RFC959:3.2:3, RFC959:3.2:8
// spec: RFC959:3.3:5, RFC959:3.3:6, RFC959:3.2:10, RFC959:3.4:2
// spec: RFC959:3.4.1:1, RFC959:3.4.1:3, RFC959:3.1.1.3:1, RFC959:3.1.1.3:2
// spec: RFC959:3.1.2.1:2, RFC959:3.2:2, RFC959:4.1.3:4, RFC959:4.2.2:4
// spec: RFC959:4.2.2:15, RFC959:5.2:10, RFC959:5.4:19, RFC1123:4.1.2.13:3
// spec: RFC959:6:4, RFC959:4.1.2:3, RFC4217:12.5:1
// RFC 959, 4.1.3 `RETR`: a copy of the file on a data connection of its own,
// whose end is the end of the file. Every byte value comes through.
#[tokio::test]
async fn a_whole_file_is_one_transfer() {
    let (fake, fs, content) = start(Behaviour::default(), 3 * MIB + 11, 4).await;
    assert!((0..=255).all(|byte| content.contains(&byte)));
    fake.set_file("/small", content[..1000].to_vec());
    fake.set_file("/empty", Vec::new());

    let data = fs.cat_file("/small", ByteRange::Full).await.unwrap();
    check(&content, 0, 1000, &data);
    let commands = fake.take_commands();
    assert_eq!(commands, ["EPSV", "RETR /small"]);
    gate("ftp.cat_file.small.commands", commands.len() as u64);
    gate(
        "ftp.cat_file.small.data_connections",
        fake.data_connections(),
    );

    let data = fs.cat_file("/f", ByteRange::Full).await.unwrap();
    check(&content, 0, usize::MAX >> 1, &data);
    let data = fs.cat_file("/empty", ByteRange::Full).await.unwrap();
    assert!(data.is_empty());
    assert_eq!(
        fake.take_commands(),
        ["EPSV", "RETR /f", "EPSV", "RETR /empty"]
    );
}

// spec: RFC959:3.2:13, RFC959:4.2.2:3, RFC959:4.2:12, RFC959:5.4:2
// RFC 959, 3.2: 226 and 250 both say that the file is complete, and 125 says
// the same as 150.
#[tokio::test]
async fn other_replies_for_a_complete_file() {
    let behaviour = Behaviour {
        preliminary: "125 already open\r\n",
        cuts: vec![(5000, "250 done\r\n"), (5000, "226 done\r\n")],
        ..Behaviour::default()
    };
    let (_, fs, content) = start(behaviour, 5000, 1).await;
    for _ in 0..2 {
        let data = fs.cat_file("/f", ByteRange::Full).await.unwrap();
        check(&content, 0, 5000, &data);
    }
}

// spec: RFC959:3.3:8, RFC959:3.2:12, RFC959:4.2.2:24, RFC959:4.2.2:25
// spec: RFC959:4.1.3:6, RFC959:5.2:13
// RFC 959, 3.3: a closed data connection does not say whether the file was
// complete, the reply does. Without a good one the file is read again.
#[tokio::test]
async fn a_whole_file_that_breaks_off_is_read_again() {
    for last in ["426 broken\r\n", "451 disk\r\n", "425 no\r\n", ""] {
        let cuts = vec![(3000, last), (0, last)];
        let behaviour = Behaviour {
            cuts,
            ..Behaviour::default()
        };
        let (fake, fs, content) = start_impatient(behaviour, 5000, 2, 0.5).await;
        let data = fs.cat_file("/f", ByteRange::Full).await.unwrap();
        check(&content, 0, 5000, &data);
        assert_eq!(count(&fake.take_commands(), "RETR"), 3, "{last:?}");
    }
    // And not for ever.
    let behaviour = Behaviour::default().reply("RETR", "425 no\r\n");
    let (fake, fs, _) = start(behaviour, 5000, 1).await;
    let error = fs.cat_file("/f", ByteRange::Full).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ConnectionFailed);
    assert_eq!(count(&fake.take_commands(), "RETR"), 5);
}

// spec: RFC3659:5.3:1, RFC3659:5.3:2, RFC3659:5.3:4, RFC3659:5.3:5
// spec: RFC3659:5.3:6, RFC3659:5.3:9, RFC3659:5.3:10, RFC3659:5.3:12
// spec: RFC3659:5.3:13, RFC3659:5.3:3, RFC3659:5.1:1, RFC3659:5.1:2
// spec: RFC3659:5.1:3, RFC959:4.1.3:3, RFC959:4.1.3:14, RFC959:4.1.3:15
// spec: RFC959:4.1.3:16, RFC959:3.5:3, RFC959:5.3.1:19, RFC959:5.3.2:6
// spec: RFC959:5.3.2:7, RFC959:5.4:17, RFC959:6:7, RFC3659:4.1:1
// spec: RFC3659:4.1:2, RFC3659:4:1
// RFC 3659, 5.3: `REST` with the decimal offset of the first byte, directly
// followed by `RETR`; none for the start of the file.
#[tokio::test]
async fn a_range_is_rest_and_retr() {
    let (fake, fs, content) = start(Behaviour::default(), 5000, 4).await;
    let data = fs.cat_file("/f", ByteRange::From(4003)).await.unwrap();
    check(&content, 4003, 997, &data);
    let commands = ["SIZE /f", "EPSV", "REST 4003", "RETR /f"];
    assert_eq!(fake.take_commands(), commands);

    // A filesystem of its own: the row is for a pool whose one connection
    // is free, and the last download's is still being given back.
    let (fake, fs, content) = start(Behaviour::default(), 5000, 4).await;
    let options = ReadOptions::default();
    let all = ByteRange::Bounded {
        start: 0,
        end: 9999,
    };
    let read = fs.read_range("/f", all, &options).await.unwrap();
    check(&content, 0, 5000, &read.data);
    assert_eq!((read.range, read.info.size), (0..5000, 5000));
    let commands = fake.take_commands();
    assert_eq!(commands, ["MLST /f", "SIZE /f", "EPSV", "RETR /f"]);
    gate("ftp.read_range.small.commands", commands.len() as u64);
}

// spec: RFC3659:4.2:3, RFC3659:4.2:4, RFC3659:4.2:2, RFC3659:5.3:17
// spec: RFC3659:5.4:3, RFC3659:4:2
// RFC 3659, 4.2: that `SIZE` is refused says nothing about the download, and
// 5.4: a server whose `REST` does not work does not list it. The bytes are
// the same on every server, for every way to ask for them.
#[tokio::test]
async fn ranges_on_every_server() {
    for (name, behaviour) in servers() {
        eprintln!("{name}");
        let (_, fs, content) = start(behaviour, 700_001, 2).await;
        let data = fs.cat_file("/f", ByteRange::Full).await.unwrap();
        check(&content, 0, 700_001, &data);
        let tail = fs.cat_file("/f", ByteRange::Suffix(77)).await.unwrap();
        check(&content, 699_924, 77, &tail);

        let handle = open(&fs).await;
        assert_eq!(handle.size(), 700_001);
        for (offset, len) in [
            (0, 1),
            (1, 4095),
            (4096, 100),
            (350_001, 10_000),
            (100, 5),
            (0, 700_001),
            (700_000, 1),
            (699_000, 5000),
            (700_001, 5),
            (1 << 40, 5),
        ] {
            let data = handle.read_at(offset as u64, len).await.unwrap();
            check(&content, offset, len, &data);
            let mut buffer = vec![0; len];
            let n = handle.read_at_into(offset as u64, &mut buffer).await;
            check(&content, offset, len, &buffer[..n.unwrap()]);
        }
        let ranges = [
            600_000..600_010,
            5..9,
            5..6,
            0..0,
            300_000..300_100,
            699_999..800_000,
        ];
        let data = handle.read_ranges(&ranges).await.unwrap();
        for (range, data) in ranges.iter().zip(data) {
            let len = (range.end - range.start) as usize;
            check(&content, range.start as usize, len, &data);
        }
        handle.close().await.unwrap();
        assert!(fs.info("/f").await.unwrap().is_file());
    }
}

// spec: RFC3659:4.2:1, RFC959:5.4:19
// `RETR` is refused with the same 550 for everything.
#[tokio::test]
async fn why_a_file_cannot_be_read() {
    for unix in [false, true] {
        let behaviour = Behaviour {
            unix,
            ..Behaviour::default()
        };
        let (_, fs, _) = start(behaviour, 10, 1).await;
        let part = ByteRange::Bounded { start: 1, end: 2 };
        for range in [ByteRange::Full, part] {
            for (path, kind) in [
                ("/none", ErrorKind::NotFound),
                ("/d", ErrorKind::IsADirectory),
                ("/", ErrorKind::IsADirectory),
            ] {
                let error = fs.cat_file(path, range).await.unwrap_err();
                assert_eq!((error.kind(), error.path()), (kind, Some(path)));
                let opened = fs.open_read(path, &ReadOptions::default()).await;
                assert_eq!(opened.unwrap_err().kind(), kind, "{path}");
            }
        }
    }
    let locked = Behaviour::default().reply("RETR", "550 Failed.\r\n");
    let (_, fs, _) = start(locked, 10, 1).await;
    for range in [ByteRange::Full, ByteRange::From(1)] {
        let error = fs.cat_file("/f", range).await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    }
}

// spec: RFC3659:7.5.7:3, RFC3659:7.5.7:4
// RFC 3659, 7.5.7: the size in `MLST` may be imprecise; who needs the exact
// one uses `SIZE`.
#[tokio::test]
async fn the_size_of_an_open_file_is_exact() {
    let mlst = "250-x\r\n type=file;size=400;modify=20261218214908; /f\r\n250 End\r\n";
    let (fake, fs, content) = start(Behaviour::default().reply("MLST", mlst), 5000, 4).await;
    let handle = open(&fs).await;
    assert_eq!((handle.size(), handle.info().size), (5000, 5000));
    let commands = fake.take_commands();
    assert_eq!(commands, ["MLST /f", "SIZE /f"]);
    gate("ftp.open_read.commands", commands.len() as u64);
    check(
        &content,
        4000,
        5000,
        &handle.read_at(4000, 5000).await.unwrap(),
    );

    // Without `SIZE`, bytes beyond the listed size must not go missing.
    for size in ["400", "0"] {
        let mlst = mlst.replace("400", size);
        let behaviour = Behaviour::default().reply("MLST", &mlst);
        let (_, fs, content) = start(behaviour.reply("SIZE", "502 no\r\n"), 5000, 4).await;
        let opened = fs.open_read("/f", &ReadOptions::default()).await;
        let error = opened.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::PreconditionFailed);
        assert!(
            error.message().contains(&format!(" {size} bytes")),
            "{error}"
        );
        let data = fs.cat_file("/f", ByteRange::Full).await.unwrap();
        check(&content, 0, 5000, &data);
    }
}

// spec: RFC3659:4.1:3, RFC3659:4.2:5
// RFC 3659, 4.1: digits and nothing else. 4.2: a 4yz is worth another try.
#[tokio::test]
async fn odd_answers_to_size() {
    let (fake, fs, _) = start(Behaviour::default().reply("SIZE", "213 many\r\n"), 10, 1).await;
    let error = fs.open_read("/f", &ReadOptions::default()).await;
    assert_eq!(error.unwrap_err().kind(), ErrorKind::Protocol);
    assert_eq!(count(&fake.take_commands(), "SIZE"), 1);
    let (_, fs, _) = start(Behaviour::default().once("SIZE", "450 busy\r\n"), 10, 1).await;
    assert_eq!(open(&fs).await.size(), 10);
}

// spec: none
// Nothing is asked for at or after the end (the testkit's `read_at` rules).
#[tokio::test]
async fn reads_past_the_end_send_nothing() {
    let (fake, fs, _) = start(Behaviour::default(), 5000, 1).await;
    let handle = open(&fs).await;
    fake.take_commands();
    for offset in [5000, 5100, u64::MAX / 2, u64::MAX] {
        assert!(handle.read_at(offset, 10).await.unwrap().is_empty());
        assert_eq!(handle.read_at_into(offset, &mut [0; 9]).await.unwrap(), 0);
    }
    assert!(handle.read_at(10, 0).await.unwrap().is_empty());
    assert!(fake.take_commands().is_empty());
}

// spec: none
// The reader asks for the parts of a large read and for its readahead with
// concurrent calls. However the caller reads, it is one pass over the file.
// On one thread the calls arrive in order. With more threads a later part may
// be the first (it is on a busy machine, if the server answers at once), and
// the parts before it are then a second download.
#[tokio::test]
async fn a_file_read_to_the_end_is_one_download() {
    let (fake, fs, content) = start(Behaviour::default(), 64 * MIB, 4).await;
    let before = fake.data_connections();
    let mut reader = FileReader::new(open(&fs).await, ReaderConfig::default());
    check(&content, 0, 64 * MIB, &reader.read(None).await.unwrap());
    let commands = fake.take_commands();
    assert_eq!(commands, ["MLST /f", "SIZE /f", "EPSV", "RETR /f"]);
    gate("ftp.reader.read_all_64mib.commands", commands.len() as u64);
    let connections = fake.data_connections() - before;
    gate("ftp.reader.read_all_64mib.data_connections", connections);
}

/// Reads a file of 24 MiB in pieces, with at most `most` downloads each time.
async fn read_in_pieces(most: u64) {
    let behaviour = Behaviour {
        latency: Duration::from_millis(5),
        ..Behaviour::default()
    };
    let (fake, fs, content) = start(behaviour, 24 * MIB, 4).await;
    for (mode, piece) in [
        (CacheMode::Readahead, 64 << 10),
        (CacheMode::Readahead, 5 * MIB),
        (CacheMode::None, 64 << 10),
    ] {
        let (downloads, bytes) = (fake.data_connections(), fake.data_bytes());
        let mut reader = FileReader::new(open(&fs).await, ReaderConfig::with_cache(mode));
        let mut at = 0;
        while at < content.len() {
            let data = reader.read(Some(piece)).await.unwrap();
            check(&content, at, piece, &data);
            at += data.len();
        }
        let downloads = fake.data_connections() - downloads;
        let bytes = fake.data_bytes() - bytes;
        eprintln!("{mode:?} {piece}: {downloads} downloads, {bytes} bytes");
        assert!(downloads <= most, "{mode:?} {piece}: {downloads} downloads");
    }
}

// spec: none
// The same in pieces, also on one thread.
#[tokio::test]
async fn a_file_read_in_pieces_is_one_pass() {
    read_in_pieces(1).await;
}

// spec: none
// With more threads the last part of a piece may run first. It takes the
// download and skips the parts before it, which then need another one. How
// often that happens is up to the machine; what must not happen is a download
// for every part.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_read_in_pieces_on_two_threads_shares_downloads() {
    read_in_pieces(12).await;
}

// spec: none
// Small reads that follow each other are one download.
#[tokio::test]
async fn small_reads_in_a_row_are_one_download() {
    let (fake, fs, content) = start(Behaviour::default(), 2 * MIB, 4).await;
    let handle = open(&fs).await;
    fake.take_commands();
    for at in (0..MIB).step_by(4096) {
        check(
            &content,
            at,
            4096,
            &handle.read_at(at as u64, 4096).await.unwrap(),
        );
    }
    let commands = fake.take_commands();
    let downloads = count(&commands, "RETR") as u64;
    gate("ftp.read_at.4k_in_a_row.downloads", downloads);
}

// spec: none
// The parts of a read find one stream in whatever order they arrive.
#[tokio::test]
async fn parts_in_any_order_share_a_download() {
    let behaviour = Behaviour {
        latency: LATENCY,
        ..Behaviour::default()
    };
    let (fake, fs, content) = start(behaviour, 8 * MIB, 4).await;
    for order in [
        [0, 1, 2, 3],
        [3, 2, 1, 0],
        [2, 0, 3, 1],
        [3, 0, 2, 1],
        [1, 3, 0, 2],
    ] {
        let handle = open(&fs).await;
        fake.take_commands();
        let parts = order.map(|part| {
            let (handle, at) = (handle.clone(), MIB + part * MIB);
            async move { (at, handle.read_at(at as u64, MIB).await.unwrap()) }
        });
        for (at, data) in join_all(parts).await {
            check(&content, at, MIB, &data);
        }
        let commands = fake.take_commands();
        let start = format!("REST {MIB}");
        assert_eq!(commands, ["EPSV", start.as_str(), "RETR /f"], "{order:?}");
    }
}

// spec: none
// A read that is given up leaves a gap, which the stream skips for those
// after it. A read too far away for that has a download of its own.
#[tokio::test]
async fn gaps_are_skipped_up_to_a_limit() {
    let behaviour = Behaviour {
        latency: LATENCY,
        ..Behaviour::default()
    };
    let (fake, fs, content) = start(behaviour, 24 * MIB, 4).await;
    let handle = open(&fs).await;
    fake.take_commands();
    let read = |at: usize| {
        let handle = handle.clone();
        tokio::spawn(async move { handle.read_at(at as u64, MIB).await.unwrap() })
    };
    let (a, b, c) = (read(0), read(MIB), read(2 * MIB));
    let far = read(20 * MIB);
    tokio::time::sleep(LATENCY / 4).await;
    b.abort();
    check(&content, 0, MIB, &a.await.unwrap());
    check(&content, 2 * MIB, MIB, &c.await.unwrap());
    check(&content, 20 * MIB, MIB, &far.await.unwrap());
    let commands = fake.take_commands();
    assert_eq!(count(&commands, "RETR"), 2, "{commands:?}");
    assert_eq!(count(&commands, "REST"), 1, "{commands:?}");
}

// spec: none
// A large read some way ahead of a download at work waits for it: what lies
// between is about to be asked for, as by a reader that reads ahead.
#[tokio::test]
async fn a_large_read_ahead_waits_for_the_download() {
    let behaviour = Behaviour {
        latency: LATENCY,
        ..Behaviour::default()
    };
    let (fake, fs, content) = start(behaviour, 24 * MIB, 4).await;
    let handle = open(&fs).await;
    fake.take_commands();
    let read = |at: usize| {
        let handle = handle.clone();
        tokio::spawn(async move { handle.read_at(at as u64, MIB).await.unwrap() })
    };
    let near = read(0);
    tokio::time::sleep(LATENCY / 4).await;
    let ahead = read(7 * MIB);
    tokio::time::sleep(LATENCY / 4).await;
    let between = [1, 2, 3, 4, 5, 6].map(|i| (i, read(i * MIB)));
    for (i, part) in between.into_iter().chain([(0, near), (7, ahead)]) {
        check(&content, i * MIB, MIB, &part.await.unwrap());
    }
    let commands = fake.take_commands();
    assert_eq!(count(&commands, "RETR"), 1, "{commands:?}");
}

// spec: none
// The parts of a block come in any order, also to a download that is parked:
// the later part does not make it skip the earlier one.
#[tokio::test]
async fn a_parked_download_waits_for_the_earlier_parts() {
    let (fake, fs, content) = start(Behaviour::default(), 8 * MIB, 4).await;
    let handle = open(&fs).await;
    check(&content, 0, MIB, &handle.read_at(0, MIB).await.unwrap());
    fake.take_commands();
    let read = |at: usize| {
        let handle = handle.clone();
        tokio::spawn(async move { handle.read_at(at as u64, MIB).await.unwrap() })
    };
    let (later, earlier) = (read(2 * MIB), read(MIB));
    check(&content, 2 * MIB, MIB, &later.await.unwrap());
    check(&content, MIB, MIB, &earlier.await.unwrap());
    let commands = fake.take_commands();
    assert!(commands.is_empty(), "{commands:?}");
}

// spec: none
// The reads that wait are not lost with the one that started the download,
// nor with the one that has its turn.
#[tokio::test]
async fn a_cancelled_read_does_not_take_others_with_it() {
    for wait in [LATENCY / 4, LATENCY * 5 / 2, LATENCY * 7 / 2] {
        let behaviour = Behaviour {
            latency: LATENCY,
            ..Behaviour::default()
        };
        let (_, fs, content) = start(behaviour, 8 * MIB, 2).await;
        let handle = open(&fs).await;
        let first = tokio::spawn({
            let handle = handle.clone();
            async move { handle.read_at(0, 2 * MIB).await }
        });
        tokio::time::sleep(LATENCY / 8).await;
        let second = tokio::spawn({
            let handle = handle.clone();
            async move { handle.read_at(2 * MIB as u64, MIB).await.unwrap() }
        });
        tokio::time::sleep(wait).await;
        first.abort();
        check(&content, 2 * MIB, MIB, &second.await.unwrap());
    }
}

// spec: none
// A download goes on with the next read without a command, and gives way to
// an operation that needs its connection, at the cost of one `ABOR`.
#[tokio::test]
async fn a_parked_download_goes_on_or_gives_way() {
    let (fake, fs, content) = start(Behaviour::default(), 4 * MIB, 1).await;
    let handle = open(&fs).await;
    check(&content, 0, MIB, &handle.read_at(0, MIB).await.unwrap());
    fake.take_commands();
    check(
        &content,
        MIB,
        MIB,
        &handle.read_at(MIB as u64, MIB).await.unwrap(),
    );
    // A little further on.
    let at = 2 * MIB + 5000;
    check(
        &content,
        at,
        10,
        &handle.read_at(at as u64, 10).await.unwrap(),
    );
    assert!(fake.take_commands().is_empty());

    assert!(fs.info("/d").await.unwrap().is_dir());
    let commands = fake.take_commands();
    assert_eq!(commands, ["ABOR", "MLST /d"]);
    gate(
        "ftp.info.evicts_parked_stream.commands",
        commands.len() as u64,
    );
    // The file does not notice.
    let at = at + 10;
    check(
        &content,
        at,
        10,
        &handle.read_at(at as u64, 10).await.unwrap(),
    );
}

// spec: none
// A download nobody reads does not stay: after a second, when the file is
// closed, and when it is dropped without that.
#[tokio::test]
async fn a_parked_download_ends() {
    let (fake, fs, _) = start(Behaviour::default(), 4 * MIB, 4).await;
    for how in ["time", "close", "drop"] {
        let handle = open(&fs).await;
        fake.take_commands();
        handle.read_at(0, MIB).await.unwrap();
        let mut commands = fake.take_commands();
        assert_eq!(commands, ["EPSV", "RETR /f"], "{how}");
        match how {
            "time" => {}
            "close" => handle.close().await.unwrap(),
            _ => drop(handle),
        }
        until("ABOR", || {
            commands.extend(fake.take_commands());
            commands.len() == 3
        })
        .await;
        assert_eq!(commands[2], "ABOR", "{how}");
        if how == "close" {
            gate(
                "ftp.read_at.first_part_then_close.commands",
                commands.len() as u64,
            );
        }
    }
    assert_eq!(fake.most().0, 1);
}

// spec: none
// Reads all over a file share the connections that are allowed, and use
// them all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scattered_reads_use_all_connections() {
    let behaviour = Behaviour {
        latency: Duration::from_millis(10),
        ..Behaviour::default()
    };
    let (fake, fs, content) = start(behaviour, 64 * MIB, 4).await;
    let handle = open(&fs).await;
    let reads = (0..16).map(|i| {
        let (handle, at) = (handle.clone(), (i * 7 % 16) * 4 * MIB + 3);
        async move { (at, handle.read_at(at as u64, 5000).await.unwrap()) }
    });
    for (at, data) in join_all(reads).await {
        check(&content, at, 5000, &data);
    }
    let (connections, downloads) = fake.most();
    assert_eq!(connections, 4, "at a time");
    // How many of them overlap depends on the load of the machine.
    assert!((2..=4).contains(&downloads), "{downloads} at a time");
}

// spec: none
// What a small read somewhere in a large file costs, also in bytes that the
// server sends in vain.
#[tokio::test]
async fn the_cost_of_a_random_read() {
    let (fake, fs, content) = start(Behaviour::default(), 64 * MIB, 4).await;
    let handle = open(&fs).await;
    fake.take_commands();
    let (mut reads, mut most) = (0, 0);
    for i in 0..100 {
        // 37 and 59 have no common factor: never near the one before.
        let at = (i * 37 % 59 + 1) * MIB + i * 13;
        let before = fake.data_bytes();
        check(
            &content,
            at,
            4096,
            &handle.read_at(at as u64, 4096).await.unwrap(),
        );
        reads += 1;
        // Until the server cannot send any more.
        let mut sent = fake.data_bytes();
        loop {
            tokio::time::sleep(Duration::from_millis(3)).await;
            let now = fake.data_bytes();
            if now == std::mem::replace(&mut sent, now) {
                break;
            }
        }
        most = most.max(sent - before);
    }
    handle.close().await.unwrap();
    let mut commands = Vec::new();
    until("ABOR", || {
        commands.extend(fake.take_commands());
        count(&commands, "ABOR") == reads
    })
    .await;
    let all = ["EPSV", "REST", "RETR", "ABOR"].map(|verb| count(&commands, verb));
    assert_eq!(all, [reads; 4]);
    gate("ftp.read_at.random.commands_per_read", all.len() as u64);
    eprintln!("at most {most} bytes sent for a read of 4096");
    gate(
        "ftp.read_at.random_4k.server_bytes_per_read",
        most.div_ceil(256 << 10),
    );
}

// spec: RFC959:4.2.2:25, RFC959:5.2:15
// A read goes on from the last byte it got, and so do those behind it.
#[tokio::test]
async fn a_read_that_breaks_off_goes_on_from_there() {
    for last in ["426 broken\r\n", "451 disk\r\n", ""] {
        let behaviour = Behaviour {
            cuts: vec![(MIB + 500, last), (100, last)],
            ..Behaviour::default()
        };
        let (fake, fs, content) = start_impatient(behaviour, 4 * MIB, 4, 0.5).await;
        let handle = open(&fs).await;
        fake.take_commands();
        let parts = [0, 1, 2].map(|i| handle.read_at(i * MIB as u64, MIB));
        for (i, data) in join_all(parts).await.into_iter().enumerate() {
            check(&content, i * MIB, MIB, &data.unwrap());
        }
        let commands = fake.take_commands();
        let rest = format!("REST {}", MIB + 500);
        assert!(commands.contains(&rest), "{commands:?}");
    }
}

// spec: RFC3659:5.3:18, RFC3659:5.3:19, RFC1123:4.1.3.4:4, RFC1123:4.1.2.13:6
// RFC 3659, 5.3: a start beyond the end is refused with `RETR` (554 on
// ProFTPD) or gives nothing (vsftpd). Either way bytes are missing that were
// there when the file was opened.
#[tokio::test]
async fn a_file_that_became_shorter_is_an_error() {
    for unix in [false, true] {
        let behaviour = Behaviour {
            unix,
            ..Behaviour::default()
        };
        let (fake, fs, content) = start(behaviour, 5000, 1).await;
        let handle = open(&fs).await;
        fake.set_file("/f", content[..1000].to_vec());
        for offset in [0, 999, 2000] {
            let error = handle.read_at(offset, 3000).await.unwrap_err();
            assert_eq!(error.kind(), ErrorKind::PreconditionFailed, "{error}");
            assert!(error.message().contains("had 5000 bytes"), "{error}");
        }
        check(&content, 10, 990, &handle.read_at(10, 990).await.unwrap());
        fs.rm_file("/f").await.unwrap();
        let error = handle.read_at(0, 10).await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
    }
}

// spec: RFC3659:5.3:17
// RFC 3659, 5.3: an error to `REST` means that there is none. It is asked
// once, and the start of the file is read in vain as long as that is little.
#[tokio::test]
async fn without_rest_the_start_is_skipped() {
    let behaviour = Behaviour::default().reply("REST", "502 what?\r\n");
    let (fake, fs, content) = start(behaviour, 20 * MIB, 1).await;
    for _ in 0..2 {
        let handle = open(&fs).await;
        check(
            &content,
            3 * MIB,
            10,
            &handle.read_at(3 * MIB as u64, 10).await.unwrap(),
        );
    }
    let error = open(&fs)
        .await
        .read_at(17 * MIB as u64, 10)
        .await
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unsupported);
    assert_eq!(count(&fake.take_commands(), "REST"), 1);
}

// spec: RFC1123:4.1.3.4:5
// RFC 1123, 4.1.3.4: 555 in place of the 150 after a `REST`.
#[tokio::test]
async fn retr_refused_after_rest() {
    let behaviour = Behaviour::default().reply("RETR", "555 no\r\n");
    let (_, fs, _) = start(behaviour, 5000, 1).await;
    let error = open(&fs).await.read_at(10, 10).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unsupported);
}

// spec: RFC959:5.2:14
// Ending a download early leaves replies behind, and no operation may take
// them for its own: the two files differ in size, so it would show.
#[tokio::test]
async fn the_next_operation_gets_its_own_reply() {
    for early in [
        Early::TwoReplies,
        Early::OnlyAfterAbort,
        Early::AbortFirst,
        Early::OtherCode,
        Early::AlreadyComplete,
        Early::ThreeReplies,
        Early::OneReply,
        Early::Hangup,
    ] {
        let behaviour = Behaviour {
            early,
            ..Behaviour::default()
        };
        let (fake, fs, content) = start_impatient(behaviour, 4 * MIB, 1, 1.0).await;
        fake.set_file("/g", vec![1; 77]);
        for round in 0..3 {
            let handle = open(&fs).await;
            let at = round * 1_000_003;
            check(
                &content,
                at,
                100,
                &handle.read_at(at as u64, 100).await.unwrap(),
            );
            // Where a reply never comes, the connection is free only after
            // the timeout, which the wait for it must be able to outlast.
            let size = fs.info("/g").await;
            let size = match size {
                Err(e) if early == Early::OneReply => {
                    assert_eq!(e.kind(), ErrorKind::Timeout);
                    fs.info("/g").await
                }
                size => size,
            };
            assert_eq!(size.unwrap().size, 77, "{early:?}");
        }
    }
}

// spec: none
// Reads of every size in every order, many of them given up, with one
// connection and with three. Whatever is returned is right, and afterwards
// no connection is lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_in_a_muddle() {
    for connections in [1, 3] {
        let (fake, fs, content) = start(Behaviour::default(), 12 * MIB, connections).await;
        let content = Arc::new(content);
        let handle = open(&fs).await;
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut random = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        let mut tasks = Vec::new();
        let mut at = 0;
        for i in 0..400 {
            // Mostly on from the last one.
            if random(5) == 0 {
                at = random(content.len());
            }
            let len = [10, 4096, 100_000, MIB][random(4)];
            let (handle, content) = (handle.clone(), content.clone());
            tasks.push((
                random(4) == 0,
                tokio::spawn(async move {
                    let data = handle.read_at(at as u64, len).await.unwrap();
                    check(&content, at, len, &data);
                }),
            ));
            at += len;
            if i % 8 == 7 {
                for (cancel, task) in tasks.drain(..) {
                    match cancel {
                        true => task.abort(),
                        false => task.await.unwrap(),
                    }
                }
            }
        }
        drop(handle);
        assert_eq!(fs.info("/f").await.unwrap().size, 12 * MIB as u64);
        assert!(
            fake.most().0 <= connections as usize + 1,
            "{:?}",
            fake.most()
        );
    }
}

// spec: none
// `get_file` is one `RETR` to the end of the file, without `MLST` or `SIZE`.
// A file that is not there, or a directory, leaves no local file.
#[tokio::test]
async fn get_file_is_one_transfer() {
    let (fake, fs, content) = start(Behaviour::default(), 3 * MIB + 11, 4).await;
    let local = scratch("one");
    fs.get_file("/f", &local).await.unwrap();
    assert!(std::fs::read(&local).unwrap() == content);
    let commands = fake.take_commands();
    assert_eq!(commands, ["EPSV", "RETR /f"]);
    gate("ftp.get_file.commands", commands.len() as u64);
    std::fs::remove_file(&local).unwrap();
    for (path, kind) in [
        ("/none", ErrorKind::NotFound),
        ("/d", ErrorKind::IsADirectory),
    ] {
        let error = fs.get_file(path, &local).await.unwrap_err();
        assert_eq!(error.kind(), kind, "{error}");
        assert!(!local.exists(), "{path}");
    }
}

// spec: RFC959:3.3:8, RFC959:4.2.2:25
// A download that breaks off goes on from the last byte received, with
// `REST`; one that never gets through leaves no local file.
#[tokio::test]
async fn get_file_that_breaks_off_goes_on_from_there() {
    for (last, kept) in [
        ("426 broken\r\n", MIB + 500),
        ("", MIB + 500),
        ("451 disk\r\n", 0),
    ] {
        let behaviour = Behaviour {
            cuts: vec![(kept, last)],
            ..Behaviour::default()
        };
        let (fake, fs, content) = start_impatient(behaviour, 4 * MIB, 2, 0.5).await;
        let local = scratch("resume");
        fs.get_file("/f", &local).await.unwrap();
        assert!(std::fs::read(&local).unwrap() == content, "{last:?}");
        let commands = fake.take_commands();
        let resumed = commands.contains(&format!("REST {kept}"));
        assert_eq!(resumed, kept > 0, "{commands:?}");
        std::fs::remove_file(&local).unwrap();
    }
    let behaviour = Behaviour::default().reply("RETR", "425 no\r\n");
    let (_, fs, _) = start(behaviour, 5000, 1).await;
    let local = scratch("never");
    let error = fs.get_file("/f", &local).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ConnectionFailed, "{error}");
    assert!(!local.exists());
}

// spec: none
// The size in `(N bytes)` of a 150 (vsftpd, ProFTPD) is not proof, but fewer
// bytes than that are looked into: `SIZE` says whether the file changed or
// the data was cut and the server did not notice.
#[tokio::test]
async fn fewer_bytes_than_the_150_spoke_of_are_not_believed() {
    let behaviour = Behaviour {
        preliminary: "150 Opening data connection for /f (5000 bytes).\r\n",
        cuts: vec![(3000, "226 done\r\n"), (3000, "226 done\r\n")],
        ..Behaviour::default()
    };
    let (fake, fs, content) = start(behaviour, 5000, 1).await;
    let data = fs.cat_file("/f", ByteRange::Full).await.unwrap();
    check(&content, 0, 5000, &data);
    assert_eq!(count(&fake.take_commands(), "SIZE"), 2);
    fake.arm(Vec::new());

    // A file that really has fewer is taken as it is.
    let behaviour = Behaviour {
        preliminary: "150 Opening data connection for /f (9000 bytes)\r\n",
        ..Behaviour::default()
    };
    let (fake, fs, content) = start(behaviour, 5000, 1).await;
    let local = scratch("shrunk");
    fs.get_file("/f", &local).await.unwrap();
    assert!(std::fs::read(&local).unwrap() == content);
    assert_eq!(count(&fake.take_commands(), "SIZE"), 1);
    std::fs::remove_file(&local).unwrap();
}

// spec: none
// A download that fails leaves the local file that was there as it was.
#[tokio::test]
async fn a_failed_get_file_keeps_the_old_local_file() {
    for behaviour in [
        Behaviour::default().reply("RETR", "425 no\r\n"),
        Behaviour {
            cuts: vec![(3000, "553 no\r\n")],
            ..Behaviour::default()
        },
    ] {
        let (_, fs, _) = start(behaviour, 5000, 1).await;
        let dir = scratch("kept");
        std::fs::create_dir(&dir).unwrap();
        let local = dir.join("f");
        std::fs::write(&local, b"old").unwrap();
        fs.get_file("/f", &local).await.unwrap_err();
        assert_eq!(std::fs::read(&local).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// A path for a downloaded file.
fn scratch(name: &str) -> std::path::PathBuf {
    let tag = format!("fsfast-ftp-test-{}-{name}", std::process::id());
    std::env::temp_dir().join(tag)
}
