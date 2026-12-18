//! One control connection against the server in `common`.

// The helpers are test code as well; clippy.toml only covers the tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use std::time::Duration;

use common::{Behaviour, Early, Fake, PATIENT, pattern};
use fsfast_core::{Detail, ErrorKind};
use fsfast_ftp::control::{Control, Login, Server};
use fsfast_ftp::proto::Listing;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};

/// Long enough for a loopback exchange, short enough to wait for.
const IMPATIENT: Duration = Duration::from_millis(300);

fn code(error: &fsfast_core::Error) -> Option<&str> {
    error.details().iter().find_map(|d| match d {
        Detail::Code(code) => Some(code.as_str()),
        _ => None,
    })
}

async fn size(control: &mut Control, name: &str) -> String {
    let reply = control.command("SIZE", Some(name.as_bytes())).await;
    reply.unwrap().to_string()
}

async fn read_whole(
    control: &mut Control,
    server: &Server,
    name: &str,
    offset: u64,
) -> fsfast_core::Result<Vec<u8>> {
    let mut data = control
        .transfer(server, "RETR", Some(name.as_bytes()), offset, None)
        .await?;
    let mut content = Vec::new();
    data.read_to_end(&mut content).await.unwrap();
    control.finish("RETR", data).await?;
    Ok(content)
}

// spec: RFC959:4.1.1:1, RFC959:4.1.1:2, RFC959:4.1.1:3, RFC959:4.1.1:5
// spec: RFC959:4.1.1:6, RFC959:4.1.1:10, RFC959:3.1.2.1:1, RFC959:4.1.2:1
// spec: RFC959:4.1.2:9, RFC959:4.1.2:12, RFC959:4.1.2:14, RFC959:4.1.2:17
// spec: RFC959:4.1.2:19, RFC959:5.1:2, RFC959:5.1:3, RFC959:5.2:1
// spec: RFC959:5.3.1:1, RFC959:5.3.1:2, RFC959:5.3.1:11, RFC959:5.3.2:1
// spec: RFC959:5.3.2:2, RFC959:5.3.2:14, RFC959:4.2.2:5, RFC959:4.2.2:12
// spec: RFC959:4.2.2:17, RFC959:4.2.2:20, RFC959:5.4:3, RFC1123:4.1.2.13:4
// spec: RFC1123:4.1.2.13:5
// RFC 959, 4.1.1 and 5.1: USER, PASS after 331, then image type; structure
// and mode keep their defaults and are not sent.
#[tokio::test]
async fn login_sends_four_commands() {
    let fake = Fake::start(Behaviour::default()).await;
    let control = fake.connect().await.unwrap();
    assert!(control.is_reusable());
    let commands = fake.take_commands();
    let pass = format!("PASS {}", common::password());
    assert_eq!(commands, ["USER user", &pass, "FEAT", "TYPE I"]);
    fsfast_testkit::ledger::gate("ftp.connect.plain.commands", commands.len() as u64);
}

// spec: RFC959:4.1.1:8, RFC959:4.1.1:9, RFC959:5.3.1:3, RFC959:5.3.2:3
// spec: RFC959:4.2.2:6, RFC959:4.2.2:21, RFC959:4.2:31, RFC959:5.4:10
// spec: RFC959:5.4:11, RFC959:5.4:12, RFC959:6:8, RFC959:4.2:16, RFC959:4.2:17
// spec: RFC4217:12.1:2
// RFC 959, 6 (login diagram): each command goes out only when the reply to
// the one before asks for it. RFC 2228 adds 232: logged in, no password.
#[tokio::test]
async fn login_follows_the_replies() {
    let account = Login::new(b"user", common::password().as_bytes(), b"books");
    let pass = format!("PASS {}", common::password());
    let pass = pass.as_str();
    for (behaviour, expected) in [
        (
            Behaviour::default().reply("USER", "230 in\r\n"),
            vec!["USER user"],
        ),
        (
            Behaviour::default().reply("USER", "232 in by certificate\r\n"),
            vec!["USER user"],
        ),
        (
            Behaviour::default().reply("PASS", "202 superfluous\r\n"),
            vec!["USER user", pass],
        ),
        (
            Behaviour::default().reply("PASS", "332 account?\r\n"),
            vec!["USER user", pass, "ACCT books"],
        ),
        (
            Behaviour::default().reply("USER", "332 account?\r\n"),
            vec!["USER user", "ACCT books"],
        ),
    ] {
        let fake = Fake::start(behaviour).await;
        let control = Control::connect(fake.address, &account, PATIENT).await;
        control.unwrap();
        let mut commands = fake.take_commands();
        commands.truncate(commands.len() - 2);
        assert_eq!(commands, expected);
    }
}

