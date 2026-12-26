//! The pool of control connections: how many there are, what keeps them
//! open, what happens when a server has had enough, and how long anything is
//! waited for.

// The helpers are test code as well; clippy.toml only covers the tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use common::{Behaviour, Fake, pattern};
use fsfast_core::{
    ByteRange, ErrorKind, FileSystem, Options, ReadOptions, Value, WriteMode, WriteOptions,
};
use fsfast_ftp::{FtpConfig, FtpFileSystem};
use futures::future::join_all;

fn filesystem(fake: &Fake, more: &[(&str, Value)]) -> FtpFileSystem {
    FtpFileSystem::from_options(options(fake, more)).unwrap()
}

fn options(fake: &Fake, more: &[(&str, Value)]) -> Options {
    let mut all: Options = BTreeMap::from([
        ("host".to_owned(), Value::from("127.0.0.1")),
        ("port".to_owned(), Value::Int(fake.address.port().into())),
        ("username".to_owned(), Value::from("user")),
        ("password".to_owned(), Value::from(common::password())),
    ]);
    all.extend(more.iter().map(|(k, v)| (k.to_string(), v.clone())));
    all
}

fn tree() -> Behaviour {
    Behaviour::default()
        .directory("/a")
        .file("/a/f", pattern(1, 3))
        .file("/a/big", pattern(2, 4 << 20))
}

fn connections(n: i64) -> (&'static str, Value) {
    ("connections", Value::Int(n))
}

fn seconds(name: &'static str, value: f64) -> (&'static str, Value) {
    (name, Value::Float(value))
}

/// Wait until `done`, a second at most.
async fn eventually(mut done: impl FnMut() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("not reached");
}

async fn many_operations(fs: &FtpFileSystem) {
    let writes = (0..8).map(|i| async move {
        let path = format!("/a/n{i}");
        let data = Bytes::from(pattern(i, 100_000));
        fs.pipe_file(&path, data.clone(), &WriteOptions::default())
            .await?;
        let back = fs.cat_file(&path, ByteRange::Full).await?;
        assert!(back == data);
        Ok::<_, fsfast_core::Error>(())
    });
    for result in join_all(writes).await {
        result.unwrap();
    }
}

// spec: none
// A server that allows two connections per client (vsftpd `max_per_ip`
// answers the next greeting with a 421): the pool makes do with two, asks no
// further, and tries again later.
#[tokio::test]
async fn the_pool_makes_do_with_what_the_server_allows() {
    let mut behaviour = tree();
    behaviour.max_sessions = Some(2);
    let fake = Fake::start(behaviour).await;
    let mut config = FtpConfig::from_options(options(
        &fake,
        &[connections(4), seconds("keepalive_interval", 0.0)],
    ))
    .unwrap();
    config.backoff = Duration::from_secs(2);
    let fs = FtpFileSystem::new(config);
    fs.info("/a/f").await.unwrap();
    many_operations(&fs).await;
    let turned_away = fake.refusals();
    assert!((1..=3).contains(&turned_away), "{turned_away}");
    many_operations(&fs).await;
    assert_eq!(fake.refusals(), turned_away, "asked again at once");
    assert_eq!(fake.most().0, 2);

    tokio::time::sleep(Duration::from_millis(2100)).await;
    many_operations(&fs).await;
    assert!(fake.refusals() > turned_away, "never tried again");
}

// spec: none
// The first connection has nothing to make do with.
#[tokio::test]
async fn a_server_that_takes_nobody() {
    let mut behaviour = tree();
    behaviour.max_sessions = Some(0);
    let fake = Fake::start(behaviour).await;
    let fs = filesystem(&fake, &[]);
    let error = fs.info("/a/f").await.unwrap_err();
    assert!(error.to_string().contains("421"), "{error}");
}

