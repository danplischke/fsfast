//! Real servers. Each is used when its variables are set:
//!
//! - `eval "$(scripts/ftp-services/run.sh env)"`: vsftpd and ProFTPD;
//! - `FSFAST_TEST_FTP_REAL_{HOST,PORT,USER,PASSWORD,DIR}`: any other server,
//!   with a writable directory. A file is created there and deleted.

// The helpers are test code as well; clippy.toml only covers the tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use std::net::SocketAddr;

use common::{PATIENT, pattern};
use fsfast_ftp::control::{Control, Login, Server};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Target {
    address: SocketAddr,
    login: Login,
    directory: String,
}

async fn targets() -> Vec<Target> {
    let var = |name: &str| std::env::var(format!("FSFAST_TEST_FTP_{name}")).ok();
    let mut found = Vec::new();
    for (prefix, port, directory) in [
        ("", "PORT", Some("/home/fsfast".to_owned())),
        ("", "MLSD_PORT", Some("/home/fsfast".to_owned())),
        ("REAL_", "REAL_PORT", var("REAL_DIR")),
    ] {
        let get = |name: &str| var(&format!("{prefix}{name}"));
        let (Some(host), Some(port), Some(user), Some(password), Some(directory)) = (
            get("HOST"),
            var(port),
            get("USER"),
            get("PASSWORD"),
            directory,
        ) else {
            continue;
        };
        let mut addresses = tokio::net::lookup_host(format!("{host}:{port}"))
            .await
            .unwrap();
        found.push(Target {
            address: addresses.next().unwrap(),
            login: Login::new(user.as_bytes(), password.as_bytes(), b""),
            directory,
        });
    }
    if found.is_empty() {
        eprintln!("skipped: no FSFAST_TEST_FTP_* server is configured");
    }
    found
}

fn unique() -> u128 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.unwrap().as_nanos()
}

// spec: none
// What the connection relies on, on servers that nobody wrote for this test:
// upload, whole and ranged download, and ending a download early several
// times on the same connection without getting out of step.
#[tokio::test]
async fn transfers_and_early_ends() {
    for target in targets().await {
        let mut control = Control::connect(target.address, &target.login, PATIENT)
            .await
            .unwrap();
        let server = Server::default();
        let name = format!("{}/fsfast-live-{}", target.directory, unique());
        let name = Some(name.as_bytes());
        let content = pattern(1, 4 << 20);

        let mut data = control
            .transfer(&server, "STOR", name, 0, None)
            .await
            .unwrap();
        data.write_all(&content).await.unwrap();
        data.shutdown().await.unwrap();
        control.finish("STOR", data).await.unwrap();

        // Collect first, so that the file is deleted whatever happens.
        let result = read_back(&mut control, &server, name, &content).await;
        let mut cleaner = Control::connect(target.address, &target.login, PATIENT)
            .await
            .unwrap();
        let deleted = cleaner.command("DELE", name).await.unwrap();
        assert_eq!(deleted.class(), 2, "{deleted}");
        result.unwrap_or_else(|e| panic!("{}: {e}", target.address));
        control.quit().await;
    }
}

async fn read_back(
    control: &mut Control,
    server: &Server,
    name: Option<&[u8]>,
    content: &[u8],
) -> fsfast_core::Result<()> {
    for offset in [0, content.len() - 1000] {
        let transfer = control.transfer(server, "RETR", name, offset as u64, None);
        let (mut data, mut got) = (transfer.await?, Vec::new());
        data.read_to_end(&mut got).await.unwrap();
        control.finish("RETR", data).await?;
        assert!(got == content[offset..], "content from {offset}");
    }
    for round in 0..5 {
        let offset = round * 100_000;
        let transfer = control.transfer(server, "RETR", name, offset as u64, Some(65536));
        let (mut data, mut head) = (transfer.await?, [0; 4096]);
        data.read_exact(&mut head).await.unwrap();
        assert!(head == content[offset..offset + 4096], "round {round}");
        control.abort(data).await?;
        assert!(control.is_reusable());
        let size = control.command("SIZE", name).await?;
        assert_eq!(size.to_string(), format!("213 {}", content.len()));
    }
    Ok(())
}

// spec: none
// The byte 0xFF in a name, sent once (see `byte_255_is_sent_once`): what is
// created under it is found under it.
#[tokio::test]
async fn byte_255_in_a_name() {
    for target in targets().await {
        let mut control = Control::connect(target.address, &target.login, PATIENT)
            .await
            .unwrap();
        let mut name = format!("{}/fsfast-live-{}-", target.directory, unique()).into_bytes();
        name.extend_from_slice(b"\xffx");
        let made = control.command("MKD", Some(&name)).await.unwrap();
        if target.address.ip().is_loopback() {
            assert_eq!(made.class(), 2, "{made}");
        } else if made.class() != 2 {
            // A server may refuse names that are not UTF-8.
            continue;
        }
        let removed = control.command("RMD", Some(&name)).await.unwrap();
        assert_eq!(removed.class(), 2, "{removed}");
    }
}