// spec: RFC959:4.2:4, RFC959:4.2.2:34, RFC959:6:1, RFC959:6:2, RFC1123:4.1.2.11:6
// spec: RFC1123:4.1.2.11:4, RFC959:5.4:8, RFC3659:2.4:2
// RFC 1123, 4.1.2.11: the first digit decides; the code gives the kind.
#[tokio::test]
async fn refused_logins() {
    use ErrorKind::{Io, PermissionDenied, Protocol, Unsupported};
    for (verb, raw, kind, retryable) in [
        ("PASS", "530 no\r\n", PermissionDenied, false),
        ("PASS", "332 account?\r\n", PermissionDenied, false),
        ("USER", "336 challenge\r\n", Unsupported, false),
        ("USER", "421 full\r\n", Io, true),
        ("USER", "499 new code\r\n", Io, true),
        ("USER", "599 new code\r\n", Io, false),
        ("PASS", "503 order\r\n", Protocol, false),
        ("USER", "150 what\r\n", Protocol, false),
    ] {
        let fake = Fake::start(Behaviour::default().reply(verb, raw)).await;
        let error = fake.connect().await.unwrap_err();
        assert_eq!(error.kind(), kind, "{raw}");
        assert_eq!(error.is_retryable(), retryable, "{raw}");
        assert_eq!(code(&error), Some(&raw[..3]));
    }
}

// spec: RFC959:4.1.1:7
// RFC 959, 4.1.1: hiding the password is the client's responsibility.
#[tokio::test]
async fn the_password_is_never_shown() {
    let fake = Fake::start(Behaviour::default().reply("PASS", "530 no\r\n")).await;
    let error = fake.connect().await.unwrap_err();
    let shown = format!("{error} {error:?} {:?}", common::login());
    assert!(!shown.contains(common::password()), "{shown}");
}

// spec: RFC959:5.3.2:4
// RFC 959, 5.3.2: a string has at least one character. The names used for an
// empty user are ftplib's (`ftplib.py`, login).
#[tokio::test]
async fn an_empty_user_is_anonymous() {
    let fake = Fake::start(Behaviour::default()).await;
    // Parts of the random password ("pw-...") stand for the special cases,
    // so that the test holds no fixed password: nothing, "-" and a name.
    let random = common::password();
    let (nothing, dash) = (&random[..0], &random[2..3]);
    assert_eq!(dash, "-");
    for (user, password, sent) in [
        ("", nothing, "PASS anonymous@".to_owned()),
        ("anonymous", nothing, "PASS anonymous@".to_owned()),
        ("anonymous", dash, "PASS -anonymous@".to_owned()),
        ("", random, format!("PASS {random}")),
    ] {
        let login = Login::new(user.as_bytes(), password.as_bytes(), b"");
        let control = Control::connect(fake.address, &login, PATIENT).await;
        control.unwrap();
        assert_eq!(fake.take_commands()[..2], ["USER anonymous", &sent]);
    }
}

// spec: RFC959:5.4:1, RFC959:5.4:4, RFC959:5.4:5, RFC959:4.2.2:2
// spec: RFC959:5.4:9
// RFC 959, 5.4: nothing is sent before the 220, which may follow a 120.
#[tokio::test]
async fn the_greeting_is_waited_for() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let silent = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut sent = Vec::new();
        stream.read_to_end(&mut sent).await.unwrap();
        sent
    });
    let error = Control::connect(address, &common::login(), IMPATIENT).await;
    assert_eq!(error.unwrap_err().kind(), ErrorKind::Timeout);
    assert_eq!(silent.await.unwrap(), b"", "sent before the greeting");

    let greeting = b"120 ready in 1 minute\r\n220-welcome\r\n220 ready\r\n".to_vec();
    let fake = Fake::start(Behaviour {
        greeting,
        ..Behaviour::default()
    });
    fake.await.connect().await.unwrap();

    let fake = Fake::start(Behaviour {
        greeting: b"421 too many connections\r\n".to_vec(),
        ..Behaviour::default()
    })
    .await;
    let error = fake.connect().await.unwrap_err();
    assert_eq!(code(&error), Some("421"));
    assert!(error.is_retryable());
    assert!(fake.take_commands().is_empty());
}