// spec: none
// Write handles hold their connections. Who finds none free is told so after
// `timeout`, with the number and what holds them.
#[tokio::test]
async fn write_handles_hold_their_connections() {
    let fake = Fake::start(tree()).await;
    let fs = filesystem(&fake, &[connections(1), seconds("timeout", 0.3)]);
    let options = WriteOptions::default();
    let mut writer = fs.open_write("/a/new", &options).await.unwrap();
    writer.write(Bytes::from_static(b"x")).await.unwrap();

    let error = fs.open_write("/a/other", &options).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Timeout);
    let error = fs.cat_file("/a/f", ByteRange::Full).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Timeout);
    let message = error.to_string();
    assert!(message.contains("all 1 connections"), "{message}");
    assert!(message.contains("write handles"), "{message}");

    // An append takes a connection only for its `APPE`.
    let append = WriteOptions::default().with_mode(WriteMode::Append);
    let mut appender = fs.open_write("/a/f", &append).await.unwrap();
    appender.write(Bytes::from_static(b"y")).await.unwrap();

    writer.close().await.unwrap();
    appender.close().await.unwrap();
    assert_eq!(fake.content("/a/new"), b"x");
    assert_eq!(fake.most().0, 1);
}

// spec: RFC959:4.1.3:44, RFC959:4.1.3:45, RFC959:5.3.1:33, RFC959:5.4:28
// spec: RFC1123:4.1.3.2:1
// RFC 959, 4.1.3: `NOOP` asks for nothing but an OK. Idle connections are
// sent one, so that neither the server's idle timeout (RFC 1123, 4.1.3.2)
// nor a box on the way closes them.
#[tokio::test]
async fn idle_connections_are_kept_alive() {
    let fake = Fake::start(tree()).await;
    let fs = filesystem(&fake, &[seconds("keepalive_interval", 0.05)]);
    fs.info("/a/f").await.unwrap();
    fake.take_commands();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let sent = fake.take_commands();
    assert!(sent.len() >= 2, "{sent:?}");
    assert!(sent.iter().all(|c| c == "NOOP"), "{sent:?}");
    fs.info("/a/f").await.unwrap();
    assert_eq!(fake.sessions(), 1);

    // Anything but an OK: the connection is replaced.
    fake.arm(vec![("NOOP", "421 closing\r\n")]);
    eventually(|| fake.is_spent() && fake.sessions() == 0).await;
    assert_eq!(fs.info("/a/f").await.unwrap().size, 3);
    assert_eq!(fake.sessions(), 1);
}

// spec: none
// Not while a connection is in use, and not at all with an interval of 0.
#[tokio::test]
async fn no_noop_where_none_belongs() {
    let fake = Fake::start(tree()).await;
    let fs = filesystem(
        &fake,
        &[connections(1), seconds("keepalive_interval", 0.05)],
    );
    let options = WriteOptions::default();
    let mut writer = fs.open_write("/a/new", &options).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    writer.close().await.unwrap();
    assert!(!fake.take_commands().iter().any(|c| c == "NOOP"));

    let fake = Fake::start(tree()).await;
    let fs = filesystem(&fake, &[seconds("keepalive_interval", 0.0)]);
    fs.info("/a/f").await.unwrap();
    fake.take_commands();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(fake.take_commands().is_empty());
}

// spec: RFC959:4.1.1:16, RFC959:4.1.1:17, RFC959:4.2.2:13, RFC959:5.2:4
// spec: RFC959:5.3.1:7, RFC959:5.4:14
// `close` says `QUIT` on every connection that owes nothing and waits for the
// 221; parked downloads are ended first. A connection with a transfer under
// way is left alone, and says it when the transfer is over.
#[tokio::test]
async fn closing_says_goodbye() {
    let fake = Fake::start(tree()).await;
    let fs = filesystem(&fake, &[connections(2)]);
    let options = ReadOptions::default();
    let handle = fs.open_read("/a/big", &options).await.unwrap();
    handle.read_at(0, 10).await.unwrap();
    let mut writer = fs
        .open_write("/a/new", &WriteOptions::default())
        .await
        .unwrap();
    fake.take_commands();

    fs.close().await.unwrap();
    let sent = fake.take_commands();
    assert_eq!(sent, ["ABOR", "QUIT"], "the parked download");
    assert_eq!(fake.goodbyes(), 1);
    eventually(|| fake.sessions() == 1).await;

    writer.close().await.unwrap();
    eventually(|| fake.goodbyes() == 2).await;
    eventually(|| fake.sessions() == 0).await;
}

