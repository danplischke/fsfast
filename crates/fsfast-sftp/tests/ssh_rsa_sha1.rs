//! `allow_ssh_rsa_sha1`, end to end, against OpenSSH servers this test
//! starts as the current user on free ports (no root, no shared service)
//! and stops again: servers that have nothing but `ssh-rsa` (RSA with
//! SHA-1) for the user's RSA key, or for their own host key, as OpenSSH
//! before 7.2 and some appliances do. Skipped with a message where
//! `/usr/sbin/sshd` or `ssh-keygen` is not installed; a server that is
//! installed and does not start fails the test.
#![cfg(unix)]

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use fsfast_core::{ErrorKind, FileSystem, Options, Value};
use fsfast_sftp::SftpFileSystem;

const SSHD: &str = "/usr/sbin/sshd";

struct Sshd {
    child: Child,
    port: u16,
}

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Makes a key pair. `false` (a skip) only when `ssh-keygen` is not
/// installed; a key that it does not make fails the test.
fn keygen(path: &Path, key_type: &str) -> bool {
    let status = Command::new("ssh-keygen")
        .args(["-q", "-N", "", "-t", key_type, "-b", "2048", "-f"])
        .arg(path)
        .status();
    match status {
        Ok(status) => {
            assert!(status.success(), "ssh-keygen -t {key_type} failed");
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => panic!("cannot run ssh-keygen: {e}"),
    }
}

/// A server with the host key `host_key` that lets `user_key.pub` log in;
/// `extra` are further lines of its configuration.
///
/// As `Sshd::start` in `fsfast-ssh/tests/transport_common` (code review
/// 2026-12-22, item C): the port is free when we ask and is not ours
/// until sshd binds it, and the two tests of this file start their
/// servers at the same time, so two servers can be given the same port.
/// The loser exits ("Address already in use") while a TCP connection to
/// the port still succeeds, against the other test's server. So
/// readiness is this server's own log line, and a server that exits is
/// started again on another port. A server that does not start at all
/// fails the test: `setup` has skipped where there is no sshd.
fn start(dir: &Path, name: &str, host_key: &Path, user_key: &Path, extra: &str) -> Sshd {
    let authorized = dir.join(format!("authorized_{name}"));
    std::fs::copy(user_key.with_extension("pub"), &authorized).unwrap();
    let log_path = dir.join(format!("sshd_{name}.log"));
    let log = || std::fs::read_to_string(&log_path).unwrap_or_default();
    let mut last_log = String::new();
    for _attempt in 0..8 {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let config = dir.join(format!("sshd_config_{name}"));
        // LogLevel INFO: "Server listening on" is what tells that this
        // server has the port.
        std::fs::write(
            &config,
            format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nPidFile {}\nUsePAM no\n\
                 StrictModes no\nAuthorizedKeysFile {}\nPubkeyAuthentication yes\n\
                 PasswordAuthentication no\nKbdInteractiveAuthentication no\nLogLevel INFO\n\
                 MaxStartups 100\nSubsystem sftp internal-sftp\n{extra}",
                host_key.display(),
                dir.join(format!("pid_{name}")).display(),
                authorized.display(),
            ),
        )
        .unwrap();
        let child = Command::new(SSHD)
            .args(["-D", "-e", "-f"])
            .arg(&config)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log_path).unwrap())
            .spawn()
            .unwrap_or_else(|e| panic!("{SSHD} could not be started: {e}"));
        let mut sshd = Sshd { child, port };
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if log().contains("Server listening on") {
                return sshd;
            }
            if sshd.child.try_wait().unwrap().is_some() {
                // Lost the port to another server: try the next one.
                break;
            }
            assert!(
                Instant::now() <= deadline,
                "sshd did not start as this user in 10 s: {}",
                log()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        last_log = log();
    }
    panic!("sshd exited in each of eight attempts to start it; the last said: {last_log}");
}

