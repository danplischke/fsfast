//! The async client, whole stack, against a real OpenSSH server started by
//! the test as the current user on a free port (no root, no shared
//! service): login by public key, the `sftp` subsystem carrying real SFTP
//! packets, key exchanges in the middle of a transfer, compression, and
//! the ways a connection ends. Every test skips with a message where
//! `/usr/sbin/sshd` is missing, and stops the server it started.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod client_common;
mod transport_common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use client_common::*;
use fsfast_ssh::auth::AlgorithmRefusal;
use fsfast_ssh::client::{
    AgentClient, AuthOutcome, Channel, Client, ClientErrorKind, Config, Incoming,
};
use fsfast_ssh::keys::{KeyAlgorithm, PrivateKey, PublicKey};
use fsfast_ssh::transport::{self, DisconnectReason};
use tokio::net::TcpStream;
use transport_common::{Sshd, SshdOptions, names};

fn user() -> String {
    let out = Command::new("id").arg("-un").output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A connection to `sshd` whose host key is checked against the server's
/// `.pub` file.
async fn connect_with(sshd: &Sshd, config: Config) -> Client<TcpStream> {
    let tcp = TcpStream::connect(("127.0.0.1", sshd.port)).await.unwrap();
    tcp.set_nodelay(true).unwrap();
    let expected = sshd.host_public_key_blob();
    let mut verifier = move |key: &[u8], _: &str| {
        if key == expected {
            Ok(())
        } else {
            Err("not the key of the test server".to_owned())
        }
    };
    Client::connect(tcp, config, &mut verifier)
        .await
        .unwrap_or_else(|e| panic!("connect: {e:?}\n{}", sshd.log()))
}

async fn connect(sshd: &Sshd) -> Client<TcpStream> {
    connect_with(sshd, Config::new(user())).await
}

/// Logs in with the server's client key and starts `sftp`.
async fn sftp_with(sshd: &Sshd, config: Config) -> (Sftp, fsfast_ssh::client::ConnectionHandle) {
    let mut ssh = connect_with(sshd, config).await;
    let outcome = ssh
        .authenticate_publickey(&sshd.client_key(), &[])
        .await
        .unwrap();
    assert_eq!(outcome, AuthOutcome::Success, "{}", sshd.log());
    let Channel {
        writer,
        reader,
        handle,
    } = ssh.open_subsystem("sftp").await.unwrap();
    (Sftp::new(writer, reader), handle)
}

/// Generates a key pair with `ssh-keygen` and lets it log in.
fn add_user_key(sshd: &Sshd, name: &str, key_type: &str, bits: Option<u32>) -> PathBuf {
    let path = sshd.dir.0.join(name);
    let mut command = Command::new("ssh-keygen");
    command
        .args(["-q", "-N", "", "-t", key_type, "-f"])
        .arg(&path);
    if let Some(bits) = bits {
        command.args(["-b", &bits.to_string()]);
    }
    assert!(command.status().unwrap().success());
    let public = std::fs::read_to_string(path.with_extension("pub")).unwrap();
    let authorized = sshd.dir.0.join("authorized_keys");
    let mut all = std::fs::read_to_string(&authorized).unwrap();
    all.push_str(&public);
    std::fs::write(&authorized, all).unwrap();
    path
}

fn load(path: &Path) -> PrivateKey {
    PrivateKey::from_bytes(&std::fs::read(path).unwrap(), None).unwrap()
}

/// A file of `len` patterned bytes in the server's directory.
fn make_file(sshd: &Sshd, name: &str, len: usize) -> (String, Vec<u8>) {
    let content = pattern(len, 0x5eed);
    let path = sshd.dir.0.join(name);
    std::fs::write(&path, &content).unwrap();
    (path.to_str().unwrap().to_owned(), content)
}

/// Kills the processes that serve connections of `sshd` (the children of
/// the listener and theirs), as a crash of the server would.
fn kill_sessions(sshd: &Sshd) {
    let pid = std::fs::read_to_string(sshd.dir.0.join("pid")).unwrap();
    let mut level = vec![pid.trim().to_owned()];
    let mut victims = Vec::new();
    while !level.is_empty() {
        let mut next = Vec::new();
        for parent in &level {
            let out = Command::new("pgrep").args(["-P", parent]).output().unwrap();
            for child in String::from_utf8_lossy(&out.stdout).split_whitespace() {
                next.push(child.to_owned());
            }
        }
        victims.extend(next.iter().cloned());
        level = next;
    }
    assert!(!victims.is_empty(), "no session process to kill");
    for pid in victims {
        let _ = Command::new("kill").args(["-9", &pid]).status();
    }
}

// spec: RFC4252:7:14 RFC4254:6.5:9
// RFC 4252, 7: "the list is not constrained by what was negotiated during
// key exchange": the server's host key is Ed25519 and a user key of every
// type we implement logs in. RFC 4253, 10: one SSH_MSG_SERVICE_REQUEST
// "ssh-userauth" is accepted by a real server before the first request;
// RFC 4252, 5.3: after SSH_MSG_USERAUTH_SUCCESS the session channel opens
// with no second service request, and messages from 80 on reach the
// connection layer (the subsystem answers SSH_FXP_INIT).
#[tokio::test]
async fn every_key_type_logs_in_and_starts_sftp() {
    let Some(sshd) = Sshd::start(&SshdOptions::default()) else {
        return;
    };
    within(async {
        for (key_type, bits, algorithm) in [
            ("ed25519", None, KeyAlgorithm::Ed25519),
            ("ecdsa", Some(256), KeyAlgorithm::EcdsaP256),
            ("ecdsa", Some(384), KeyAlgorithm::EcdsaP384),
            ("ecdsa", Some(521), KeyAlgorithm::EcdsaP521),
            ("rsa", Some(2048), KeyAlgorithm::Rsa),
        ] {
            let name = format!("user_{key_type}_{}", bits.unwrap_or(0));
            let key = load(&add_user_key(&sshd, &name, key_type, bits));
            assert_eq!(key.algorithm(), algorithm);
            let mut ssh = connect(&sshd).await;
            assert_eq!(ssh.negotiated().unwrap().host_key, "ssh-ed25519");
            assert!(!ssh.is_authenticated());
            // The probe: a server that wants a key says so.
            assert_eq!(
                ssh.authenticate_none().await.unwrap(),
                AuthOutcome::Failure {
                    partial_success: false
                }
            );
            assert_eq!(ssh.methods().unwrap().to_string(), "publickey");
            let outcome = ssh.authenticate_publickey(&key, &[]).await.unwrap();
            assert_eq!(outcome, AuthOutcome::Success, "{name}\n{}", sshd.log());
            assert!(ssh.is_authenticated());
            let channel = ssh.open_subsystem("sftp").await.unwrap();
            let mut sftp = Sftp::new(channel.writer, channel.reader);
            assert_eq!(sftp.init().await, 3, "{name}");
            channel.handle.disconnect().await;
        }
    })
    .await;
}

// spec: RFC8332:3.3:3
// RFC 8308, 3.1 "server-sig-algs" and RFC 8332, 3.3: an RSA key is
// offered under the SHA-2 name the server lists. One server accepts only
// rsa-sha2-256, another only rsa-sha2-512 (a signature under the other
// name is refused by PubkeyAcceptedAlgorithms); each login succeeds. The client does
// not wait for SSH_MSG_EXT_INFO: it arrives before the answer to the
// service request, so the list is known before the first key is offered.
#[tokio::test]
async fn an_rsa_key_signs_with_the_algorithm_of_server_sig_algs() {
    for accepted in ["rsa-sha2-256", "rsa-sha2-512"] {
        let Some(sshd) = Sshd::start(&SshdOptions {
            extra: format!("PubkeyAcceptedAlgorithms {accepted},ssh-ed25519\n"),
            ..SshdOptions::default()
        }) else {
            return;
        };
        within(async {
            let key = load(&add_user_key(&sshd, "user_rsa", "rsa", Some(3072)));
            let mut ssh = connect(&sshd).await;
            // Not known yet: the server sends it after its NEWKEYS, and
            // nothing was read since the key exchange finished.
            assert_eq!(
                ssh.authenticate_none().await.unwrap(),
                AuthOutcome::Failure {
                    partial_success: false
                }
            );
            let listed = ssh.server_sig_algs().expect("server-sig-algs").to_vec();
            assert!(listed.iter().any(|a| a == accepted), "{listed:?}");
            assert_eq!(
                listed.iter().filter(|a| a.starts_with("rsa-")).count(),
                1,
                "{listed:?}"
            );
            assert_eq!(
                ssh.signature_algorithm(KeyAlgorithm::Rsa, &[]),
                Ok(accepted)
            );
            // With that algorithm disabled by the caller nothing is left.
            assert_eq!(
                ssh.authenticate_publickey(&key, &names(&[accepted]))
                    .await
                    .unwrap(),
                AuthOutcome::NotOffered(AlgorithmRefusal::NotAccepted)
            );
            let outcome = ssh.authenticate_publickey(&key, &[]).await.unwrap();
            assert_eq!(outcome, AuthOutcome::Success, "{}", sshd.log());
            let channel = ssh.open_subsystem("sftp").await.unwrap();
            channel.handle.disconnect().await;
            let log = sshd.log();
            assert!(
                log.contains(&format!("Accepted publickey for {}", user())),
                "{log}"
            );
        })
        .await;
    }
}

/// A running `ssh-agent` holding one key; stopped on drop.
struct Agent {
    child: Child,
    dir: PathBuf,
    socket: PathBuf,
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Agent {
    /// `None` (with a message) when ssh-agent is not installed. An agent
    /// that is there and does not work is a failure, not a skip (code
    /// review 2026-12-22, item C).
    fn start(tag: &str, keys: &[&Path]) -> Option<Self> {
        // A short name: a Unix socket address holds about 100 bytes. A
        // temporary directory with a long path (TMPDIR of a CI runner)
        // is replaced by /tmp.
        let name = format!("fsc-{}-{tag}", std::process::id());
        let mut dir = std::env::temp_dir().join(&name);
        if dir.join("a.sock").as_os_str().len() > 100 {
            dir = Path::new("/tmp").join(&name);
        }
        let socket = dir.join("a.sock");
        assert!(
            socket.as_os_str().len() <= 100,
            "{} is too long for a socket",
            socket.display()
        );
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let child = Command::new("ssh-agent")
            .arg("-D")
            .arg("-a")
            .arg(&socket)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let child = match child {
            Ok(child) => child,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("skipped: ssh-agent is not installed");
                let _ = std::fs::remove_dir_all(&dir);
                return None;
            }
            Err(e) => panic!("cannot run ssh-agent: {e}"),
        };
        let agent = Self { child, dir, socket };
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !agent.socket.exists() {
            assert!(
                std::time::Instant::now() <= deadline,
                "ssh-agent did not create its socket in 10 s"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        for key in keys {
            let added = Command::new("ssh-add")
                .arg(key)
                .env("SSH_AUTH_SOCK", &agent.socket)
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert!(
                added.status.success(),
                "ssh-add failed: {}",
                String::from_utf8_lossy(&added.stderr)
            );
        }
        Some(agent)
    }
}

// spec: RFC4252:7:20
// RFC 4252, 7: "the client MAY then send a signature generated using the
// private key" after SSH_MSG_USERAUTH_PK_OK. A real ssh-agent holds the
// keys; the server is asked about each key first, the agent signs only
// for the accepted one, and OpenSSH accepts the login. A key the server
// does not know costs no signature, an RSA key is signed with the SHA-2
// flag of the algorithm the server lists.
#[tokio::test]
async fn keys_of_a_real_agent_log_in() {
    let Some(sshd) = Sshd::start(&SshdOptions::default()) else {
        return;
    };
    let rsa = add_user_key(&sshd, "agent_rsa", "rsa", Some(2048));
    // A key the server does not accept.
    let stranger = sshd.dir.0.join("stranger");
    assert!(
        Command::new("ssh-keygen")
            .args(["-q", "-N", "", "-t", "ed25519", "-f"])
            .arg(&stranger)
            .status()
            .unwrap()
            .success()
    );
    let client_key = sshd.dir.0.join("client_key");
    let Some(agent) = Agent::start("login", &[&stranger, &client_key, &rsa]) else {
        return;
    };
    within(async {
        let mut agent_client = AgentClient::connect(&agent.socket).await.unwrap();
        let identities = agent_client.identities().await.unwrap();
        assert_eq!(identities.len(), 3);
        let mut outcomes = Vec::new();
        for identity in &identities {
            let key = PublicKey::from_blob(&identity.key_blob).unwrap();
            let mut ssh = connect(&sshd).await;
            let outcome = ssh
                .authenticate_agent(&mut agent_client, &key, &[])
                .await
                .unwrap();
            if outcome == AuthOutcome::Success {
                let channel = ssh.open_subsystem("sftp").await.unwrap();
                let mut sftp = Sftp::new(channel.writer, channel.reader);
                assert_eq!(sftp.init().await, 3);
                channel.handle.disconnect().await;
            }
            outcomes.push((key.algorithm(), outcome));
        }
        assert_eq!(
            outcomes,
            [
                (
                    KeyAlgorithm::Ed25519,
                    AuthOutcome::Failure {
                        partial_success: false
                    }
                ),
                (KeyAlgorithm::Ed25519, AuthOutcome::Success),
                (KeyAlgorithm::Rsa, AuthOutcome::Success),
            ],
            "{}",
            sshd.log()
        );
        // The same connection goes on to the next key after a refusal.
        let mut ssh = connect(&sshd).await;
        let mut last = None;
        for identity in &identities {
            let key = PublicKey::from_blob(&identity.key_blob).unwrap();
            let outcome = ssh
                .authenticate_agent(&mut agent_client, &key, &[])
                .await
                .unwrap();
            last = Some(outcome.clone());
            if outcome == AuthOutcome::Success {
                break;
            }
        }
        assert_eq!(last, Some(AuthOutcome::Success));
    })
    .await;
}

// spec: RFC4254:6.5:9 RFC4253:9:3 RFC4253:7.3:1
// RFC 4254, 6.5: "This last form executes a predefined subsystem": after
// SSH_MSG_CHANNEL_SUCCESS the channel carries SFTP. An 8 MiB file is read
// with 64 requests in flight while both sides keep replacing the keys
// (RFC 4253, 9: "either party MAY initiate the re-exchange"; the server
// after every megabyte, we after every megabyte and on request), and the
// bytes that arrive hash to what is on disk. The session identifier of
// the first exchange stays in use: a connection whose keys were replaced
// many times still passes every packet's MAC.
#[tokio::test]
async fn a_pipelined_transfer_survives_key_exchanges_from_both_sides() {
    let Some(sshd) = Sshd::start(&SshdOptions {
        rekey_limit: Some("1M"),
        ..SshdOptions::default()
    }) else {
        return;
    };
    within(async {
        let (path, content) = make_file(&sshd, "big", 8 * 1024 * 1024 + 12_345);
        let mut config = Config::new(user());
        config.transport.rekey_bytes = 1024 * 1024;
        let (mut sftp, handle) = sftp_with(&sshd, config).await;
        assert_eq!(sftp.init().await, 3);
        assert_eq!(handle.key_exchanges(), 1);
        let file = sftp.open(&path, 1).await;
        let asked = &handle;
        let got = sftp
            .read_pipelined(&file, content.len(), 32 * 1024, 64, |done| {
                // And two on request, in the middle of the stream.
                if done == 50 || done == 150 {
                    asked.rekey();
                }
            })
            .await
            .unwrap();
        assert_eq!(sha256(&got), sha256(&content));
        // 8 MiB in, at a megabyte per key: at least seven exchanges
        // beyond the first, whoever started them.
        let exchanges = handle.key_exchanges();
        assert!(exchanges >= 8, "{exchanges} key exchanges");
        let negotiated = handle.negotiated().unwrap();
        assert_eq!(negotiated.kex, "mlkem768x25519-sha256");
        assert!(sftp.stderr.is_empty());
        // The reader got the data in chunks of whole socket reads, not
        // one per SSH packet.
        let packets = content.len() / (32 * 1024);
        assert!(
            sftp.chunks.len() < packets * 2,
            "{} chunks",
            sftp.chunks.len()
        );
        handle.disconnect().await;
        assert!(handle.is_closed());
        assert_eq!(handle.error(), None);
    })
    .await;
}

// spec: OPENSSH-PROTOCOL:1.2:2
// OpenSSH PROTOCOL, 1.2 "zlib@openssh.com": compression starts after
// SSH_MSG_USERAUTH_SUCCESS in both directions. If either side started at
// the wrong packet the first compressed message would fail to inflate; a
// compressible file is written and read back whole, and both directions
// report the method.
#[tokio::test]
async fn delayed_compression_starts_at_userauth_success() {
    let Some(sshd) = Sshd::start(&SshdOptions {
        compression: true,
        ..SshdOptions::default()
    }) else {
        return;
    };
    within(async {
        let mut config = Config::new(user());
        config.transport.compression = transport::Config::compressed();
        let (mut sftp, handle) = sftp_with(&sshd, config).await;
        let negotiated = handle.negotiated().unwrap();
        assert_eq!(negotiated.compression_client_to_server, "zlib@openssh.com");
        assert_eq!(negotiated.compression_server_to_client, "zlib@openssh.com");
        assert_eq!(sftp.init().await, 3);
        // Text that compresses, 3 MiB of it.
        let line = b"the quick brown fox jumps over the lazy dog 0123456789\n";
        let content: Vec<u8> = line.iter().copied().cycle().take(3 * 1024 * 1024).collect();
        let path = sshd.dir.0.join("written");
        let file = sftp.open(path.to_str().unwrap(), 0x1a).await;
        let mut id = 1000;
        for (i, piece) in content.chunks(32 * 1024).enumerate() {
            let packet = write_packet(id, &file, (i * 32 * 1024) as u64, piece);
            sftp.writer.send(Bytes::from(packet)).await.unwrap();
            id += 1;
        }
        for _ in 1000..id {
            let status = sftp.expect(FXP_STATUS).await;
            assert_eq!(&status[4..8], &[0, 0, 0, 0], "SSH_FX_OK");
        }
        assert_eq!(sha256(&std::fs::read(&path).unwrap()), sha256(&content));
        let read_handle = sftp.open(path.to_str().unwrap(), 1).await;
        let got = sftp
            .read_pipelined(&read_handle, content.len(), 32 * 1024, 32, |_| {})
            .await
            .unwrap();
        assert_eq!(sha256(&got), sha256(&content));
        handle.disconnect().await;
    })
    .await;
}

// spec: RFC4252:7:9
// RFC 4252, 5.1: "If the server rejects the authentication request, it
// MUST respond with" SSH_MSG_USERAUTH_FAILURE. A key the server does not
// know is refused, the connection stays usable, and the right key then
// logs in on it.
#[tokio::test]
async fn a_wrong_key_is_refused_and_the_right_one_still_works() {
    let Some(sshd) = Sshd::start(&SshdOptions::default()) else {
        return;
    };
    within(async {
        let wrong = sshd.dir.0.join("wrong");
        assert!(
            Command::new("ssh-keygen")
                .args(["-q", "-N", "", "-t", "ecdsa", "-f"])
                .arg(&wrong)
                .status()
                .unwrap()
                .success()
        );
        let mut ssh = connect(&sshd).await;
        assert_eq!(
            ssh.authenticate_publickey(&load(&wrong), &[])
                .await
                .unwrap(),
            AuthOutcome::Failure {
                partial_success: false
            }
        );
        assert!(ssh.allows("publickey"));
        assert!(!ssh.is_authenticated());
        // Not logged in: no channel.
        let outcome = ssh
            .authenticate_publickey(&sshd.client_key(), &[])
            .await
            .unwrap();
        assert_eq!(outcome, AuthOutcome::Success);
        ssh.disconnect().await;
    })
    .await;
}

// spec: RFC4253:8:5
// RFC 4253, 8: "C verifies that K_S really is the host key for S". The
// verifier sees the server's key blob and the negotiated algorithm; when
// it says no, the connection ends before SSH_MSG_NEWKEYS with reason
// HOST_KEY_NOT_VERIFIABLE, the verifier's reason is the error, and the
// server's log shows a client that left during the key exchange without
// ever asking for a service.
#[tokio::test]
async fn a_host_key_the_verifier_rejects_ends_the_connection() {
    let Some(sshd) = Sshd::start(&SshdOptions::default()) else {
        return;
    };
    within(async {
        let tcp = TcpStream::connect(("127.0.0.1", sshd.port)).await.unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        let mut verifier = move |key: &[u8], algorithm: &str| {
            record
                .lock()
                .unwrap()
                .push((key.to_vec(), algorithm.to_owned()));
            Err::<(), _>("this key is not in known_hosts".to_owned())
        };
        let error = Client::connect(tcp, Config::new(user()), &mut verifier)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), ClientErrorKind::HostKeyRejected);
        assert_eq!(error.message(), "this key is not in known_hosts");
        assert_eq!(
            error.reason(),
            Some(DisconnectReason::HOST_KEY_NOT_VERIFIABLE)
        );
        assert_eq!(
            *seen.lock().unwrap(),
            [(sshd.host_public_key_blob(), "ssh-ed25519".to_owned())]
        );
        // The server read our SSH_MSG_DISCONNECT.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let log = sshd.log();
            if log.contains("this key is not in known_hosts") || log.contains("disconnect") {
                assert!(!log.contains("Accepted"), "{log}");
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{log}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
}

// spec: none
// A connection can die at any moment: the server's processes are killed
// in the middle of a transfer. Both halves and the handle report the same
// error, exactly what happened (the peer closed the socket), and nothing
// hangs. Not from a specification: it is what `fsfast-sftp` relies on to
// fail its requests and reconnect.
#[tokio::test]
async fn a_server_killed_in_mid_transfer_fails_both_halves() {
    let Some(sshd) = Sshd::start(&SshdOptions::default()) else {
        return;
    };
    within(async {
        let (path, content) = make_file(&sshd, "big", 16 * 1024 * 1024);
        let (mut sftp, handle) = sftp_with(&sshd, Config::new(user())).await;
        assert_eq!(sftp.init().await, 3);
        let file = sftp.open(&path, 1).await;
        let mut killed = false;
        let result = sftp
            .read_pipelined(&file, content.len(), 32 * 1024, 64, |done| {
                if done == 40 && !killed {
                    killed = true;
                    kill_sessions(&sshd);
                }
            })
            .await;
        let error = result.expect_err("the transfer cannot complete");
        assert!(
            matches!(
                error.kind(),
                ClientErrorKind::ConnectionClosed | ClientErrorKind::Io
            ),
            "{error:?}"
        );
        // The same error everywhere, and at once.
        assert_eq!(handle.closed().await, Some(error.clone()));
        assert!(handle.is_closed());
        // What had arrived before the end is still delivered, then the
        // reader reports the error too.
        let reader_error = loop {
            match sftp.reader.recv().await {
                Ok(Some(_)) => {}
                Ok(None) => panic!("an orderly end after a killed server"),
                Err(e) => break e,
            }
        };
        assert_eq!(reader_error, error);
        assert_eq!(
            sftp.writer.send(Bytes::from_static(b"late")).await,
            Err(error)
        );
    })
    .await;
}

// spec: RFC4253:11.1:1 RFC4253:11.1:2 RFC4254:5.3:7
// RFC 4253, 11.1: SSH_MSG_DISCONNECT with reason
// SSH_DISCONNECT_BY_APPLICATION (11) ends the connection: OpenSSH logs
// the reason it received, the reader sees an orderly end and a later send
// fails as "closed". RFC 4254, 5.3: closing the channel from our side
// (EOF, CLOSE) is answered by the server's CLOSE, after which the
// connection ends in good order too, and the subsystem's exit status was
// taken on the way.
#[tokio::test]
async fn disconnect_and_channel_close_end_the_connection_in_good_order() {
    let Some(sshd) = Sshd::start(&SshdOptions::default()) else {
        return;
    };
    within(async {
        // Disconnect.
        let (mut sftp, handle) = sftp_with(&sshd, Config::new(user())).await;
        assert_eq!(sftp.init().await, 3);
        handle.disconnect().await;
        assert_eq!(handle.error(), None);
        assert_eq!(sftp.reader.recv().await, Ok(None));
        let late = sftp.writer.send(Bytes::from_static(b"x")).await;
        assert_eq!(late.unwrap_err().kind(), ClientErrorKind::Closed);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !sshd.log().contains("Received disconnect from 127.0.0.1") {
            assert!(std::time::Instant::now() < deadline, "{}", sshd.log());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(sshd.log().contains(":11: "), "{}", sshd.log());

        // Half-close: after our EOF the subsystem exits; the server
        // reports its exit status, sends EOF and closes, and we close
        // back.
        let (mut sftp, handle) = sftp_with(&sshd, Config::new(user())).await;
        assert_eq!(sftp.init().await, 3);
        sftp.writer.eof().await.unwrap();
        assert_eq!(sftp.reader.recv().await, Ok(Some(Incoming::Eof)));
        assert_eq!(sftp.reader.recv().await, Ok(None));
        assert_eq!(handle.closed().await, None);
        assert_eq!(handle.exit_status(), Some(0));
        let late = sftp.writer.send(Bytes::from_static(b"x")).await;
        assert_eq!(late.unwrap_err().kind(), ClientErrorKind::ChannelClosed);

        // Close: EOF and CLOSE from our side, the server's CLOSE ends
        // the connection; what it sends in between is not delivered.
        let (mut sftp, handle) = sftp_with(&sshd, Config::new(user())).await;
        assert_eq!(sftp.init().await, 3);
        sftp.writer.close().await.unwrap();
        assert_eq!(sftp.reader.recv().await, Ok(None));
        assert_eq!(handle.closed().await, None);
    })
    .await;
}

// spec: RFC4254:6.5:7
// RFC 4254, 5.4: a request the server does not grant is answered with
// SSH_MSG_CHANNEL_FAILURE. OpenSSH has no subsystem of this name: opening
// it fails with the precise kind, and no half of a channel is handed out.
#[tokio::test]
async fn an_unknown_subsystem_is_refused() {
    let Some(sshd) = Sshd::start(&SshdOptions::default()) else {
        return;
    };
    within(async {
        let mut ssh = connect(&sshd).await;
        ssh.authenticate_publickey(&sshd.client_key(), &[])
            .await
            .unwrap();
        let error = ssh.open_subsystem("no-such-subsystem").await.unwrap_err();
        assert_eq!(error.kind(), ClientErrorKind::SubsystemRefused);
        assert!(error.message().contains("no-such-subsystem"), "{error}");
    })
    .await;
}

// spec: RFC4254:5.2:1
// RFC 4254, 5.2: the window "specifies how many bytes the other party can
// send before it must wait for the window to be adjusted". Security
// review 2026-12-22, open item 3, against a real server: 4 MiB are asked
// for at once and the reader then does nothing for two seconds (twenty
// keepalive intervals, with a limit of two unanswered requests). OpenSSH
// sends what its window allows and waits; it answers the keepalive
// requests all the while, so the connection stays; what waits for the
// reader is the queue's limit and one window, not the file; and when the
// reader reads, the window is given back and the whole file arrives.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reader_that_pauses_holds_a_real_server_at_the_window() {
    let Some(sshd) = Sshd::start(&SshdOptions::default()) else {
        return;
    };
    within(async {
        const QUEUE: usize = 64 * 1024;
        const WINDOW: usize = 256 * 1024;
        const CHUNK: usize = 32 * 1024;
        const SIZE: usize = 4 * 1024 * 1024;
        let (path, content) = make_file(&sshd, "paused", SIZE);
        let mut config = Config::new(user());
        // A second without a byte from the server before it is given up:
        // a real server on a busy machine gets that long (code review
        // 2026-12-22, item C; it was 300 ms).
        config.keepalive_interval = Some(Duration::from_millis(250));
        config.keepalive_max = 3;
        config.recv_queue_bytes = QUEUE;
        config.channel.initial_window = WINDOW as u32;
        let limit = config.recv_queue_limit();
        let (mut sftp, handle) = sftp_with(&sshd, config).await;
        assert_eq!(sftp.init().await, 3);
        let file = sftp.open(&path, 1).await;

        // Every read of the file in one send.
        let mut batch = Vec::new();
        for i in 0..SIZE / CHUNK {
            batch.extend_from_slice(&read_packet(
                100 + i as u32,
                &file,
                (i * CHUNK) as u64,
                CHUNK as u32,
            ));
        }
        sftp.writer.send(Bytes::from(batch)).await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!handle.is_closed(), "{:?}\n{}", handle.error(), sshd.log());
        // The queue's limit, what one read of the socket adds, one
        // window, and the cost of the pieces: a small part of the file.
        let peaks = handle.buffer_peaks();
        let bound = QUEUE + 128 * 1024 + WINDOW + peaks.recv_queue_items * 128;
        assert!(
            peaks.recv_queue_cost >= WINDOW && peaks.recv_queue_cost <= bound,
            "{peaks:?}; the bound is {bound}"
        );
        assert!(peaks.recv_queue_cost <= limit, "{peaks:?}");

        // The reader reads: every reply comes, the file is whole.
        let mut got = vec![0u8; SIZE];
        for _ in 0..SIZE / CHUNK {
            let (ty, body) = sftp.next().await.unwrap().expect("the channel ended");
            assert_eq!(ty, FXP_DATA, "reply {body:?}");
            let id = u32::from_be_bytes(body[..4].try_into().unwrap()) as usize;
            let len = u32::from_be_bytes(body[4..8].try_into().unwrap()) as usize;
            assert_eq!(len, CHUNK);
            let offset = (id - 100) * CHUNK;
            got[offset..offset + len].copy_from_slice(&body[8..8 + len]);
        }
        assert_eq!(sha256(&got), sha256(&content));
        assert!(sftp.stderr.is_empty());
        handle.disconnect().await;
        assert_eq!(handle.error(), None);
    })
    .await;
}

// spec: none
// OpenSSH's client and server keep a connection alive with
// "keepalive@openssh.com" global requests (ssh_config(5),
// ServerAliveInterval; sshd_config(5), ClientAliveInterval), each in its
// own half of this test (code review 2026-12-22, item C: in one
// connection our requests arrive more often than the server's interval,
// and sshd asks only when "no data has been received from the client",
// so it never asked and our answers were not tested).
//
// * Ours are answered by a real server: an idle connection with an
//   interval of 250 ms and a limit of three unanswered requests lives
//   for two and a half seconds. Unanswered, it would end after one.
// * The server's are answered by us: with our own keepalive off, sshd
//   (ClientAliveInterval 1, ClientAliveCountMax 1) asks after each
//   second of silence and ends the connection at the second timeout
//   when its request went unanswered ("Timeout, client not responding").
//   The connection is idle for three and a half seconds and lives.
//   While a channel is open sshd asks on the channel (a channel request
//   "keepalive@openssh.com" that wants a reply: serverloop.c,
//   client_alive_check), and SSH_MSG_CHANNEL_FAILURE is our answer.
//   Seen to fail in this half, and only in this half, with a client
//   that does not answer such a request.
//
// The times are real and a real server's. A machine that stops this
// process or sshd for a whole second can fail the test; one that is
// slower than that only makes sshd ask more often.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keepalives_are_sent_and_answered() {
    let Some(sshd) = Sshd::start(&SshdOptions {
        extra: "ClientAliveInterval 1\nClientAliveCountMax 1\n".to_owned(),
        ..SshdOptions::default()
    }) else {
        return;
    };
    within(async {
        let (path, content) = make_file(&sshd, "small", 100_000);
        for (ours, idle) in [
            (
                Some(Duration::from_millis(250)),
                Duration::from_millis(2500),
            ),
            (None, Duration::from_millis(3500)),
        ] {
            let mut config = Config::new(user());
            config.keepalive_interval = ours;
            config.keepalive_max = 3;
            let (mut sftp, handle) = sftp_with(&sshd, config).await;
            assert_eq!(sftp.init().await, 3);
            tokio::time::sleep(idle).await;
            assert!(
                !handle.is_closed(),
                "our keepalive {ours:?}: {:?}\n{}",
                handle.error(),
                sshd.log()
            );
            assert!(
                !sshd.log().contains("client not responding"),
                "our keepalive {ours:?}: {}",
                sshd.log()
            );
            // Still a working SFTP session.
            let file = sftp.open(&path, 1).await;
            let got = sftp
                .read_pipelined(&file, content.len(), 32 * 1024, 4, |_| {})
                .await
                .unwrap();
            assert_eq!(got, content);
            handle.disconnect().await;
        }
    })
    .await;
}

// spec: RFC4251:4.1:11
// `ssh-keygen -l` prints a key's SHA-256 fingerprint (base64 without
// padding); ours must be the same text, because it is what a user
// compares with the server's when a host key is unknown.
#[test]
fn a_fingerprint_reads_as_ssh_keygen_prints_it() {
    if !transport_common::sshd_available() {
        return;
    }
    let dir = transport_common::TempDir::new("fingerprint");
    for (key_type, bits) in [("ed25519", "256"), ("ecdsa", "384"), ("rsa", "2048")] {
        let path = dir.0.join(key_type);
        assert!(
            Command::new("ssh-keygen")
                .args(["-q", "-N", "", "-t", key_type, "-b", bits, "-f"])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let out = Command::new("ssh-keygen")
            .args(["-l", "-E", "sha256", "-f"])
            .arg(path.with_extension("pub"))
            .output()
            .unwrap();
        let printed = String::from_utf8(out.stdout).unwrap();
        let expected = printed.split_whitespace().nth(1).unwrap();
        assert!(expected.starts_with("SHA256:"), "{printed}");
        assert_eq!(load(&path).public_key().fingerprint(), expected);
    }
}

/// One connection: what offering `key` gives, the server's
/// `server-sig-algs`, the algorithms the key would be sent with, and
/// whether SFTP started after a success. Boxed: the futures of several
/// connections in one test body overflow a test thread's stack in a debug
/// build.
type KeyAttempt = (
    AuthOutcome,
    Vec<String>,
    Result<Vec<&'static str>, AlgorithmRefusal>,
);

fn offer_key<'a>(
    sshd: &'a Sshd,
    config: Config,
    key: &'a PrivateKey,
    disabled: &'a [String],
) -> std::pin::Pin<Box<dyn Future<Output = KeyAttempt> + 'a>> {
    Box::pin(async move {
        let mut ssh = connect_with(sshd, config).await;
        let outcome = ssh.authenticate_publickey(key, disabled).await.unwrap();
        let listed = ssh.server_sig_algs().expect("server-sig-algs").to_vec();
        let candidates = ssh.signature_algorithms(KeyAlgorithm::Rsa, disabled);
        if outcome == AuthOutcome::Success {
            let channel = ssh.open_subsystem("sftp").await.unwrap();
            let mut sftp = Sftp::new(channel.writer, channel.reader);
            assert_eq!(sftp.init().await, 3);
            channel.handle.disconnect().await;
        }
        (outcome, listed, candidates)
    })
}

fn offer_agent_key<'a>(
    sshd: &'a Sshd,
    config: Config,
    agent: &'a mut AgentClient,
    key: &'a PublicKey,
) -> std::pin::Pin<Box<dyn Future<Output = AuthOutcome> + 'a>> {
    Box::pin(async move {
        let mut ssh = connect_with(sshd, config).await;
        let outcome = ssh.authenticate_agent(agent, key, &[]).await.unwrap();
        if outcome == AuthOutcome::Success {
            let channel = ssh.open_subsystem("sftp").await.unwrap();
            channel.handle.disconnect().await;
        }
        outcome
    })
}