// spec: RFC2389:2.2:1, RFC3659:2.4:3, RFC959:5.4:7
// RFC 2389, 2.2: every reply may have several lines, and may arrive in any
// pieces.
#[tokio::test]
async fn every_reply_may_be_multi_line_and_split() {
    let mut behaviour = Behaviour::default()
        .reply("USER", "331-hello\r\n230 not yet\r\n331 password\r\n")
        .reply("PASS", "230-motd\r\n\r\n230 in\r\n")
        .reply("TYPE", "200-\r\n200 ok\r\n")
        .file("f", pattern(1, 5000));
    behaviour.split = true;
    let fake = Fake::start(behaviour).await;
    let mut control = fake.connect().await.unwrap();
    let got = read_whole(&mut control, &Server::default(), "f", 0).await;
    assert_eq!(got.unwrap(), pattern(1, 5000));
}

// spec: RFC2389:3.2:1, RFC2389:3.2:2, RFC2389:3.2:3, RFC2389:3.2:4
// spec: RFC2389:3.2:12, RFC2389:3.2:14, RFC2389:3.2:15, RFC2389:3.2:16
// spec: RFC3659:7.8:1
// RFC 2389, 3.2: 500, 502, another error and a one-line 211 all mean that
// nothing was announced, and the session goes on. After an error the
// extensions are tried one by one, here `MLST`.
#[tokio::test]
async fn a_server_without_features_is_usable() {
    for raw in ["500 what\r\n", "501 no\r\n", "502 no\r\n", "211 none\r\n"] {
        let fake = Fake::start(Behaviour::default().reply("FEAT", raw)).await;
        let control = fake.connect().await.unwrap();
        assert!(control.features().get("SIZE").is_none());
        let tried = fake.take_commands().contains(&"MLST /".to_owned());
        assert_eq!(tried, !raw.starts_with("211"), "{raw}");
        let expected = if tried { Listing::Mlsd } else { Listing::List };
        assert_eq!(*control.listing(), expected);
    }
    let without = Behaviour::default()
        .list_only()
        .reply("FEAT", "500 what\r\n");
    let control = Fake::start(without).await.connect().await.unwrap();
    assert_eq!(*control.listing(), Listing::List);
}

// spec: RFC2389:4:1, RFC2389:4:2, RFC3659:7.9:1, RFC3659:7.9.1:1
// RFC 3659, 7.9: `OPTS MLST` selects the facts, once per connection and only
// on a server that would not send `type`, `size` or `modify`. If it refuses,
// its listings cannot be used.
#[tokio::test]
async fn withheld_facts_are_asked_for() {
    let feat = "211-x\r\n MLST type;size*;modify*;unique*;perm;\r\n211 End\r\n";
    let fake = Fake::start(Behaviour::default().reply("FEAT", feat)).await;
    let control = fake.connect().await.unwrap();
    assert_eq!(*control.listing(), Listing::Mlsd);
    let commands = fake.take_commands();
    assert_eq!(
        commands.last().unwrap(),
        "OPTS MLST type;size;modify;unique;"
    );
    fsfast_testkit::ledger::gate(
        "ftp.connect.plain.opts_mlst.commands",
        commands.len() as u64,
    );

    for (raw, expected) in [
        ("501 no\r\n", Listing::List),
        ("200 MLST OPTS size;modify;\r\n", Listing::List),
        ("200 MLST OPTS\r\n", Listing::List),
        ("200 MLST OPTS Size;Type;\r\n", Listing::Mlsd),
        ("200 fine\r\n", Listing::Mlsd),
    ] {
        let behaviour = Behaviour::default().reply("FEAT", feat).reply("OPTS", raw);
        let control = Fake::start(behaviour).await.connect().await.unwrap();
        assert_eq!(*control.listing(), expected, "{raw}");
    }
}

// spec: RFC959:3.1.1.3:4, RFC959:5.4:15, RFC959:5.4:16
// RFC 959 recommends but does not require image type and has `PASV` outside
// the minimum (5.1). Neither can be done without.
#[tokio::test]
async fn refused_image_type_or_passive_mode_is_unsupported() {
    let fake = Fake::start(Behaviour::default().reply("TYPE", "504 ascii only\r\n")).await;
    let error = fake.connect().await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unsupported);
    assert_eq!(code(&error), Some("504"));

    let behaviour = Behaviour::default()
        .reply("EPSV", "502 no\r\n")
        .reply("PASV", "502 no\r\n");
    let fake = Fake::start(behaviour).await;
    let mut control = fake.connect().await.unwrap();
    let error = read_whole(&mut control, &Server::default(), "f", 0).await;
    assert_eq!(error.unwrap_err().kind(), ErrorKind::Unsupported);
    assert!(control.is_reusable());
}

