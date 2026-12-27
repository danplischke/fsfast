//! Explicit TLS against the server in `common`: what is said in the clear,
//! which certificates are accepted, and that data connections resume the
//! session of their control connection.

// The helpers are test code as well; clippy.toml only covers the tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use bytes::Bytes;
use common::{Behaviour, Fake, Handshake, Secured, ca_file, certs, pattern};
use fsfast_core::{
    ByteRange, Detail, Error, ErrorKind, FileSystem, Options, ReadOptions, Value, WriteOptions,
};
use fsfast_ftp::FtpFileSystem;
use futures::future::join_all;
use tokio_rustls::rustls::{self, ProtocolVersion};

static ONLY_TLS13: &[&rustls::SupportedProtocolVersion] = &[&rustls::version::TLS13];

fn options(fake: &Fake, more: &[(&str, Value)]) -> Options {
    let mut all: Options = BTreeMap::from([
        ("host".to_owned(), Value::from("127.0.0.1")),
        ("port".to_owned(), Value::Int(fake.address.port().into())),
        ("username".to_owned(), Value::from("user")),
        ("password".to_owned(), Value::from(common::password())),
        ("tls".to_owned(), Value::Bool(true)),
        ("ca_bundle".to_owned(), Value::from(ca_file())),
        ("timeout".to_owned(), Value::Int(10)),
    ]);
    all.extend(more.iter().map(|(k, v)| (k.to_string(), v.clone())));
    all
}

fn filesystem(fake: &Fake, more: &[(&str, Value)]) -> FtpFileSystem {
    FtpFileSystem::from_options(options(fake, more)).unwrap()
}

fn tree() -> Behaviour {
    Behaviour::default()
        .directory("/a")
        .file("/a/f", pattern(1, 3))
        .file("/a/big", pattern(2, 3 << 20))
        .tls(Secured::default())
}

fn one() -> (&'static str, Value) {
    ("connections", Value::Int(1))
}

fn tls13() -> (&'static str, Value) {
    ("tls_max_version", Value::from("1.3"))
}

async fn read(fs: &FtpFileSystem, path: &str) -> Result<Bytes, Error> {
    fs.cat_file(path, ByteRange::Full).await
}

async fn write(fs: &FtpFileSystem, path: &str, data: Vec<u8>) -> Result<(), Error> {
    fs.pipe_file(path, data.into(), &WriteOptions::default())
        .await
}

fn controls(handshakes: &[Handshake]) -> Vec<ProtocolVersion> {
    let controls = handshakes.iter().filter(|h| !h.data);
    controls.map(|h| h.version).collect()
}

fn code(error: &Error) -> Option<&str> {
    error.details().iter().find_map(|d| match d {
        Detail::Code(code) => Some(code.as_str()),
        _ => None,
    })
}

// spec: RFC2228:3:4, RFC2228:3:11, RFC2228:3:19, RFC2228:3:20, RFC2228:3:25
// spec: RFC2228:3:28, RFC2228:3:30, RFC4217:4.1:1, RFC4217:8:1, RFC4217:8:2
// spec: RFC4217:9:2, RFC4217:9:3, RFC4217:9:4, RFC4217:9:7, RFC4217:17:1
// spec: RFC2228:3:3, RFC2228:3:17, RFC2228:3:18, RFC2228:3:34, RFC2228:5.1:2
// spec: RFC2228:8.1:1, RFC2228:8.1:3, RFC2228:8.1:4, RFC2228:8.1:5
// spec: RFC4217:4:1, RFC4217:4.2:5
// RFC 4217, 4.1, 9: `AUTH TLS`, the handshake, `PBSZ 0`, `PROT P`, and only
// then the login. Nothing but `AUTH` is in the clear.
#[tokio::test]
async fn login_follows_auth_and_protection() {
    let fake = Fake::start(tree()).await;
    let fs = filesystem(&fake, &[]);
    fs.info("/a/f").await.unwrap();
    assert_eq!(fake.clear_commands(), ["AUTH TLS"]);
    let pass = format!("PASS {}", common::password());
    let commands = fake.take_commands();
    let login = [
        "AUTH TLS",
        "PBSZ 0",
        "PROT P",
        "USER user",
        &pass,
        "FEAT",
        "TYPE I",
    ];
    assert_eq!(commands[..login.len()], login);
    fsfast_testkit::ledger::gate("ftp.connect.tls.commands", login.len() as u64);
}