// spec: RFC8332:3.3:2 RFC8332:5.2:1 RFC4253:6.6:20
// RFC 4253, 6.6: "Signing and verifying using this key format [ssh-rsa]
// is performed according to the RSASSA-PKCS1-v1_5 scheme ... using the
// SHA-1 hash." A real OpenSSH server that accepts RSA user keys under
// "ssh-rsa" only (`PubkeyAcceptedAlgorithms ssh-rsa`, as OpenSSH before
// 7.2 behaves). Without `allow_ssh_rsa_sha1` nothing is sent for the key
// and the refusal names the option; with it the login succeeds, with keys
// of 2048 and 4096 bits in memory and with a key held by a real
// ssh-agent, and the server's log names the key as accepted.
#[tokio::test]
async fn a_server_that_takes_only_ssh_rsa_is_logged_into_with_the_option_alone() {
    let Some(sshd) = Sshd::start(&SshdOptions {
        extra: "PubkeyAcceptedAlgorithms ssh-rsa\n".into(),
        ..SshdOptions::default()
    }) else {
        return;
    };
    within(async {
        let small_path = add_user_key(&sshd, "user_rsa_2048", "rsa", Some(2048));
        let small = load(&small_path);
        let large = load(&add_user_key(&sshd, "user_rsa_4096", "rsa", Some(4096)));
        let allowing = || Config {
            allow_ssh_rsa_sha1: true,
            ..Config::new(user())
        };
        let accepted = || {
            sshd.log()
                .matches(&format!("Accepted publickey for {}", user()))
                .count()
        };

        // Off (the default): the server's list has "ssh-rsa" and no
        // rsa-sha2 name, so the key is not offered at all.
        let (outcome, listed, candidates) =
            offer_key(&sshd, Config::new(user()), &small, &[]).await;
        assert_eq!(
            outcome,
            AuthOutcome::NotOffered(AlgorithmRefusal::OnlySha1),
            "{}",
            sshd.log()
        );
        assert_eq!(listed, ["ssh-rsa"]);
        assert_eq!(candidates, Err(AlgorithmRefusal::OnlySha1));
        assert!(
            AlgorithmRefusal::OnlySha1
                .to_string()
                .contains("allow_ssh_rsa_sha1")
        );
        assert_eq!(accepted(), 0, "{}", sshd.log());

        // On: both key sizes log in and SFTP starts.
        for key in [&small, &large] {
            let (outcome, _, candidates) = offer_key(&sshd, allowing(), key, &[]).await;
            assert_eq!(candidates, Ok(vec!["ssh-rsa"]));
            assert_eq!(outcome, AuthOutcome::Success, "{}", sshd.log());
        }
        assert_eq!(accepted(), 2, "{}", sshd.log());
        // On, but the caller disabled the name: not offered.
        let disabled = names(&["ssh-rsa"]);
        let (outcome, _, _) = offer_key(&sshd, allowing(), &small, &disabled).await;
        assert_eq!(outcome, AuthOutcome::NotOffered(AlgorithmRefusal::OnlySha1));
        assert_eq!(accepted(), 2, "{}", sshd.log());

        // The key in an agent: the same rule.
        let Some(agent) = Agent::start("sha1", &[&small_path]) else {
            return;
        };
        let mut agent_client = AgentClient::connect(&agent.socket).await.unwrap();
        let identities = agent_client.identities().await.unwrap();
        let key = PublicKey::from_blob(&identities[0].key_blob).unwrap();
        assert_eq!(
            offer_agent_key(&sshd, Config::new(user()), &mut agent_client, &key).await,
            AuthOutcome::NotOffered(AlgorithmRefusal::OnlySha1)
        );
        assert_eq!(
            offer_agent_key(&sshd, allowing(), &mut agent_client, &key).await,
            AuthOutcome::Success,
            "{}",
            sshd.log()
        );
        assert_eq!(accepted(), 3, "{}", sshd.log());
    })
    .await;
}