fn user() -> String {
    let out = Command::new("id").arg("-un").output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// Options that depend on nothing of the machine but the key file.
fn options(user: &str, port: u16, key: &Path, more: &[(&str, Value)]) -> Options {
    let mut o: Options = [
        ("host", Value::Str("127.0.0.1".into())),
        ("port", Value::Int(i64::from(port))),
        ("username", Value::Str(user.into())),
        ("key_filename", Value::Str(key.display().to_string())),
        ("allow_agent", Value::Bool(false)),
        ("look_for_keys", Value::Bool(false)),
        ("known_hosts", Value::Bool(false)),
        ("ssh_config", Value::Bool(false)),
        ("host_key_policy", Value::Str("auto_add".into())),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    for (k, v) in more {
        o.insert((*k).to_owned(), v.clone());
    }
    o
}

async fn stat(o: Options, path: &str) -> fsfast_core::Result<bool> {
    let fs = SftpFileSystem::from_options(o)?;
    let info = fs.info(path).await;
    let _ = fs.close().await;
    info.map(|i| i.is_dir())
}

struct Setup {
    dir: tempfile::TempDir,
    user: String,
    rsa_user: PathBuf,
    rsa_host: PathBuf,
    ed25519_host: PathBuf,
}

fn setup() -> Option<Setup> {
    if !Path::new(SSHD).exists() {
        eprintln!("skipped: {SSHD} is not installed");
        return None;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name);
    let (rsa_user, rsa_host, ed25519_host) = (path("user_rsa"), path("host_rsa"), path("host_ed"));
    if !(keygen(&rsa_user, "rsa") && keygen(&rsa_host, "rsa") && keygen(&ed25519_host, "ed25519")) {
        eprintln!("skipped: ssh-keygen is not installed");
        return None;
    }
    let user = user();
    Some(Setup {
        dir,
        user,
        rsa_user,
        rsa_host,
        ed25519_host,
    })
}

// spec: none
// fsfast's own option (paramiko, the reference, has none: it offers
// ssh-rsa by default). A server that accepts the user's RSA key under
// "ssh-rsa" only (`PubkeyAcceptedAlgorithms ssh-rsa`): by default the
// login is refused without a SHA-1 signature being made, and the error
// names the option; with `allow_ssh_rsa_sha1=True` the same options log
// in and SFTP works; with the option and "ssh-rsa" among
// `disabled_algorithms["pubkeys"]` it is refused again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_user_key_signs_as_ssh_rsa_only_with_the_option() {
    let Some(s) = setup() else { return };
    let sshd = start(
        s.dir.path(),
        "user",
        &s.ed25519_host,
        &s.rsa_user,
        "PubkeyAcceptedAlgorithms ssh-rsa\n",
    );
    let home = s.dir.path().display().to_string();
    let o = |more: &[(&str, Value)]| options(&s.user, sshd.port, &s.rsa_user, more);

    let e = stat(o(&[]), &home).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
    assert!(e.to_string().contains("allow_ssh_rsa_sha1"), "{e}");
    assert!(e.to_string().contains("SHA-1"), "{e}");
    let e = stat(o(&[("allow_ssh_rsa_sha1", Value::Bool(false))]), &home)
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");

    let on = ("allow_ssh_rsa_sha1", Value::Bool(true));
    assert!(stat(o(std::slice::from_ref(&on)), &home).await.unwrap());

    let disabled = Value::Map(
        [(
            "pubkeys".to_owned(),
            Value::List(vec![Value::Str("ssh-rsa".into())]),
        )]
        .into_iter()
        .collect(),
    );
    let e = stat(o(&[on, ("disabled_algorithms", disabled)]), &home)
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
}

// spec: none
// The same option for the other direction. A server whose only host key
// algorithm is "ssh-rsa" (`HostKeyAlgorithms ssh-rsa`): by default the
// connection fails before any key is shown, with an error that names the
// option; with `allow_ssh_rsa_sha1=True` the host key is verified and the
// login (the RSA user key under rsa-sha2, which this server accepts) goes
// through; with the option and "ssh-rsa" among
// `disabled_algorithms["keys"]` nothing is in common again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ssh_rsa_host_key_is_accepted_only_with_the_option() {
    let Some(s) = setup() else { return };
    let sshd = start(
        s.dir.path(),
        "host",
        &s.rsa_host,
        &s.rsa_user,
        "HostKeyAlgorithms ssh-rsa\n",
    );
    let home = s.dir.path().display().to_string();
    let o = |more: &[(&str, Value)]| options(&s.user, sshd.port, &s.rsa_user, more);

    let e = stat(o(&[]), &home).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{e}");
    assert!(e.to_string().contains("allow_ssh_rsa_sha1"), "{e}");
    assert!(e.to_string().contains("no common"), "{e}");

    let on = ("allow_ssh_rsa_sha1", Value::Bool(true));
    assert!(stat(o(std::slice::from_ref(&on)), &home).await.unwrap());

    let disabled = Value::Map(
        [(
            "keys".to_owned(),
            Value::List(vec![Value::Str("ssh-rsa".into())]),
        )]
        .into_iter()
        .collect(),
    );
    let e = stat(o(&[on, ("disabled_algorithms", disabled)]), &home)
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{e}");
    assert!(e.to_string().contains("no common"), "{e}");
}
