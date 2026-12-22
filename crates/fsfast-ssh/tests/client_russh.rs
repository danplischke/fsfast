//! The async client against a server that is not ours and not OpenSSH: a
//! `russh` server in this process, over `tokio::io::duplex`. It shows what
//! a rootless `sshd` cannot: password and keyboard-interactive logins,
//! partial success, a banner, key exchange methods and the `zlib`
//! compression OpenSSH does not offer, and requests that the server
//! starts.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod client_common;

use std::borrow::Cow;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use client_common::*;
use fsfast_ssh::auth::InfoRequest;
use fsfast_ssh::client::{AuthOutcome, Channel, Client, ClientErrorKind, Config, Incoming};
use fsfast_ssh::keys::PrivateKey;
use fsfast_ssh::transport;
use russh::server::{Auth, Msg, Session};
use russh::{ChannelId, MethodKind, MethodSet};
use tokio::io::DuplexStream;
use zeroize::Zeroizing;

const HOST_KEY: &str = include_str!("data/keys/openssh_ed25519");
const USER_KEY: &str = include_str!("data/keys/openssh_ecdsa_p256");
const USER: &str = "fsfast";
const PASSWORD: &str = "fsfastpw";

type Prompts = Vec<(&'static str, bool)>;

/// What the server does.
#[derive(Clone, Default)]
struct Behaviour {
    banner: Option<&'static str>,
    /// One keyboard-interactive request per entry; the answer to a prompt
    /// is the prompt's text reversed.
    rounds: Vec<Prompts>,
    /// The password is accepted as the first of two steps: the public key
    /// has to follow.
    password_then_publickey: bool,
    kex: Option<russh::kex::Name>,
    compression: Option<russh::compression::Name>,
    /// After the subsystem starts: a global request with a reply wanted, a
    /// channel the client must refuse, `exit-status` and `xon-xoff`.
    server_requests: bool,
}

/// What the server saw.
#[derive(Default)]
struct Seen {
    answers: Vec<Vec<String>>,
    passwords: Vec<String>,
    subsystems: Vec<String>,
}

struct Server {
    behaviour: Behaviour,
    seen: Arc<Mutex<Seen>>,
    round: usize,
    password_ok: bool,
}

fn methods(kinds: &[MethodKind]) -> MethodSet {
    MethodSet::from(kinds)
}

fn expected_answer(prompt: &str) -> String {
    prompt.chars().rev().collect()
}

impl Server {
    fn request(&self, round: usize) -> Auth {
        let prompts: Vec<(Cow<'static, str>, bool)> = self.behaviour.rounds[round]
            .iter()
            .map(|(text, echo)| (Cow::Borrowed(*text), *echo))
            .collect();
        Auth::Partial {
            name: Cow::Owned(format!("round {round}")),
            instructions: Cow::Borrowed("answer with the prompt reversed"),
            prompts: Cow::Owned(prompts),
        }
    }
}

impl russh::server::Handler for Server {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        self.seen
            .lock()
            .unwrap()
            .passwords
            .push(password.to_owned());
        if user != USER || password != PASSWORD {
            return Ok(Auth::reject());
        }
        if self.behaviour.password_then_publickey {
            self.password_ok = true;
            return Ok(Auth::Reject {
                proceed_with_methods: Some(methods(&[MethodKind::PublicKey])),
                partial_success: true,
            });
        }
        Ok(Auth::Accept)
    }

    async fn auth_publickey(
        &mut self,
        _user: &str,
        _key: russh::server::VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(if self.password_ok {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        _user: &str,
        _submethods: &str,
        response: Option<russh::server::Response<'a>>,
    ) -> Result<Auth, Self::Error> {
        if self.behaviour.rounds.is_empty() {
            return Ok(Auth::reject());
        }
        let Some(response) = response else {
            self.round = 0;
            return Ok(self.request(0));
        };
        let answers: Vec<String> = response
            .map(|a| String::from_utf8_lossy(&a).into_owned())
            .collect();
        let expected: Vec<String> = self.behaviour.rounds[self.round]
            .iter()
            .map(|(text, _)| expected_answer(text))
            .collect();
        self.seen.lock().unwrap().answers.push(answers.clone());
        if answers != expected {
            return Ok(Auth::reject());
        }
        self.round += 1;
        if self.round == self.behaviour.rounds.len() {
            return Ok(Auth::Accept);
        }
        Ok(self.request(self.round))
    }

    async fn authentication_banner(&mut self) -> Result<Option<String>, Self::Error> {
        Ok(self.behaviour.banner.map(str::to_owned))
    }

    async fn channel_open_session(
        &mut self,
        _channel: russh::Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.seen.lock().unwrap().subsystems.push(name.to_owned());
        if name != "echo" {
            session.channel_failure(channel)?;
            return Ok(());
        }
        session.channel_success(channel)?;
        if self.behaviour.server_requests {
            // A global request with a reply wanted: the data "answered"
            // is sent only when the client's reply arrived.
            let (tx, rx) = tokio::sync::oneshot::channel();
            session.send_ping(tx)?;
            let handle = session.handle();
            tokio::spawn(async move {
                if rx.await.is_ok() {
                    let _ = handle.data(channel, Bytes::from_static(b"answered")).await;
                }
                // A channel the client did not ask for.
                let refused = handle
                    .channel_open_forwarded_tcpip("127.0.0.1", 1, "127.0.0.1", 2)
                    .await
                    .is_err();
                let text = if refused { "refused" } else { "opened" };
                let _ = handle
                    .data(channel, Bytes::from_static(text.as_bytes()))
                    .await;
                // Channel requests the client knows and does not know.
                let _ = handle.xon_xoff_request(channel, false).await;
                let _ = handle.exit_status_request(channel, 7).await;
                let _ = handle.data(channel, Bytes::from_static(b"done")).await;
            });
        }
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.data(channel, Bytes::copy_from_slice(data))?;
        Ok(())
    }

    async fn channel_eof(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.eof(channel)?;
        session.close(channel)?;
        Ok(())
    }
}

/// Starts a server on one end of a pipe and returns the other end.
fn serve(behaviour: Behaviour) -> (DuplexStream, Arc<Mutex<Seen>>) {
    let host_key = russh::keys::decode_secret_key(HOST_KEY, None).unwrap();
    let mut preferred = russh::Preferred::default();
    if let Some(kex) = behaviour.kex {
        preferred.kex = Cow::Owned(vec![kex]);
    }
    if let Some(compression) = behaviour.compression {
        preferred.compression = Cow::Owned(vec![compression]);
    }
    let config = Arc::new(russh::server::Config {
        keys: vec![host_key],
        auth_rejection_time: Duration::from_millis(1),
        auth_rejection_time_initial: Some(Duration::ZERO),
        methods: methods(&[
            MethodKind::Password,
            MethodKind::PublicKey,
            MethodKind::KeyboardInteractive,
        ]),
        preferred,
        ..Default::default()
    });
    let seen = Arc::new(Mutex::new(Seen::default()));
    let server = Server {
        behaviour,
        seen: seen.clone(),
        round: 0,
        password_ok: false,
    };
    let (ours, theirs) = tokio::io::duplex(1 << 16);
    tokio::spawn(async move {
        if let Ok(running) = russh::server::run_stream(config, theirs, server).await {
            let _ = running.await;
        }
    });
    (ours, seen)
}

fn host_key_blob() -> Vec<u8> {
    PrivateKey::from_bytes(HOST_KEY.as_bytes(), None)
        .unwrap()
        .public_key()
        .blob()
        .to_vec()
}

async fn connect_with(
    behaviour: Behaviour,
    config: Config,
) -> (Client<DuplexStream>, Arc<Mutex<Seen>>) {
    let (stream, seen) = serve(behaviour);
    let expected = host_key_blob();
    let mut verifier = move |key: &[u8], _: &str| {
        if key == expected {
            Ok(())
        } else {
            Err("not the key of the test server".to_owned())
        }
    };
    let client = Client::connect(stream, config, &mut verifier)
        .await
        .unwrap();
    (client, seen)
}

async fn connect(behaviour: Behaviour) -> (Client<DuplexStream>, Arc<Mutex<Seen>>) {
    connect_with(behaviour, Config::new(USER)).await
}

/// A request as the responder saw it: name, instruction, prompts.
type Request = (String, String, Vec<(String, bool)>);

/// Answers every prompt with its text reversed and records the requests.
struct Reverser {
    requests: Vec<Request>,
}

impl Reverser {
    fn respond(&mut self, request: &InfoRequest<'_>) -> Option<Vec<Zeroizing<Vec<u8>>>> {
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        self.requests.push((
            text(request.name),
            text(request.instruction),
            request
                .prompts
                .iter()
                .map(|p| (text(p.text), p.echo))
                .collect(),
        ));
        Some(
            request
                .prompts
                .iter()
                .map(|p| Zeroizing::new(expected_answer(&text(p.text)).into_bytes()))
                .collect(),
        )
    }
}

/// Sends `data` through the echo subsystem and returns what comes back.
async fn echo(channel: &mut Channel, data: &[u8]) -> Vec<u8> {
    channel
        .writer
        .send(Bytes::copy_from_slice(data))
        .await
        .unwrap();
    let mut back = Vec::new();
    while back.len() < data.len() {
        match channel.reader.recv().await.unwrap() {
            Some(Incoming::Data(chunk)) => back.extend_from_slice(&chunk),
            other => panic!("unexpected {other:?}"),
        }
    }
    back
}

// spec: none
// RFC 4252, 8 (rows tested in auth_messages.rs): here against another
// implementation's server.
#[tokio::test]
async fn a_password_logs_in_and_a_wrong_one_is_refused() {
    within(async {
        let (mut ssh, seen) = connect(Behaviour::default()).await;
        assert_eq!(
            ssh.authenticate_password(b"not it").await.unwrap(),
            AuthOutcome::Failure {
                partial_success: false
            }
        );
        assert!(!ssh.is_authenticated());
        assert_eq!(seen.lock().unwrap().passwords, ["not it"]);
        // The failure names the methods that can continue. (This server
        // takes a method that failed off its list.)
        assert_eq!(
            ssh.methods().unwrap().to_string(),
            "publickey,keyboard-interactive"
        );
        assert!(ssh.allows("publickey") && !ssh.allows("password"));
        ssh.disconnect().await;

        let (mut ssh, seen) = connect(Behaviour::default()).await;
        assert_eq!(
            ssh.authenticate_password(PASSWORD.as_bytes())
                .await
                .unwrap(),
            AuthOutcome::Success
        );
        assert!(ssh.is_authenticated());
        assert_eq!(seen.lock().unwrap().passwords, [PASSWORD]);

        let mut channel = ssh.open_subsystem("echo").await.unwrap();
        assert_eq!(
            echo(&mut channel, b"over the channel").await,
            b"over the channel"
        );
        channel.handle.disconnect().await;
    })
    .await;
}

// spec: RFC4256:3.2:20
// RFC 4256, 3.2: a request may have no prompts; name and instruction are
// still passed on, and the response has zero entries.
#[tokio::test]
async fn keyboard_interactive_answers_a_request_without_prompts() {
    within(async {
        let (mut ssh, seen) = connect(Behaviour {
            rounds: vec![vec![]],
            ..Behaviour::default()
        })
        .await;
        let mut reverser = Reverser { requests: vec![] };
        let mut responder = |r: &InfoRequest<'_>| reverser.respond(r);
        assert_eq!(
            ssh.authenticate_keyboard_interactive(&mut responder)
                .await
                .unwrap(),
            AuthOutcome::Success
        );
        // The request without prompts was answered, with no responses.
        assert_eq!(seen.lock().unwrap().answers, [Vec::<String>::new()]);
        assert_eq!(reverser.requests.len(), 1);
        assert_eq!(reverser.requests[0].0, "round 0");
        assert_eq!(reverser.requests[0].1, "answer with the prompt reversed");
        assert!(reverser.requests[0].2.is_empty());
    })
    .await;
}

// spec: RFC4256:3:2 RFC4256:3.2:9 RFC4256:3.4:11
// RFC 4256, 3.4: "The responses MUST be ordered as the prompts were
// ordered"; 3.2: each prompt has its echo flag.
#[tokio::test]
async fn keyboard_interactive_answers_several_prompts_in_several_requests() {
    within(async {
        let rounds: Vec<Prompts> = vec![
            vec![("Password: ", false)],
            vec![("Token: ", true), ("Second token: ", false), ("", true)],
            vec![],
        ];
        let (mut ssh, seen) = connect(Behaviour {
            rounds: rounds.clone(),
            ..Behaviour::default()
        })
        .await;
        let mut reverser = Reverser { requests: vec![] };
        let mut responder = |r: &InfoRequest<'_>| reverser.respond(r);
        assert_eq!(
            ssh.authenticate_keyboard_interactive(&mut responder)
                .await
                .unwrap(),
            AuthOutcome::Success
        );
        // Every request arrived with its prompts and echo flags in the
        // server's order, and the responses went back in that order.
        let got: Vec<Vec<(String, bool)>> = reverser.requests.iter().map(|r| r.2.clone()).collect();
        let want: Vec<Vec<(String, bool)>> = rounds
            .iter()
            .map(|r| r.iter().map(|(t, e)| ((*t).to_owned(), *e)).collect())
            .collect();
        assert_eq!(got, want);
        let answers: Vec<Vec<String>> = rounds
            .iter()
            .map(|r| r.iter().map(|(t, _)| expected_answer(t)).collect())
            .collect();
        assert_eq!(seen.lock().unwrap().answers, answers);
    })
    .await;
}

// spec: none
// The client's contract: a responder may decline; the attempt ends and
// the connection can still authenticate.
#[tokio::test]
async fn a_responder_that_declines_ends_the_attempt_and_another_method_works() {
    within(async {
        let (mut ssh, seen) = connect(Behaviour {
            rounds: vec![vec![("Password: ", false)]],
            ..Behaviour::default()
        })
        .await;
        let mut decline = |_: &InfoRequest<'_>| None;
        assert_eq!(
            ssh.authenticate_keyboard_interactive(&mut decline)
                .await
                .unwrap(),
            AuthOutcome::Abandoned
        );
        // Nothing was answered, and the connection still authenticates.
        assert!(seen.lock().unwrap().answers.is_empty());
        assert_eq!(
            ssh.authenticate_password(PASSWORD.as_bytes())
                .await
                .unwrap(),
            AuthOutcome::Success
        );
    })
    .await;
}

// spec: none
// RFC 4252, 5.1 (rows tested in auth_messages.rs): partial success and
// the methods that can continue, against another implementation.
#[tokio::test]
async fn partial_success_continues_with_the_method_the_server_names() {
    within(async {
        let (mut ssh, _) = connect(Behaviour {
            password_then_publickey: true,
            ..Behaviour::default()
        })
        .await;
        let key = PrivateKey::from_bytes(USER_KEY.as_bytes(), None).unwrap();
        // Before the password the key alone is not enough.
        assert_eq!(
            ssh.authenticate_publickey(&key, &[]).await.unwrap(),
            AuthOutcome::Failure {
                partial_success: false
            }
        );
        assert_eq!(
            ssh.authenticate_password(PASSWORD.as_bytes())
                .await
                .unwrap(),
            AuthOutcome::Failure {
                partial_success: true
            }
        );
        assert!(!ssh.is_authenticated());
        // The methods that can continue are the server's new list.
        assert_eq!(ssh.methods().unwrap().to_string(), "publickey");
        assert!(!ssh.allows("password"));
        // A method that is not in the list is not sent.
        let e = ssh.authenticate_password(b"again").await.unwrap_err();
        assert_eq!(e.kind(), ClientErrorKind::Usage);
        assert_eq!(
            ssh.authenticate_publickey(&key, &[]).await.unwrap(),
            AuthOutcome::Success
        );
        assert!(ssh.is_authenticated());
    })
    .await;
}

// spec: RFC4252:5.4:5 RFC4250:4.1.2:12
// RFC 4252, 5.4: the banner is for the user; a library hands it to its
// caller.
#[tokio::test]
async fn a_banner_reaches_the_callback_before_the_login_ends() {
    within(async {
        let (mut ssh, _) = connect(Behaviour {
            banner: Some("Authorised use only.\r\n"),
            ..Behaviour::default()
        })
        .await;
        let banners = Arc::new(Mutex::new(Vec::new()));
        let sink = banners.clone();
        ssh.on_banner(move |message, language| {
            sink.lock().unwrap().push((
                String::from_utf8_lossy(message).into_owned(),
                language.to_vec(),
            ));
        });
        assert_eq!(
            ssh.authenticate_password(PASSWORD.as_bytes())
                .await
                .unwrap(),
            AuthOutcome::Success
        );
        let banners = banners.lock().unwrap();
        assert_eq!(banners.len(), 1, "{banners:?}");
        assert_eq!(banners[0].0, "Authorised use only.\r\n");
    })
    .await;
}

async fn kex_with(name: &'static str, kex: russh::kex::Name) {
    let mut config = Config::new(USER);
    config.transport.kex = vec![name.to_owned()];
    let (mut ssh, _) = connect_with(
        Behaviour {
            kex: Some(kex),
            ..Behaviour::default()
        },
        config,
    )
    .await;
    assert_eq!(ssh.negotiated().unwrap().kex, name);
    assert_eq!(
        ssh.authenticate_password(PASSWORD.as_bytes())
            .await
            .unwrap(),
        AuthOutcome::Success
    );
    // The keys both sides derived agree: data goes there and back.
    let mut channel = ssh.open_subsystem("echo").await.unwrap();
    let data = pattern(100_000, 15);
    assert_eq!(sha256(&echo(&mut channel, &data).await), sha256(&data));
    // And once more after a key exchange this side starts.
    channel.handle.rekey();
    let data = pattern(100_000, 17);
    assert_eq!(sha256(&echo(&mut channel, &data).await), sha256(&data));
    assert!(channel.handle.key_exchanges() >= 2);
}

// spec: none
// RFC 8268 group 15 (vectors in dh_vectors.rs): here both sides must
// derive the same keys, with russh as the other side.
#[tokio::test]
async fn diffie_hellman_group15_agrees_with_another_implementation() {
    within(kex_with(
        "diffie-hellman-group15-sha512",
        russh::kex::DH_G15_SHA512,
    ))
    .await;
}

// spec: none
// RFC 8268 group 17 (vectors in dh_vectors.rs): here both sides must
// derive the same keys, with russh as the other side.
#[tokio::test]
async fn diffie_hellman_group17_agrees_with_another_implementation() {
    within(kex_with(
        "diffie-hellman-group17-sha512",
        russh::kex::DH_G17_SHA512,
    ))
    .await;
}

// spec: none
// RFC 4253, 6.2 "zlib" (rows tested in transport_messages.rs): here
// against russh's flate2, from the first SSH_MSG_NEWKEYS.
#[tokio::test]
async fn zlib_compresses_from_the_first_key_exchange() {
    within(async {
        let mut config = Config::new(USER);
        config.transport.compression = transport::Config::compressed();
        let (mut ssh, _) = connect_with(
            Behaviour {
                compression: Some(russh::compression::ZLIB),
                ..Behaviour::default()
            },
            config,
        )
        .await;
        let negotiated = *ssh.negotiated().unwrap();
        assert_eq!(negotiated.compression_client_to_server, "zlib");
        assert_eq!(negotiated.compression_server_to_client, "zlib");
        // The login itself is compressed with `zlib`.
        assert_eq!(
            ssh.authenticate_password(PASSWORD.as_bytes())
                .await
                .unwrap(),
            AuthOutcome::Success
        );
        let mut channel = ssh.open_subsystem("echo").await.unwrap();
        // Text that compresses, and bytes that do not.
        let text = b"the same line again and again\n".repeat(4000);
        assert_eq!(sha256(&echo(&mut channel, &text).await), sha256(&text));
        let noise = pattern(200_000, 3);
        assert_eq!(sha256(&echo(&mut channel, &noise).await), sha256(&noise));
        // The compression state lives through a key exchange.
        channel.handle.rekey();
        assert_eq!(sha256(&echo(&mut channel, &text).await), sha256(&text));
        assert!(channel.handle.key_exchanges() >= 2);
    })
    .await;
}

// spec: RFC4252:6:4 RFC4251:4.3:7
// RFC 4252, 6: after success the connection protocol's messages are
// handled; RFC 4251, 4.3: the server is not allowed to open channels.
#[tokio::test]
async fn requests_the_server_starts_are_answered_and_the_channel_lives() {
    within(async {
        let (mut ssh, _) = connect(Behaviour {
            server_requests: true,
            ..Behaviour::default()
        })
        .await;
        assert_eq!(
            ssh.authenticate_password(PASSWORD.as_bytes())
                .await
                .unwrap(),
            AuthOutcome::Success
        );
        let mut channel = ssh.open_subsystem("echo").await.unwrap();
        let mut got = Vec::new();
        while !got.ends_with(b"done") {
            match channel.reader.recv().await.unwrap() {
                Some(Incoming::Data(chunk)) => got.extend_from_slice(&chunk),
                other => panic!("unexpected {other:?}"),
            }
        }
        // "answered": the global request got its reply. "refused": the
        // channel the server tried to open was refused.
        assert_eq!(got, b"answeredrefuseddone");
        assert_eq!(channel.handle.exit_status(), Some(7));
        // None of it disturbed the channel.
        assert_eq!(echo(&mut channel, b"still here").await, b"still here");
        assert!(!channel.handle.is_closed());
    })
    .await;
}

// spec: none
// RFC 4254, 5.4 (rows tested in channel_messages.rs): SSH_MSG_CHANNEL_FAILURE
// for the subsystem is an error kind of its own.
#[tokio::test]
async fn a_subsystem_the_server_refuses_is_an_error_of_its_own() {
    within(async {
        let (mut ssh, seen) = connect(Behaviour::default()).await;
        assert_eq!(
            ssh.authenticate_password(PASSWORD.as_bytes())
                .await
                .unwrap(),
            AuthOutcome::Success
        );
        let e = ssh.open_subsystem("sftp").await.unwrap_err();
        assert_eq!(e.kind(), ClientErrorKind::SubsystemRefused);
        assert_eq!(seen.lock().unwrap().subsystems, ["sftp"]);
    })
    .await;
}