// spec: RFC2228:3:29, RFC4217:7:2, RFC4217:9:1, RFC4217:9:6, RFC4217:9:8
// spec: RFC4217:10.2:3, RFC4217:10.2:4, RFC4217:14:2
// RFC 4217, 9 and 10.2: listings and files go through TLS data connections,
// which resume the control connection's session.
#[tokio::test]
async fn data_connections_are_protected_and_resume_the_session() {
    for more in [vec![one()], vec![one(), tls13()]] {
        let fake = Fake::start(tree()).await;
        let fs = filesystem(&fake, &more);
        for i in 0..20 {
            write(&fs, &format!("/a/n{i}"), pattern(i, 200_000))
                .await
                .unwrap();
        }
        for i in 0..20 {
            let data = read(&fs, &format!("/a/n{i}")).await.unwrap();
            assert!(data == pattern(i, 200_000), "{i}");
        }
        assert_eq!(fs.ls("/a").await.unwrap().len(), 22);
        let handshakes = fake.handshakes();
        let data: Vec<_> = handshakes.iter().filter(|h| h.data).collect();
        assert!(data.len() >= 41, "{}", data.len());
        assert!(data.iter().all(|h| h.resumed));
        let expected = match more.len() {
            1 => ProtocolVersion::TLSv1_2,
            _ => ProtocolVersion::TLSv1_3,
        };
        assert!(handshakes.iter().all(|h| h.version == expected));
        assert_eq!(fake.connections(), 1);
    }
}

// spec: RFC4217:10.2:4
// RFC 4217, 10.2: each control connection has its own sessions; a server
// that has one store per connection accepts no other's.
#[tokio::test]
async fn every_control_connection_resumes_its_own_session() {
    for more in [vec![], vec![tls13()]] {
        let mut behaviour = tree();
        behaviour.latency = Duration::from_millis(20);
        let fake = Fake::start(behaviour).await;
        let fs = filesystem(&fake, &more);
        for _ in 0..2 {
            let reads = (0..4).map(|_| read(&fs, "/a/big"));
            for data in join_all(reads).await {
                assert!(data.unwrap() == pattern(2, 3 << 20));
            }
        }
        assert!(fake.most().0 >= 4, "{:?}", fake.most());
    }
}

// spec: none
// Plan 6.9, decision of the spike of step 1: a server that wants TLS 1.3
// turns down the first hello, is asked once more, and the next connection
// offers 1.3 at once.
#[tokio::test]
async fn a_server_with_tls_13_alone_is_asked_again() {
    let mut behaviour = tree();
    behaviour.tls = Some(Secured {
        versions: ONLY_TLS13,
        ..Secured::default()
    });
    behaviour.latency = Duration::from_millis(20);
    let fake = Fake::start(behaviour).await;
    let fs = filesystem(&fake, &[("connections", Value::Int(2))]);
    assert!(read(&fs, "/a/f").await.unwrap() == pattern(1, 3));
    assert_eq!(fake.connections(), 2);
    let reads = (0..2).map(|_| read(&fs, "/a/big"));
    for data in join_all(reads).await {
        assert!(data.unwrap() == pattern(2, 3 << 20));
    }
    // One more, which did not try 1.2 first.
    assert_eq!(fake.connections(), 3);
    assert_eq!(controls(&fake.handshakes()), [ProtocolVersion::TLSv1_3; 2]);
    let clear = fake.clear_commands();
    assert!(clear.iter().all(|line| line == "AUTH TLS"), "{clear:?}");
}