// spec: RFC8332:5.2:1 RFC4253:6.6:20
// The other direction of the same option: a real OpenSSH server whose
// only host key algorithm is "ssh-rsa" (`HostKeyAlgorithms ssh-rsa`).
// Without `allow_ssh_rsa_sha1` the connection fails as "no common
// algorithm" and the message names the option; with it the server's
// SHA-1 signature on the exchange hash verifies, the verifier is told the
// algorithm is "ssh-rsa", and the login goes through.
#[tokio::test]
async fn a_server_with_only_an_ssh_rsa_host_key_needs_the_option() {
    let Some(sshd) = Sshd::start(&SshdOptions {
        host_key_type: "rsa",
        host_key_bits: Some(2048),
        host_key_algorithms: Some("ssh-rsa".into()),
        ..SshdOptions::default()
    }) else {
        return;
    };
    within(async {
        let tcp = TcpStream::connect(("127.0.0.1", sshd.port)).await.unwrap();
        let mut never = |_: &[u8], _: &str| -> Result<(), String> {
            panic!("no host key may be shown without the option")
        };
        let error = Client::connect(tcp, Config::new(user()), &mut never)
            .await
            .map(|_| ())
            .unwrap_err();
        assert_eq!(error.kind(), ClientErrorKind::NoCommonAlgorithm, "{error}");
        assert!(error.message().contains("allow_ssh_rsa_sha1"), "{error}");
        assert!(error.message().contains("ssh-rsa"), "{error}");

        let tcp = TcpStream::connect(("127.0.0.1", sshd.port)).await.unwrap();
        let expected = sshd.host_public_key_blob();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        let mut verifier = move |key: &[u8], algorithm: &str| {
            record.lock().unwrap().push(algorithm.to_owned());
            if key == expected {
                Ok(())
            } else {
                Err("not the key of the test server".to_owned())
            }
        };
        let config = Config {
            allow_ssh_rsa_sha1: true,
            ..Config::new(user())
        };
        let mut ssh = Client::connect(tcp, config, &mut verifier)
            .await
            .unwrap_or_else(|e| panic!("connect: {e:?}\n{}", sshd.log()));
        assert_eq!(*seen.lock().unwrap(), ["ssh-rsa"]);
        let outcome = ssh
            .authenticate_publickey(&sshd.client_key(), &[])
            .await
            .unwrap();
        assert_eq!(outcome, AuthOutcome::Success, "{}", sshd.log());
        let channel = ssh.open_subsystem("sftp").await.unwrap();
        channel.handle.disconnect().await;

        // A caller that set the transport's own flag keeps its own list:
        // here one without "ssh-rsa", so the option adds nothing.
        let tcp = TcpStream::connect(("127.0.0.1", sshd.port)).await.unwrap();
        let mut config = Config {
            allow_ssh_rsa_sha1: true,
            ..Config::new(user())
        };
        config.transport.allow_ssh_rsa_sha1 = true;
        let mut accept = |_: &[u8], _: &str| Ok::<(), String>(());
        let error = Client::connect(tcp, config, &mut accept)
            .await
            .map(|_| ())
            .unwrap_err();
        assert_eq!(error.kind(), ClientErrorKind::NoCommonAlgorithm, "{error}");
    })
    .await;
}