// spec: RFC2428:3:1, RFC2428:3:2, RFC2428:3:3, RFC2428:3:8, RFC2428:3:9
// spec: RFC1123:4.1.2.6:2, RFC959:4.2:15
// RFC 2428, 3: `EPSV` without argument, its port at the peer's address; and
// a new one before every transfer (RFC 1123, 4.1.2.6).
#[tokio::test]
async fn every_transfer_has_its_own_passive_port() {
    let fake = Fake::start(Behaviour::default().file("f", pattern(2, 300_000))).await;
    let mut control = fake.connect().await.unwrap();
    let server = Server::default();
    fake.take_commands();
    for _ in 0..2 {
        let got = read_whole(&mut control, &server, "f", 0).await.unwrap();
        assert!(got == pattern(2, 300_000));
    }
    assert_eq!(fake.take_commands(), ["EPSV", "RETR f", "EPSV", "RETR f"]);
    assert_eq!(fake.data_connections(), 2);
}

// spec: RFC2428:3:10, RFC2428:3:11, RFC959:3.3:3
// spec: RFC959:4.1.2:7, RFC959:5.3.1:10, RFC1123:4.1.2.6:5
// RFC 2428, 4 wants `EPSV`; a server that refuses it gets `PASV`, for all
// its connections. The announced address (0.0.0.0 here) is not used.
#[tokio::test]
async fn pasv_is_the_fallback_and_is_remembered() {
    for refusal in [
        "500 ?\r\n",
        "501 ?\r\n",
        "502 ?\r\n",
        "522 ?\r\n",
        "550 ?\r\n",
    ] {
        let behaviour = Behaviour::default()
            .reply("EPSV", refusal)
            .file("f", pattern(3, 10));
        let fake = Fake::start(behaviour).await;
        let server = Server::default();
        let (mut one, mut two) = (fake.connect().await.unwrap(), fake.connect().await.unwrap());
        fake.take_commands();
        for control in [&mut one, &mut two] {
            let got = read_whole(control, &server, "f", 0).await.unwrap();
            assert_eq!(got, pattern(3, 10));
        }
        let expected = ["EPSV", "PASV", "RETR f", "PASV", "RETR f"];
        assert_eq!(fake.take_commands(), expected, "{refusal}");
    }
    let fake = Fake::start(Behaviour::default().reply("EPSV", "421 busy\r\n")).await;
    let mut control = fake.connect().await.unwrap();
    fake.take_commands();
    let error = read_whole(&mut control, &Server::default(), "f", 0).await;
    assert!(error.unwrap_err().is_retryable());
    assert_eq!(fake.take_commands(), ["EPSV"], "busy is not a refusal");
}

// spec: none
// A middlebox that only understands `PASV` leaves the `EPSV` port closed.
// The attempt is lost together with its connection; the next uses `PASV`.
#[tokio::test]
async fn an_unreachable_epsv_port_leads_to_pasv() {
    let mut behaviour = Behaviour::default().file("f", pattern(4, 10));
    behaviour.dead_epsv = true;
    let fake = Fake::start(behaviour).await;
    let server = Server::default();
    let mut control = fake.connect_within(Duration::from_secs(5)).await.unwrap();
    let error = read_whole(&mut control, &server, "f", 0).await.unwrap_err();
    assert!(error.is_retryable(), "{error}");
    assert!(!control.is_reusable());
    let mut control = fake.connect().await.unwrap();
    let got = read_whole(&mut control, &server, "f", 0).await.unwrap();
    assert_eq!(got, pattern(4, 10));
}

// spec: none
// `PASV` cannot announce an IPv6 address, so the error has to name `EPSV`.
#[tokio::test]
async fn ipv6_needs_epsv() {
    let Ok(listener) = TcpListener::bind("[::1]:0").await else {
        eprintln!("skipped: no IPv6 loopback");
        return;
    };
    let fake = Fake::serve(listener, Behaviour::default().reply("EPSV", "500 ?\r\n"));
    let mut control = fake.connect().await.unwrap();
    fake.take_commands();
    let error = read_whole(&mut control, &Server::default(), "f", 0).await;
    let error = error.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unsupported);
    assert!(error.message().contains("EPSV"), "{error}");
    assert_eq!(fake.take_commands(), ["EPSV"]);
}

