//! The agent codec against a real `ssh-agent` (OpenSSH), started by the
//! test on a socket in a temporary directory and stopped when the test
//! ends. The test keys of `tests/data/keys` are added with `ssh-add`; the
//! agent's signatures are verified with aws-lc-rs (`keys_common::verify`).
//!
//! Unix only: `ssh-agent -a` listens on a Unix-domain socket (the test
//! uses a blocking `std::os::unix::net::UnixStream`; on Windows the agent
//! is a named pipe, which is the driver's to open). Skipped with a message
//! when `ssh-agent` or `ssh-add` cannot be run.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod auth_common;
mod keys_common;

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use auth_common::*;
use fsfast_ssh::ErrorKind;
use fsfast_ssh::agent::{self, Reply};
use fsfast_ssh::keys::PublicKey;

const KEYS: &[(&str, &[&str])] = &[
    ("openssh_ed25519", &["ssh-ed25519"]),
    ("openssh_ecdsa_p256", &["ecdsa-sha2-nistp256"]),
    ("openssh_ecdsa_p384", &["ecdsa-sha2-nistp384"]),
    ("openssh_ecdsa_p521", &["ecdsa-sha2-nistp521"]),
    ("openssh_rsa_2048", &["rsa-sha2-256", "rsa-sha2-512"]),
];

/// A running `ssh-agent` and its directory; both go away on drop.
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
    /// Starts an agent and adds the test keys; `None` (with a message)
    /// when the programs are not installed. Programs that are there and
    /// do not work are a failure, not a skip (code review 2026-12-22,
    /// item C).
    fn start(tag: &str) -> Option<Self> {
        // A short name: a Unix socket address holds about 100 bytes. A
        // temporary directory with a long path (TMPDIR of a CI runner)
        // is replaced by /tmp.
        let name = format!("fsa-{}-{tag}", std::process::id());
        let mut dir = std::env::temp_dir().join(&name);
        if !socket_usable(&dir.join("agent.sock")) {
            dir = Path::new("/tmp").join(&name);
        }
        assert!(
            socket_usable(&dir.join("agent.sock")),
            "{} is too long for a socket",
            dir.display()
        );
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let socket = dir.join("agent.sock");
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
        let deadline = Instant::now() + Duration::from_secs(10);
        while !agent.socket.exists() {
            assert!(
                Instant::now() <= deadline,
                "ssh-agent did not create its socket in 10 s"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        for (name, _) in KEYS {
            // ssh-add refuses a key file that others can read.
            let copy = agent.dir.join(name);
            std::fs::write(&copy, keys_common::data(name)).unwrap();
            std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o600)).unwrap();
            let added = Command::new("ssh-add")
                .arg(&copy)
                .env("SSH_AUTH_SOCK", &agent.socket)
                .stdin(Stdio::null())
                .output();
            match added {
                Ok(out) if out.status.success() => {}
                Ok(out) => panic!(
                    "ssh-add {name} failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                ),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    eprintln!("skipped: ssh-add is not installed");
                    return None;
                }
                Err(e) => panic!("cannot run ssh-add: {e}"),
            }
        }
        Some(agent)
    }

    fn connect(&self) -> Connection {
        let stream = UnixStream::connect(&self.socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        Connection { stream }
    }
}

/// What the driver will do with the codec, with blocking I/O.
struct Connection {
    stream: UnixStream,
}

impl Connection {
    /// One request, one reply: the bytes after the reply's length.
    fn call(&mut self, request: &[u8]) -> Vec<u8> {
        self.stream.write_all(request).unwrap();
        let mut header = [0u8; 4];
        self.stream.read_exact(&mut header).unwrap();
        let mut body = vec![0; agent::reply_len(header).unwrap()];
        self.stream.read_exact(&mut body).unwrap();
        body
    }
}

fn public(name: &str) -> PublicKey {
    keys_common::public(name).0
}

fn socket_usable(path: &Path) -> bool {
    path.as_os_str().len() < 100
}