// spec: RFC4217:10.2:2, RFC4217:18:1
// Plan 6.9: tickets of TLS 1.3 are used up where data connections get none,
// as with ProFTPD. The error says what the server missed. TLS 1.2, the
// default, resumes its one session for ever.
#[tokio::test]
async fn a_server_that_hands_out_no_more_tickets_is_named_in_the_error() {
    let secured = Secured {
        no_data_tickets: true,
        ..Secured::default()
    };
    for more in [vec![one(), tls13()], vec![one()]] {
        let mut behaviour = tree();
        behaviour.tls = Some(secured.clone());
        let fake = Fake::start(behaviour).await;
        let fs = filesystem(&fake, &more);
        let mut refused = None;
        for i in 0..6 {
            if let Err(e) = write(&fs, "/a/n", pattern(i, 1000)).await {
                refused = Some(e);
                break;
            }
        }
        if more.len() == 1 {
            assert!(refused.is_none(), "{refused:?}");
            continue;
        }
        let error = refused.expect("out of tickets");
        assert_eq!(code(&error), Some("425"), "{error}");
        assert!(error.to_string().contains("session reuse"), "{error}");
        // The connection is in step.
        assert!(fs.info("/a/f").await.is_ok());
    }
}

// spec: RFC2228:3:5, RFC2228:3:6, RFC2228:3:7, RFC2228:3:8, RFC2228:3:9
// spec: RFC2228:3:10, RFC2228:8.2:1, RFC2228:8.2:11, RFC4217:4.1:2
// spec: RFC4217:4.2:2, RFC4217:4.2:4, RFC4217:10.3:2, RFC4217:10.3:6
// spec: RFC2228:3:1, RFC2228:3:2, RFC2228:5.1:4
// RFC 4217, 4.1: the client may go on in the clear after a refusal. This one
// does not: nothing but `QUIT` follows, and no user name goes out.
#[tokio::test]
async fn a_refused_auth_never_leads_to_a_login_in_the_clear() {
    for (reply, kind) in [
        ("500 what?\r\n", ErrorKind::Unsupported),
        ("502 not here\r\n", ErrorKind::Unsupported),
        ("504 not TLS\r\n", ErrorKind::Unsupported),
        ("534 not for you\r\n", ErrorKind::PermissionDenied),
        ("431 try later\r\n", ErrorKind::Io),
        ("334 ADAT=xx\r\n", ErrorKind::Unsupported),
        ("421 bye\r\n", ErrorKind::Io),
        ("533 protect\r\n", ErrorKind::PermissionDenied),
        ("200 sure\r\n", ErrorKind::Protocol),
        // In no list: the first digit says what it is (RFC 2228, 3).
        ("555 other\r\n", ErrorKind::Unsupported),
        ("454 not now\r\n", ErrorKind::Io),
    ] {
        let fake = Fake::start(tree().reply("AUTH", reply)).await;
        let error = filesystem(&fake, &[]).info("/a/f").await.unwrap_err();
        assert_eq!(error.kind(), kind, "{reply}: {error}");
        assert!(error.to_string().contains("AUTH TLS"), "{error}");
        let commands = fake.take_commands();
        assert!(
            commands.iter().all(|c| c == "AUTH TLS" || c == "QUIT"),
            "{commands:?}"
        );
        assert!(commands.iter().any(|c| c == "QUIT"), "{commands:?}");
    }
}