// spec: RFC959:4.2:1, RFC959:4.2:11
// RFC 959, 4.2: a transfer has a 1yz and a final reply. ftplib also skips a
// 200 before the 1yz (`ftplib.py:360-368`), so servers exist that send it.
#[tokio::test]
async fn a_success_before_the_preliminary_reply_is_skipped() {
    let mut behaviour = Behaviour::default()
        .file("f", pattern(5, 70_000))
        .file("g", pattern(6, 11));
    behaviour.before_preliminary = b"200 PORT command successful\r\n".to_vec();
    let fake = Fake::start(behaviour).await;
    let mut control = fake.connect().await.unwrap();
    let server = Server::default();
    let got = read_whole(&mut control, &server, "f", 0).await.unwrap();
    assert!(got == pattern(5, 70_000));
    assert_eq!(size(&mut control, "g").await, "213 11");
}

// spec: none
// `REST` is the last command before the transfer (RFC 3659, 5.3; its rows
// belong to the read step), and none is sent for offset 0.
#[tokio::test]
async fn a_transfer_starts_at_an_offset() {
    let fake = Fake::start(Behaviour::default().file("f", pattern(7, 5000))).await;
    let mut control = fake.connect().await.unwrap();
    fake.take_commands();
    let got = read_whole(&mut control, &Server::default(), "f", 4321).await;
    assert_eq!(got.unwrap(), pattern(7, 5000)[4321..]);
    assert_eq!(fake.take_commands(), ["EPSV", "REST 4321", "RETR f"]);
}

// spec: none
// A refused transfer leaves the connection usable, unless a restart point
// may be left on the server (RFC 3659, 5.3).
#[tokio::test]
async fn a_refused_transfer() {
    let fake = Fake::start(Behaviour::default().file("g", pattern(8, 12))).await;
    let mut control = fake.connect().await.unwrap();
    let server = Server::default();
    let error = read_whole(&mut control, &server, "gone", 0).await;
    assert_eq!(code(&error.unwrap_err()), Some("550"));
    assert_eq!(size(&mut control, "g").await, "213 12");
    let error = read_whole(&mut control, &server, "gone", 5).await;
    assert_eq!(code(&error.unwrap_err()), Some("550"));
    assert!(!control.is_reusable());

    let refusing = Behaviour::default().reply("REST", "502 no\r\n");
    let fake = Fake::start(refusing.file("g", pattern(8, 12))).await;
    let mut control = fake.connect().await.unwrap();
    let error = read_whole(&mut control, &server, "g", 5).await;
    assert_eq!(error.unwrap_err().kind(), ErrorKind::Unsupported);
    assert_eq!(size(&mut control, "g").await, "213 12");
}

/// Read 10 bytes of a 3 MiB file, abort, and ask for the size of a small one.
async fn abort_early(early: Early) -> (fsfast_core::Result<()>, Control, Vec<String>) {
    let mut behaviour = Behaviour::default()
        .file("big", pattern(9, 3 << 20))
        .file("small", pattern(10, 13));
    behaviour.early = early;
    let fake = Fake::start(behaviour).await;
    let mut control = fake.connect_within(Duration::from_secs(2)).await.unwrap();
    fake.take_commands();
    let server = Server::default();
    let transfer = control.transfer(&server, "RETR", Some(b"big"), 0, Some(65536));
    let mut data: TcpStream = transfer.await.unwrap();
    let mut head = [0; 10];
    data.read_exact(&mut head).await.unwrap();
    assert_eq!(head[..], pattern(9, 10));
    let result = control.abort(data).await;
    (result, control, fake.take_commands())
}

// spec: RFC959:4.1.3:20, RFC959:4.1.3:22, RFC959:4.1.3:23, RFC959:4.1.3:24
// spec: RFC959:4.1.3:25, RFC959:4.1.3:26, RFC959:4.1.3:49, RFC959:3.2:9
// spec: RFC959:4.2.1:4, RFC959:4.2.2:14, RFC959:5.3.1:22, RFC959:5.4:27
// spec: RFC1123:4.1.3.3:1, RFC1123:4.1.3.3:2
// RFC 959, 4.1.3: `ABOR` during a transfer gives the transfer's reply and
// its own. Whatever the codes and the order, the next command gets its own
// reply: the size asked for is that of another file.
#[tokio::test]
async fn an_aborted_transfer_leaves_the_connection_in_step() {
    for early in [
        Early::TwoReplies,
        Early::OnlyAfterAbort,
        Early::AbortFirst,
        Early::OtherCode,
        Early::AlreadyComplete,
    ] {
        let (result, mut control, commands) = abort_early(early).await;
        result.unwrap();
        assert_eq!(commands, ["EPSV", "RETR big", "ABOR"], "{early:?}");
        assert_eq!(size(&mut control, "small").await, "213 13", "{early:?}");
    }
}

