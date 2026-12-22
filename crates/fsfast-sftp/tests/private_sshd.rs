//! Scenarios the shared test server cannot show, against a private OpenSSH
//! server this test starts on a free port (and stops again):
//!
//! * keyboard-interactive only (`PasswordAuthentication no`): the client
//!   answers PAM's prompt with the password, as paramiko's fallback does;
//! * a host key that changes between connections: `auto_add` remembers the
//!   first key, and the second server key is rejected as a mismatch.
//!
//! Gated on `FSFAST_TEST_SFTP_HOST` (it uses the same test user); skipped
//! unless running as root with `/usr/sbin/sshd` and `ssh-keygen` available.

mod common;

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use fsfast_core::{Detail, ErrorKind, FileSystem, Value};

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

/// Makes a host key. `None` (a skip) only when `ssh-keygen` is not
/// installed; a key that it does not make fails the test.
fn hostkey(dir: &Path, name: &str) -> Option<PathBuf> {
    let p = dir.join(name);
    let status = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&p)
        .status();
    match status {
        Ok(status) => {
            assert!(status.success(), "ssh-keygen failed");
            Some(p)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => panic!("cannot run ssh-keygen: {e}"),
    }
}

/// Starts the server with the host key `key`: on `port`, or on a free
/// port when `port` is `None`.
///
/// As `Sshd::start` in `fsfast-ssh/tests/transport_common` (code review
/// 2026-12-22, item C): a port that was free when we asked can be taken
/// before sshd binds it, and a TCP connection to it then succeeds against
/// whoever took it. So readiness is this server's own log line; with a
/// free choice of port a server that exits is started again on another
/// one. A server that does not start fails the test: the caller has
/// skipped where there is no sshd.
fn start(dir: &Path, port: Option<u16>, key: &Path) -> Sshd {
    let mut last_log = String::new();
    let attempts = if port.is_some() { 1 } else { 8 };
    for _attempt in 0..attempts {
        let port = port.unwrap_or_else(|| {
            TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port()
        });
        let cfg = dir.join(format!("sshd_config_{port}"));
        // LogLevel INFO: "Server listening on" is what tells that this
        // server has the port.
        std::fs::write(
            &cfg,
            format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nPidFile {}/sshd_{port}.pid\n\
                 PasswordAuthentication no\nKbdInteractiveAuthentication yes\nPubkeyAuthentication no\n\
                 UsePAM yes\nStrictModes no\nSubsystem sftp internal-sftp\nLogLevel INFO\n",
                key.display(),
                dir.display()
            ),
        )
        .unwrap();
        // As in scripts/test-services.sh: OpenSSH >= 9.8 would penalise
        // 127.0.0.1 for the rejected connections; older sshd rejects the keyword.
        let penalties_known = Command::new("/usr/sbin/sshd")
            .args(["-t", "-o", "PerSourcePenalties=no", "-f"])
            .arg(&cfg)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if penalties_known {
            use std::io::Write as _;
            let mut f = std::fs::OpenOptions::new().append(true).open(&cfg).unwrap();
            writeln!(f, "PerSourcePenalties no").unwrap();
        }
        let log_path = dir.join(format!("sshd_{port}.log"));
        let log = || std::fs::read_to_string(&log_path).unwrap_or_default();
        let child = Command::new("/usr/sbin/sshd")
            .args(["-D", "-e", "-f"])
            .arg(&cfg)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log_path).unwrap())
            .spawn()
            .unwrap_or_else(|e| panic!("/usr/sbin/sshd could not be started: {e}"));
        let mut sshd = Sshd { child, port };
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if log().contains("Server listening on") {
                return sshd;
            }
            if sshd.child.try_wait().unwrap().is_some() {
                // Lost the port to another server (or could not start).
                break;
            }
            assert!(
                Instant::now() <= deadline,
                "sshd did not start in 10 s: {}",
                log()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        last_log = log();
    }
    panic!("sshd exited in each of {attempts} attempts to start it; the last said: {last_log}");
}

fn code(e: &fsfast_core::Error) -> Option<String> {
    e.details().iter().find_map(|d| match d {
        Detail::Code(c) => Some(c.clone()),
        _ => None,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keyboard_interactive_and_changed_host_key() {
    let Some(env) = common::env() else { return };
    if !is_root() || !Path::new("/usr/sbin/sshd").exists() {
        eprintln!("skipping private sshd test: needs root and /usr/sbin/sshd");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (Some(key_a), Some(key_b)) = (hostkey(dir.path(), "a"), hostkey(dir.path(), "b")) else {
        eprintln!("skipping private sshd test: ssh-keygen is not installed");
        return;
    };
    let sshd = start(dir.path(), None, &key_a);
    let port = sshd.port;
    let opts = |password: &str| {
        env.options(&[
            ("port", Value::Int(i64::from(port))),
            ("password", Value::Str(password.into())),
            ("known_hosts", Value::Bool(false)),
            ("host_key_policy", "auto_add".into()),
        ])
    };

    // Only keyboard-interactive is offered; the password answers it.
    let fs = fsfast_sftp::SftpFileSystem::from_options(opts(&env.password)).unwrap();
    assert!(fs.info(&env.home).await.unwrap().is_dir());
    fs.close().await.unwrap();
    let fs = fsfast_sftp::SftpFileSystem::from_options(opts("wrong")).unwrap();
    let e = fs.info(&env.home).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
    assert!(e.to_string().contains("keyboard-interactive"), "{e}");

    // The same address now presents another host key: auto_add learned the
    // first one, so this is a mismatch, not a new key.
    drop(sshd);
    let _sshd = start(dir.path(), Some(port), &key_b);
    let fs = fsfast_sftp::SftpFileSystem::from_options(opts(&env.password)).unwrap();
    let e = fs.info(&env.home).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{e}");
    assert_eq!(code(&e).as_deref(), Some("HostKeyMismatch"), "{e}");
}

fn is_root() -> bool {
    // Avoid a libc dependency: root's uid shows in /proc/self/status.
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("Uid:"))
                .and_then(|l| l.split_whitespace().nth(1).map(|u| u == "0"))
        })
        .unwrap_or(false)
}