// spec: SSH-AGENT:2:1 SSH-AGENT:2:3 SSH-AGENT:3.5:1 SSH-AGENT:3.5:3 SSH-AGENT:3.5:8 SSH-AGENT:3.6:1 SSH-AGENT:3.6:9 SSH-AGENT:3.6.1:3 RFC4252:7:20 SSH-AGENT:4:2
// Draft, 3.5: "A client may request a list of keys from an agent"; 3.6: "A
// client may request the agent perform a private key signature operation";
// 3.6.1: the flags "request that the agent return a signature using the
// "rsa-sha2-256" or "rsa-sha2-512" signature methods respectively". A real
// ssh-agent lists the five test keys with the blobs of their .pub files,
// and signs the data of a publickey request with each: Ed25519, ECDSA on
// three curves, RSA with both SHA-2 flags. Each signature carries the
// algorithm asked for, verifies with an independent verifier, and is
// accepted into the authentication request (RFC 4252, 7: "the client MAY
// then send a signature generated using the private key").
#[test]
fn a_real_agent_lists_the_keys_and_signs_with_each() {
    let Some(server) = Agent::start("sign") else {
        return;
    };
    let mut agent_connection = server.connect();

    // Several requests on one connection, replies in order.
    let listing = agent_connection.call(&agent::request_identities());
    let again = agent_connection.call(&agent::request_identities());
    assert_eq!(listing, again);
    let listed: Vec<(Vec<u8>, String)> = Reply::parse(&listing)
        .unwrap()
        .into_identities()
        .expect("an identities answer")
        .map(|id| {
            (
                id.key_blob.to_vec(),
                String::from_utf8_lossy(id.comment).into_owned(),
            )
        })
        .collect();
    assert_eq!(listed.len(), KEYS.len());
    for (name, _) in KEYS {
        let blob = public(name).blob().to_vec();
        assert!(
            listed.iter().any(|(listed_blob, _)| *listed_blob == blob),
            "{name} is not listed"
        );
    }
    for (blob, comment) in &listed {
        assert!(PublicKey::from_blob(blob).is_ok(), "{comment}");
        assert!(!comment.is_empty());
    }

    for (name, algorithms) in KEYS {
        let key = public(name);
        for algorithm in *algorithms {
            let mut auth = ready("publickey");
            auth.query_publickey(algorithm, key.blob()).unwrap();
            auth.receive(&two_strings_60(algorithm.as_bytes(), key.blob()))
                .unwrap();
            let request = auth.signature_request(algorithm, key.blob()).unwrap();
            let sign =
                agent::sign_request(key.blob(), request.data(), request.agent_flags()).unwrap();
            let reply = agent_connection.call(&sign);
            let signature = Reply::parse(&reply)
                .unwrap()
                .into_signature()
                .unwrap_or_else(|| panic!("{name} {algorithm}: no signature"))
                .to_vec();
            keys_common::verify(&key, algorithm, request.data(), &signature)
                .unwrap_or_else(|e| panic!("{name} {algorithm}: {e}"));
            let sent = auth.request_publickey(&request, &signature).unwrap();
            assert!(sent.ends_with(&string(&signature)));
        }
    }
}

// spec: SSH-AGENT:3.1:5 SSH-AGENT:3.6:6 SSH-AGENT:3.6:8
// Draft, 3.6: when the agent cannot sign "it must reply with a
// SSH_AGENT_FAILURE message"; 3.1: "SSH_AGENT_FAILURE messages are also
// sent in reply to requests with unknown types". A real ssh-agent answers
// failure for a key it does not hold and for a request type it does not
// know, and the connection stays usable. Without a SHA-2 flag it signs an
// RSA key as "ssh-rsa" (3.6: "The signature format is specific to the
// algorithm of the key type in use"): that signature is not accepted into
// a request that names rsa-sha2-512.
#[test]
fn a_real_agent_refuses_and_we_fail_gracefully() {
    let Some(server) = Agent::start("refuse") else {
        return;
    };
    let mut agent_connection = server.connect();

    // A key the agent does not hold.
    let stranger = public("openssh_rsa_3072");
    let reply = agent_connection
        .call(&agent::sign_request(stranger.blob(), b"data", agent::RSA_SHA2_512).unwrap());
    assert_eq!(Reply::parse(&reply).unwrap(), Reply::Failure);

    // A request type nobody defines (200), with its length in front.
    let reply = agent_connection.call(&[0, 0, 0, 1, 200]);
    assert_eq!(Reply::parse(&reply).unwrap(), Reply::Failure);

    // The connection still works.
    let listing = agent_connection.call(&agent::request_identities());
    assert_eq!(
        Reply::parse(&listing)
            .unwrap()
            .into_identities()
            .unwrap()
            .count(),
        KEYS.len()
    );

    // RSA without a flag: the agent signs with SHA-1 under "ssh-rsa".
    let rsa = public("openssh_rsa_2048");
    let mut auth = ready("publickey");
    let request = auth.signature_request("rsa-sha2-512", rsa.blob()).unwrap();
    let reply = agent_connection.call(&agent::sign_request(rsa.blob(), request.data(), 0).unwrap());
    match Reply::parse(&reply).unwrap() {
        Reply::Signature(signature) => {
            assert!(signature.starts_with(&string(b"ssh-rsa")));
            let error = auth.request_publickey(&request, signature).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidInput);
            assert!(auth.is_ready());
            assert_eq!(auth.requests_sent(), 1);
        }
        // An agent built without SHA-1 refuses instead: graceful as well.
        other => assert_eq!(other, Reply::Failure),
    }
}