// spec: RFC2228:3:21, RFC2228:3:22, RFC2228:3:31, RFC2228:3:32, RFC2228:3:33
// spec: RFC2228:3:35, RFC2228:3:36, RFC2228:3:37, RFC2228:8.2:3, RFC2228:8.2:4
// spec: RFC2228:5.1:7, RFC2228:5.1:8, RFC2228:5.1:9, RFC2228:5.1:10
// spec: RFC2228:5.1:11, RFC2228:5.1:12, RFC4217:10.3:7
// RFC 2228, 3: without `PBSZ` and `PROT P` there is no data protection, so
// the connection is given up with a protected `QUIT`, before any login.
#[tokio::test]
async fn a_refused_protection_level_ends_the_connection() {
    for verb in ["PBSZ", "PROT"] {
        for (reply, kind) in [
            ("501 eh?\r\n", ErrorKind::Protocol),
            ("503 order\r\n", ErrorKind::Protocol),
            ("504 no\r\n", ErrorKind::Unsupported),
            ("431 later\r\n", ErrorKind::Io),
            ("533 no\r\n", ErrorKind::PermissionDenied),
            ("534 no\r\n", ErrorKind::PermissionDenied),
            ("535 no\r\n", ErrorKind::PermissionDenied),
            ("536 no\r\n", ErrorKind::Unsupported),
            ("537 no\r\n", ErrorKind::Unsupported),
        ] {
            let fake = Fake::start(tree().reply(verb, reply)).await;
            let error = filesystem(&fake, &[]).info("/a/f").await.unwrap_err();
            assert_eq!(error.kind(), kind, "{verb} {reply}: {error}");
            let commands = fake.take_commands();
            assert!(
                commands.iter().all(|c| !c.starts_with("USER")),
                "{commands:?}"
            );
            assert_eq!(commands.last().unwrap(), "QUIT");
            // More than one connection where the refusal may pass.
            let clear = fake.clear_commands();
            assert!(clear.iter().all(|c| c == "AUTH TLS"), "{clear:?}");
        }
    }
}

// spec: none
// A 200 to `PBSZ` may name a smaller buffer size (RFC 2228, 3); the size is 0
// here and nothing is made of it.
// spec: RFC2228:3:23
#[tokio::test]
async fn the_buffer_size_in_the_reply_to_pbsz_is_not_used() {
    let fake = Fake::start(tree()).await;
    assert!(filesystem(&fake, &[]).info("/a/f").await.is_ok());
}

// spec: RFC2228:4:1, RFC2228:5.1:1, RFC2228:8.2:6, RFC4217:12.1:1
// spec: RFC4217:4.2:3, RFC2228:9:1
// RFC 2228, 4: a server that took the user's identity from TLS answers `USER`
// with 232, and no password is sent.
#[tokio::test]
async fn a_user_authorized_by_tls_sends_no_password() {
    let fake = Fake::start(tree().reply("USER", "232 you are known\r\n")).await;
    filesystem(&fake, &[]).info("/a/f").await.unwrap();
    let commands = fake.take_commands();
    assert!(commands.contains(&"USER user".to_owned()));
    assert!(commands.iter().all(|c| !c.starts_with("PASS")));
}

// spec: RFC4217:4.2:1, RFC4217:4:2
// What comes with the 234 in the clear is not from the server's TLS side.
#[tokio::test]
async fn text_after_the_234_is_not_taken_for_a_protected_reply() {
    let mut behaviour = tree();
    behaviour.tls = Some(Secured {
        after_234: "200 injected\r\n",
        ..Secured::default()
    });
    let fake = Fake::start(behaviour).await;
    let error = filesystem(&fake, &[]).info("/a/f").await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Protocol, "{error}");
    assert_eq!(fake.take_commands(), ["AUTH TLS"]);
}

// spec: RFC4217:15.1.1:1, RFC4217:10.3:8
// RFC 4217, 15.1.1: the certificate is checked as for HTTPS. The name has to
// be in subjectAltName; the common name counts for nothing. After a refused
// certificate not a byte more is said, and `tls_verify=False` turns the
// check off.
#[tokio::test]
async fn certificates_and_names_are_checked() {
    let other = |certificate| Secured {
        certificate,
        ..Secured::default()
    };
    let no_ca = [("ca_bundle", Value::Null)];
    for (secured, more) in [
        // Not trusted: the CA is not in the system's roots.
        (Secured::default(), &no_ca[..]),
        (other((certs::CN_ONLY, certs::CN_ONLY_KEY)), &[][..]),
        (other((certs::OTHER_NAME, certs::OTHER_NAME_KEY)), &[][..]),
    ] {
        let mut behaviour = tree();
        behaviour.tls = Some(secured);
        let fake = Fake::start(behaviour).await;
        // By name, where a certificate with the name in CN alone would pass
        // a check that looked there.
        let mut more = more.to_vec();
        more.push(("host", Value::from("localhost")));
        let error = filesystem(&fake, &more).info("/a/f").await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::ConnectionFailed, "{error}");
        assert!(!error.is_retryable());
        assert_eq!(fake.take_commands(), ["AUTH TLS"], "{error}");

        more.push(("tls_verify", Value::Bool(false)));
        let fs = filesystem(&fake, &more);
        assert!(read(&fs, "/a/f").await.unwrap() == pattern(1, 3));
    }
}