// spec: RFC1123:4.1.4.4:1, RFC1123:4.1.2.11:2, RFC959:5.4:6
// RFC 1123, 4.1.4.4: be forgiving of missing and unexpected replies without
// losing step. A connection that is out of step is given up.
#[tokio::test]
async fn a_connection_out_of_step_is_not_used_again() {
    for early in [Early::OneReply, Early::Hangup] {
        let (result, control, _) = abort_early(early).await;
        result.unwrap_err();
        assert!(!control.is_reusable(), "{early:?}");
    }
    let (result, mut control, _) = abort_early(Early::ThreeReplies).await;
    result.unwrap();
    // The third reply may not have been read yet, but it is never taken for
    // the answer to the next command.
    let next = control.command("SIZE", Some(b"small")).await;
    assert!(next.unwrap_err().is_retryable());
    assert!(!control.is_reusable());
}

// spec: none
// An idle connection that the server closed with a 421 gives a retryable
// error, and the 421 is not taken for the reply to a command.
#[tokio::test]
async fn a_connection_closed_while_idle() {
    let behaviour = Behaviour {
        last_words: Some(("TYPE", b"421 idle for too long\r\n".to_vec())),
        ..Behaviour::default()
    };
    let fake = Fake::start(behaviour).await;
    let mut control = fake.connect().await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let error = control.command("NOOP", None).await.unwrap_err();
    assert!(error.is_retryable());
    assert!(error.message().contains("421 idle"), "{error}");
    assert!(!control.is_reusable());
}

// spec: RFC959:4.2:13, RFC959:4.2:14, RFC959:6:3, RFC959:6:5, RFC959:4.2:30
// RFC 959, 6: a 1yz to a command without transfer is an error. After it, or
// while a reply is missing, nothing more is sent.
#[tokio::test]
async fn nothing_is_sent_while_a_reply_is_owed() {
    let behaviour = Behaviour::default()
        .reply("NOOP", "150 strange\r\n200 ok\r\n")
        .reply("SIZE", "");
    let fake = Fake::start(behaviour).await;
    let mut control = fake.connect().await.unwrap();
    let error = control.command("NOOP", None).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Protocol);
    fake.take_commands();
    control.command("SIZE", Some(b"f")).await.unwrap_err();
    assert!(fake.take_commands().is_empty());

    let mut control = fake.connect_within(IMPATIENT).await.unwrap();
    let error = control.command("SIZE", Some(b"f")).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Timeout);
    assert!(!control.is_reusable());

    // The same when the caller gives up first.
    let mut control = fake.connect().await.unwrap();
    let dropped = tokio::time::timeout(IMPATIENT, control.command("SIZE", Some(b"f"))).await;
    dropped.unwrap_err();
    assert!(!control.is_reusable());
}

// spec: none
// A name that cannot be sent is refused before anything goes out, so the
// connection stays in step.
#[tokio::test]
async fn a_bad_argument_changes_nothing() {
    let fake = Fake::start(Behaviour::default()).await;
    let mut control = fake.connect().await.unwrap();
    fake.take_commands();
    let error = control.command("DELE", Some(b"a\r\nDELE b")).await;
    assert_eq!(error.unwrap_err().kind(), ErrorKind::InvalidInput);
    assert!(control.is_reusable());
    assert!(fake.take_commands().is_empty());
}

// spec: RFC1123:4.1.2.13:10
// RFC 1123, 4.1.2.13 counts `QUIT` among what every client has.
#[tokio::test]
async fn quit_says_goodbye() {
    let fake = Fake::start(Behaviour::default()).await;
    let control = fake.connect().await.unwrap();
    fake.take_commands();
    control.quit().await;
    for _ in 0..100 {
        let commands = fake.take_commands();
        if !commands.is_empty() {
            assert_eq!(commands, ["QUIT"]);
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no QUIT");
}