// spec: RFC959:3.2:11, RFC959:4.1.1:19
// RFC 959, 3.2 and 4.1.1: closing the control connection ends what it was
// doing. A connection that owes a reply is closed, never used again.
#[tokio::test]
async fn a_connection_that_owes_a_reply_is_closed() {
    let fake = Fake::start(tree().reply("SIZE", "")).await;
    let fs = filesystem(&fake, &[seconds("timeout", 0.1)]);
    let error = fs.cat_file("/a/f", ByteRange::From(1)).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Timeout);
    eventually(|| fake.sessions() == 0).await;
}

// spec: RFC1123:4.1.3.2:3
// Every wait ends: for the greeting, for a reply, for data.
#[tokio::test]
async fn nothing_is_waited_for_without_end() {
    for behaviour in [
        {
            let mut silent = tree();
            silent.greeting = Vec::new();
            silent
        },
        tree().reply("MLST", ""),
        tree().reply("RETR", "150 and then nothing\r\n"),
    ] {
        let fake = Fake::start(behaviour).await;
        let fs = filesystem(&fake, &[seconds("timeout", 0.1)]);
        let read = async {
            fs.info("/a/f").await?;
            fs.cat_file("/a/f", ByteRange::Full).await
        };
        let result = tokio::time::timeout(Duration::from_secs(20), read).await;
        let error = result.expect("still waiting").unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Timeout, "{error}");
    }
}

// spec: RFC1123:4.1.2.11:9, RFC1123:4.1.2.11:5, RFC959:4.2.2:23
// spec: RFC959:4.2.1:1, RFC959:4.2:22, RFC1123:4.1.2.11:10
// A 421 is a 4yz like any other (RFC 1123, 4.1.2.11): tried again, on a new
// connection once the server has closed this one. A 5yz is final.
#[tokio::test]
async fn transient_and_final_replies() {
    for reply in ["421 closing\r\n", "450 busy\r\n", "451 local\r\n"] {
        let fake = Fake::start(tree()).await;
        let fs = filesystem(&fake, &[connections(1)]);
        fs.info("/a/f").await.unwrap();
        fake.arm(vec![("MLST", reply)]);
        assert_eq!(fs.info("/a/f").await.unwrap().size, 3, "{reply}");
        assert!(fake.is_spent());
    }
    let fake = Fake::start(tree()).await;
    let fs = filesystem(&fake, &[]);
    fs.info("/a/f").await.unwrap();
    fake.take_commands();
    fake.arm(vec![("MLST", "530 no\r\n")]);
    fs.info("/a/f").await.unwrap_err();
    assert_eq!(fake.take_commands(), ["MLST /a/f"]);

    // The server says why and closes; the next operation notices.
    let mut behaviour = tree();
    behaviour.last_words = Some(("MLST", b"421 idle too long\r\n".to_vec()));
    let fake = Fake::start(behaviour).await;
    let fs = filesystem(&fake, &[]);
    for _ in 0..3 {
        assert_eq!(fs.info("/a/f").await.unwrap().size, 3);
        eventually(|| fake.sessions() == 0).await;
    }
}

// spec: RFC959:5.1:1
// The minimum implementation of RFC 959, 5.1 has no passive mode, which this
// client cannot do without.
#[tokio::test]
async fn a_server_with_the_minimum_only() {
    let behaviour = tree()
        .reply("FEAT", "502 no\r\n")
        .reply("MLST", "502 no\r\n")
        .reply("EPSV", "502 no\r\n")
        .reply("PASV", "502 no\r\n");
    let fake = Fake::start(behaviour).await;
    let fs = filesystem(&fake, &[]);
    let error = fs.cat_file("/a/f", ByteRange::Full).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unsupported, "{error}");
}

// spec: none
// Downloads and uploads at once on as many connections as allowed, never
// more.
#[tokio::test]
async fn the_limit_holds() {
    let fake = Fake::start(tree()).await;
    let fs = Arc::new(filesystem(&fake, &[connections(3)]));
    many_operations(&fs).await;
    many_operations(&fs).await;
    assert_eq!(fake.most().0, 3);
}