// spec: RFC4217:10.2:1, RFC4217:10.4:2, RFC2228:8.2:7, RFC2228:8.2:8
// spec: RFC2228:8.2:9, RFC2228:8.2:10, RFC2228:3:42
// RFC 4217, 10.2: 521 and 522 instead of the 1xx fail that transfer and
// leave the connection, with its protection level, to the next.
#[tokio::test]
async fn a_refused_protected_transfer_fails_that_transfer_alone() {
    for (verb, reply, kind) in [
        ("RETR", "521 wrong PROT\r\n", ErrorKind::PermissionDenied),
        ("RETR", "522 no resumption\r\n", ErrorKind::ConnectionFailed),
        ("RETR", "534 no\r\n", ErrorKind::PermissionDenied),
        ("MLSD", "535 no\r\n", ErrorKind::PermissionDenied),
        ("MLSD", "533 protect\r\n", ErrorKind::PermissionDenied),
        ("STOR", "534 no\r\n", ErrorKind::PermissionDenied),
        ("APPE", "535 no\r\n", ErrorKind::PermissionDenied),
    ] {
        let fake = Fake::start(tree()).await;
        let fs = filesystem(&fake, &[one()]);
        fs.info("/a/f").await.unwrap();
        fake.arm(vec![(verb, reply)]);
        let result = match verb {
            "RETR" => read(&fs, "/a/f").await.map(drop),
            "MLSD" => fs.ls("/a").await.map(drop),
            "STOR" => write(&fs, "/a/n", pattern(1, 10)).await,
            _ => {
                let how = WriteOptions::default().with_mode(fsfast_core::WriteMode::Append);
                fs.pipe_file("/a/f", Bytes::from_static(b"x"), &how).await
            }
        };
        let error = result.unwrap_err();
        assert_eq!(error.kind(), kind, "{verb} {reply}: {error}");
        assert!(fake.is_spent(), "{verb}");
        assert!(read(&fs, "/a/big").await.unwrap() == pattern(2, 3 << 20));
    }
}

// spec: RFC4217:14:2
// Stopping a download early under TLS: `ABOR` goes through the session and
// the connection stays usable.
#[tokio::test]
async fn an_abandoned_download_leaves_the_connection_in_step() {
    let fake = Fake::start(tree()).await;
    let fs = filesystem(&fake, &[one()]);
    let range = ByteRange::Bounded { start: 5, end: 100 };
    let data = fs.cat_file("/a/big", range).await.unwrap();
    assert_eq!(data[..], pattern(2, 100)[5..]);
    let handle = fs
        .open_read("/a/big", &ReadOptions::default())
        .await
        .unwrap();
    assert_eq!(handle.read_at(0, 10).await.unwrap().len(), 10);
    drop(handle);
    assert!(read(&fs, "/a/f").await.unwrap() == pattern(1, 3));
    assert_eq!(fake.connections(), 1);
}

// spec: RFC4217:12.7:2
// Plan 6.9: an upload's data connection is read until the server closes it.
// A server that never does costs `timeout` once.
#[tokio::test]
async fn a_server_that_does_not_close_after_an_upload_is_waited_for_once() {
    let mut behaviour = tree();
    behaviour.keeps_data_open = true;
    let fake = Fake::start(behaviour).await;
    let fs = filesystem(&fake, &[one(), ("timeout", Value::Int(3))]);
    let started = Instant::now();
    write(&fs, "/a/n", pattern(1, 10)).await.unwrap();
    assert!(started.elapsed() >= Duration::from_secs(3));
    let started = Instant::now();
    write(&fs, "/a/n", pattern(2, 10)).await.unwrap();
    let again = started.elapsed();
    assert!(again < Duration::from_millis(2500), "{again:?}");
    assert_eq!(fake.content("/a/n"), pattern(2, 10));
}

// spec: none
// The names of the options; `tls` strings are the reference's implicit TLS.
#[tokio::test]
async fn options_of_tls() {
    let fake = Fake::start(tree()).await;
    let make = |more: &[(&str, Value)]| FtpFileSystem::from_options(options(&fake, more));
    let kind = |more: &[(&str, Value)]| make(more).err().map(|e| e.kind());
    assert!(make(&[("tls_max_version", Value::from("1.2"))]).is_ok());
    assert_eq!(
        kind(&[("tls_max_version", Value::from("1.1"))]),
        Some(ErrorKind::InvalidInput)
    );
    assert_eq!(
        kind(&[("tls", Value::from("tlsv1_2"))]),
        Some(ErrorKind::Unsupported)
    );
    assert_eq!(
        kind(&[("ssl_context", Value::from("x"))]),
        Some(ErrorKind::Unsupported)
    );
    assert_eq!(
        kind(&[("ca_bundle", Value::from("/no/such/file"))]),
        Some(ErrorKind::InvalidInput)
    );
}

// spec: RFC4217:10.2:5
// RFC 4217, 10.2, has the handshake "once the data connection is made"; to
// wait for the 150 first costs a round trip on every transfer. The server
// here does not send its 150 before the hello is there.
#[tokio::test]
async fn the_handshake_of_a_data_connection_does_not_wait_for_the_150() {
    let behaviour = Behaviour {
        hello_first: true,
        ..tree()
    };
    let fake = Fake::start(behaviour).await;
    let fs = filesystem(&fake, &[one()]);
    write(&fs, "/a/n", pattern(3, 4096)).await.unwrap();
    assert_eq!(read(&fs, "/a/n").await.unwrap(), pattern(3, 4096));
    assert_eq!(fs.ls("/a").await.unwrap().len(), 3);
    // A refused command ends the handshake with it.
    let error = read(&fs, "/a/none").await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::NotFound, "{error}");
    assert_eq!(read(&fs, "/a/n").await.unwrap(), pattern(3, 4096));
}

// spec: none
// A TLS 1.3 ticket is good once. A command that is refused must not use one
// up, or the next data connection has none (seen on vsftpd).
#[tokio::test]
async fn refused_commands_cost_no_ticket_under_tls13() {
    let tls = Secured {
        no_data_tickets: true,
        ..Secured::default()
    };
    let fake = Fake::start(tree().tls(tls)).await;
    let fs = filesystem(&fake, &[one(), tls13()]);
    for _ in 0..4 {
        let error = read(&fs, "/a/none").await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound, "{error}");
    }
    read(&fs, "/a/f").await.unwrap();
}

// spec: none
// Servers close a data connection without `close_notify`, and so may anybody
// on the way. With no size in the 150 to compare with, `SIZE` is asked then,
// and only then. A file that was cut is read again.
#[tokio::test]
async fn an_end_that_tls_does_not_vouch_for_is_checked() {
    let local = std::env::temp_dir().join(format!("fsfast-ftp-notice-{}", std::process::id()));
    for (no_close_notify, cut, sizes) in [(false, false, 0), (true, false, 1), (true, true, 3)] {
        for whole in [true, false] {
            let behaviour = Behaviour {
                no_close_notify,
                preliminary: "150 here it comes\r\n",
                cuts: cut.then_some((5000, "226 done\r\n")).into_iter().collect(),
                ..tree()
            };
            let fake = Fake::start(behaviour).await;
            let fs = filesystem(&fake, &[one()]);
            let content = pattern(2, 3 << 20);
            if whole {
                assert!(read(&fs, "/a/big").await.unwrap() == content);
            } else {
                fs.get_file("/a/big", &local).await.unwrap();
                assert!(std::fs::read(&local).unwrap() == content);
            }
            let commands = fake.take_commands();
            let asked = commands.iter().filter(|c| c.starts_with("SIZE")).count();
            assert!(asked <= sizes && (asked > 0) == (sizes > 0), "{commands:?}");
        }
    }
    std::fs::remove_file(&local).unwrap();
}
