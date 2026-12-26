//! Real servers. Each is used when its variables are set:
//!
//! - `eval "$(scripts/ftp-services/run.sh env)"`: vsftpd and ProFTPD, each
//!   in the clear and over TLS with required session reuse;
//! - `FSFAST_TEST_FTP_REAL_{HOST,PORT,USER,PASSWORD,DIR}`: any other server,
//!   with a writable directory. A file is created there and deleted.

// The helpers are test code as well; clippy.toml only covers the tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use std::net::SocketAddr;
use std::time::Duration;

use common::{PATIENT, pattern};
use fsfast_core::{ByteRange, ErrorKind, FileSystem, ReadOptions, WriteOptions};
use fsfast_engine::reader::{FileReader, ReaderConfig};
use fsfast_ftp::control::{Control, Data, Login, Server};
use fsfast_ftp::proto::Encoding;
use fsfast_ftp::{FtpConfig, FtpFileSystem, Tls};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Target {
    host: String,
    address: SocketAddr,
    login: Login,
    directory: String,
    /// `tls=True`, and how.
    tls: Option<Tls>,
    /// ProFTPD over TLS: its mod_tls now and then ends the session
    /// ("unexpected OpenSSL error, disconnecting" in its log) when the client
    /// ends a download early. The filesystem then logs in again.
    drops_on_abort: bool,
}

impl Target {
    async fn connect(&self) -> fsfast_core::Result<Control> {
        match &self.tls {
            None => Control::connect(self.address, &self.login, PATIENT).await,
            Some(tls) => {
                let server = Server::default();
                Control::connect_tls(self.address, &self.login, PATIENT, tls, &server).await
            }
        }
    }
}

/// Each server in the clear, and again over TLS where its CA is named.
async fn targets() -> Vec<Target> {
    let var = |name: &str| std::env::var(format!("FSFAST_TEST_FTP_{name}")).ok();
    let mut found = Vec::new();
    for (prefix, port, directory, ca) in [
        ("", "PORT", Some("/home/fsfast".to_owned()), "TLS_CA"),
        (
            "",
            "MLSD_PORT",
            Some("/home/fsfast".to_owned()),
            "MLSD_TLS_CA",
        ),
        ("REAL_", "REAL_PORT", var("REAL_DIR"), "REAL_TLS_CA"),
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
        let address = addresses.next().unwrap();
        let login = Login::new(user.as_bytes(), password.as_bytes(), b"");
        let tls = var(ca).map(|ca| Tls::new(&host, true, Some(ca.as_ref()), false).unwrap());
        for tls in [None].into_iter().chain(tls.map(Some)) {
            found.push(Target {
                host: host.clone(),
                address,
                login: login.clone(),
                directory: directory.clone(),
                drops_on_abort: ca == "MLSD_TLS_CA" && tls.is_some(),
                tls,
            });
        }
    }
    if found.is_empty() {
        eprintln!("skipped: no FSFAST_TEST_FTP_* server is configured");
    }
    found
}

/// [`Control::transfer`], but a server without a free port for the data
/// connection is asked again, for up to 70 s: the test servers have 20 ports
/// each, and one stays taken for a minute after the server closed first. The
/// filesystem's operations are repeated by its own retries.
async fn transfer(
    control: &mut Control,
    server: &Server,
    verb: &str,
    name: Option<&[u8]>,
    offset: u64,
) -> fsfast_core::Result<Data> {
    let start = std::time::Instant::now();
    loop {
        match control.transfer(server, verb, name, offset).await {
            Err(e)
                if e.message().starts_with("EPSV was answered 425")
                    && start.elapsed() < Duration::from_secs(70) =>
            {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            result => return result,
        }
    }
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
        let mut control = target.connect().await.unwrap();
        let server = Server::default();
        let name = format!("{}/fsfast-live-{}", target.directory, unique());
        let name = Some(name.as_bytes());
        let content = pattern(1, 4 << 20);

        let mut data = transfer(&mut control, &server, "STOR", name, 0)
            .await
            .unwrap();
        data.write_all(&content).await.unwrap();
        data.shutdown().await.unwrap();
        control.finish("STOR", data).await.unwrap();

        // Collect first, so that the file is deleted whatever happens.
        let result = read_back(&target, &mut control, &server, name, &content).await;
        let mut cleaner = target.connect().await.unwrap();
        let deleted = cleaner.command("DELE", name).await.unwrap();
        assert_eq!(deleted.class(), 2, "{deleted}");
        result.unwrap_or_else(|e| panic!("{}: {e}", target.address));
        control.quit().await;
    }
}

async fn read_back(
    target: &Target,
    control: &mut Control,
    server: &Server,
    name: Option<&[u8]>,
    content: &[u8],
) -> fsfast_core::Result<()> {
    for offset in [0, content.len() - 1000] {
        let transfer = transfer(control, server, "RETR", name, offset as u64);
        let (mut data, mut got) = (transfer.await?, Vec::new());
        data.read_to_end(&mut got).await.unwrap();
        control.finish("RETR", data).await?;
        assert!(got == content[offset..], "content from {offset}");
    }
    for round in 0..5 {
        let offset = round * 100_000;
        let transfer = transfer(control, server, "RETR", name, offset as u64);
        let (mut data, mut head) = (transfer.await?, [0; 4096]);
        data.read_exact(&mut head).await.unwrap();
        assert!(head == content[offset..offset + 4096], "round {round}");
        match control.abort(data).await {
            Err(e) if target.drops_on_abort && e.kind() == ErrorKind::ConnectionFailed => {
                *control = target.connect().await?;
            }
            ended => ended?,
        }
        assert!(control.is_reusable());
        let size = control.command("SIZE", name).await?;
        assert_eq!(size.to_string(), format!("213 {}", content.len()));
    }
    Ok(())
}

// spec: none
// Files through the filesystem: whole, in ranges, as a stream, with several
// reads at once, and with other operations in between that need the
// connection. With one connection and with two.
#[tokio::test]
async fn reading_files() {
    for target in targets().await {
        let mut control = target.connect().await.unwrap();
        let path = format!("{}/fsfast-live-{}", target.directory, unique());
        let (server, name) = (Server::default(), Some(path.as_bytes()));
        let content = pattern(3, 6 << 20);
        let mut data = transfer(&mut control, &server, "STOR", name, 0)
            .await
            .unwrap();
        data.write_all(&content).await.unwrap();
        data.shutdown().await.unwrap();
        control.finish("STOR", data).await.unwrap();

        // Collect first, so that the file is deleted whatever happens.
        let mut results = Vec::new();
        for connections in [1, 2] {
            let fs = filesystem(&target, connections);
            let (path, content) = (path.clone(), content.clone());
            results.push(tokio::spawn(read_all_ways(fs, path, content)).await);
        }
        let mut cleaner = target.connect().await.unwrap();
        let deleted = cleaner.command("DELE", name).await.unwrap();
        assert_eq!(deleted.class(), 2, "{deleted}");
        for result in results {
            result.unwrap_or_else(|e| panic!("{}: {e}", target.address));
        }
    }
}

async fn read_all_ways(fs: FtpFileSystem, path: String, content: Vec<u8>) {
    let len = content.len();
    let whole = fs.cat_file(&path, ByteRange::Full).await.unwrap();
    assert!(whole == content, "whole");
    let tail = fs.cat_file(&path, ByteRange::Suffix(1001)).await.unwrap();
    assert!(tail == content[len - 1001..], "tail");

    let options = ReadOptions::default();
    let handle = fs.open_read(&path, &options).await.unwrap();
    assert_eq!(handle.size(), len as u64);
    let offsets = [
        5_000_000, 17, 2_500_000, 1_000_000, 4_000_001, 17, 3_000_000,
    ];
    // One after the other, with something else in between.
    for at in offsets {
        let data = handle.read_at(at as u64, 4096).await.unwrap();
        assert!(data == content[at..at + 4096], "read at {at}");
        assert!(fs.info(&path).await.unwrap().is_file());
    }
    // All at once.
    let reads = offsets.map(|at| handle.read_at(at as u64, 300_000));
    for (at, data) in offsets
        .into_iter()
        .zip(futures::future::join_all(reads).await)
    {
        assert!(
            data.unwrap() == content[at..at + 300_000],
            "at once at {at}"
        );
    }
    assert!(handle.read_at(len as u64, 1).await.unwrap().is_empty());
    let mut reader = FileReader::new(handle, ReaderConfig::default());
    let mut streamed = Vec::new();
    while streamed.len() < len {
        streamed.extend(reader.read(Some(100_000)).await.unwrap());
    }
    assert!(streamed == content, "stream");
    let missing = fs.cat_file(&format!("{path}-none"), ByteRange::Full).await;
    assert_eq!(missing.unwrap_err().kind(), ErrorKind::NotFound);
}

fn filesystem(target: &Target, connections: usize) -> FtpFileSystem {
    FtpFileSystem::new(FtpConfig {
        host: target.host.clone(),
        port: target.address.port(),
        login: target.login.clone(),
        timeout: PATIENT,
        encoding: Encoding::Utf8,
        connections,
        tls: target.tls.clone(),
        atomic_writes: false,
        keepalive_interval: Duration::from_secs(30),
        info_expiry_time: Duration::from_secs(1),
        backoff: Duration::from_secs(60),
    })
}

// spec: none
// The runs of the spike of step 1 (plan 6.9), with the client as it is: 20
// uploads and then 20 downloads of 200 kB on one control connection, and then
// four control connections at once, each resuming its own session. Both
// servers refuse a data connection that does not. vsftpd under TLS 1.2 and
// 1.3, ProFTPD under 1.2.
#[tokio::test]
async fn data_connections_resume_on_real_servers() {
    let var = |name: &str| std::env::var(format!("FSFAST_TEST_FTP_{name}")).ok();
    for (port, ca, versions) in [
        ("PORT", "TLS_CA", &[false, true][..]),
        ("MLSD_PORT", "MLSD_TLS_CA", &[false][..]),
    ] {
        let (Some(host), Some(port), Some(user), Some(password), Some(ca)) = (
            var("HOST"),
            var(port),
            var("USER"),
            var("PASSWORD"),
            var(ca),
        ) else {
            eprintln!("skipped: no FSFAST_TEST_FTP_{ca}");
            continue;
        };
        for &tls13 in versions {
            for connections in [1, 4] {
                let fs = FtpFileSystem::new(FtpConfig {
                    host: host.clone(),
                    port: port.parse().unwrap(),
                    login: Login::new(user.as_bytes(), password.as_bytes(), b""),
                    timeout: PATIENT,
                    encoding: Encoding::Utf8,
                    connections,
                    tls: Some(Tls::new(&host, true, Some(ca.as_ref()), tls13).unwrap()),
                    atomic_writes: false,
                    keepalive_interval: Duration::from_secs(30),
                    info_expiry_time: Duration::from_secs(1),
                    backoff: Duration::from_secs(60),
                });
                let base = format!("/home/fsfast/fsfast-live-{}", unique());
                let paths: Vec<_> = (0..20).map(|i| format!("{base}-{i}")).collect();
                let what = format!("port {port}, tls13={tls13}, connections={connections}");
                let how = WriteOptions::default();
                for batch in paths.chunks(connections) {
                    let writes = batch.iter().map(|path| {
                        let data = bytes::Bytes::from(pattern(7, 200_000));
                        fs.pipe_file(path, data, &how)
                    });
                    for stored in futures::future::join_all(writes).await {
                        stored.unwrap_or_else(|e| panic!("{what}: {e}"));
                    }
                }
                for batch in paths.chunks(connections) {
                    let reads = batch.iter().map(|path| fs.cat_file(path, ByteRange::Full));
                    for data in futures::future::join_all(reads).await {
                        let data = data.unwrap_or_else(|e| panic!("{what}: {e}"));
                        assert!(data == pattern(7, 200_000), "{what}");
                    }
                }
                for path in &paths {
                    fs.rm_file(path).await.unwrap();
                }
                fs.close().await.unwrap();
            }
        }
    }
}

// spec: none
// Plan 5.3, a pinned known failure: ProFTPD gives a resumed data connection
// no new TLS 1.3 ticket, rustls uses each ticket once, and the upload without
// one is refused. Should this start to pass, TLS 1.3 works there.
#[tokio::test]
async fn tls_13_on_proftpd_runs_out_of_tickets() {
    let var = |name: &str| std::env::var(format!("FSFAST_TEST_FTP_{name}")).ok();
    let (Some(host), Some(port), Some(user), Some(password), Some(ca)) = (
        var("HOST"),
        var("MLSD_PORT"),
        var("USER"),
        var("PASSWORD"),
        var("MLSD_TLS_CA"),
    ) else {
        eprintln!("skipped: no FSFAST_TEST_FTP_MLSD_TLS_CA");
        return;
    };
    let fs = FtpFileSystem::new(FtpConfig {
        login: Login::new(user.as_bytes(), password.as_bytes(), b""),
        port: port.parse().unwrap(),
        timeout: PATIENT,
        encoding: Encoding::Utf8,
        connections: 1,
        tls: Some(Tls::new(&host, true, Some(ca.as_ref()), true).unwrap()),
        atomic_writes: false,
        keepalive_interval: Duration::from_secs(30),
        info_expiry_time: Duration::from_secs(1),
        backoff: Duration::from_secs(60),
        host,
    });
    let path = format!("/home/fsfast/fsfast-live-{}", unique());
    let mut refused = None;
    let mut stored = 0;
    for _ in 0..10 {
        let data = bytes::Bytes::from(pattern(1, 200_000));
        match fs.pipe_file(&path, data, &WriteOptions::default()).await {
            Ok(()) => stored += 1,
            Err(e) => {
                refused = Some(e.to_string());
                break;
            }
        }
    }
    eprintln!("{stored} uploads stored, then: {refused:?}");
    // It is not there if the first upload was the one refused.
    let _ = fs.rm_file(&path).await;
    let refused = refused.expect("every upload had a ticket");
    assert!(
        refused.contains("425 Unable to build data connection"),
        "{refused}"
    );
}

// spec: none
// The byte 0xFF in a name, sent once (see `byte_255_is_sent_once`): what is
// created under it is found under it.
#[tokio::test]
async fn byte_255_in_a_name() {
    for target in targets().await {
        let mut control = target.connect().await.unwrap();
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

// spec: none
// The same answers on every server for what exists, what does not, and what
// is in the way, whatever codes and texts it uses. The files are stored with
// the control connection, since writing comes later.
#[tokio::test]
async fn directories_and_metadata() {
    for target in targets().await {
        let fs = filesystem(&target, 2);
        let root = format!("{}/fsfast-live-{}", target.directory, unique());
        fs.mkdir(&root, false).await.unwrap();
        let mut control = target.connect().await.unwrap();
        let files = ["f", " sp [1] ä", "d[1]/inner"];
        fs.mkdir(&format!("{root}/d[1]"), false).await.unwrap();
        for name in files {
            let path = format!("{root}/{name}");
            let server = Server::default();
            let data = transfer(&mut control, &server, "STOR", Some(path.as_bytes()), 0);
            let mut data = data.await.unwrap();
            data.write_all(b"abc").await.unwrap();
            data.shutdown().await.unwrap();
            control.finish("STOR", data).await.unwrap();
        }
        // Collect first, so that everything is deleted whatever happens.
        let result = tokio::spawn({
            let root = root.clone();
            async move {
                check(&fs, &root).await;
                fs
            }
        })
        .await;
        for name in ["f", " sp [1] ä", "d[1]/inner", "g"] {
            let path = format!("{root}/{name}");
            control
                .command("DELE", Some(path.as_bytes()))
                .await
                .unwrap();
        }
        for name in ["/d[1]", "/p/q", "/p", ""] {
            let path = format!("{root}{name}");
            control.command("RMD", Some(path.as_bytes())).await.unwrap();
        }
        let fs = result.unwrap_or_else(|e| panic!("{}: {e}", target.address));
        assert!(!fs.exists(&root).await.unwrap(), "left behind: {root}");
    }
}

async fn check(fs: &FtpFileSystem, root: &str) {
    let at = |name: &str| format!("{root}/{name}");
    let names = |entries: Vec<fsfast_core::FileInfo>| {
        let mut names: Vec<_> = entries.into_iter().map(|e| e.name).collect();
        names.sort_unstable();
        names
    };
    let listed = fs.ls(root).await.unwrap();
    for entry in &listed {
        assert_eq!(fs.info(&entry.name).await.unwrap(), *entry);
    }
    assert_eq!(names(listed), [at(" sp [1] ä"), at("d[1]"), at("f")]);
    assert_eq!(names(fs.ls(&at("d[1]")).await.unwrap()), [at("d[1]/inner")]);
    for file in ["f", " sp [1] ä"] {
        let info = fs.info(&at(file)).await.unwrap();
        assert!(info.is_file() && info.size == 3, "{info:?}");
        assert_eq!(fs.ls(&at(file)).await.unwrap(), [info]);
    }
    assert!(!fs.exists(&at("f/f")).await.unwrap());

    fs.mkdir(&at("p/q"), true).await.unwrap();
    assert_eq!(fs.ls(&at("p/q")).await.unwrap(), []);
    fs.mv_file(&at("f"), &at("g")).await.unwrap();
    fs.mv_file(&at("g"), &at(" sp [1] ä")).await.unwrap();
    fs.mv_file(&at(" sp [1] ä"), &at("f")).await.unwrap();

    use ErrorKind::*;
    for (what, result, expected) in [
        ("ls", fs.ls(&at("none")).await.map(drop), NotFound),
        ("info", fs.info(&at("none")).await.map(drop), NotFound),
        ("mkdir", fs.mkdir(&at("p"), true).await, AlreadyExists),
        ("mkdir file", fs.mkdir(&at("f"), false).await, AlreadyExists),
        ("mkdir deep", fs.mkdir(&at("x/y"), false).await, NotFound),
        ("rmdir", fs.rmdir(&at("none")).await, NotFound),
        ("rmdir file", fs.rmdir(&at("f")).await, NotADirectory),
        ("rmdir full", fs.rmdir(&at("p")).await, DirectoryNotEmpty),
        ("rmdir [1]", fs.rmdir(&at("d[1]")).await, DirectoryNotEmpty),
        ("rm", fs.rm_file(&at("none")).await, NotFound),
        ("rm dir", fs.rm_file(&at("p")).await, IsADirectory),
        ("mv", fs.mv_file(&at("none"), &at("y")).await, NotFound),
        ("mv deep", fs.mv_file(&at("f"), &at("x/y")).await, NotFound),
        ("mv dir", fs.mv_file(&at("f"), &at("p")).await, IsADirectory),
    ] {
        assert_eq!(result.unwrap_err().kind(), expected, "{what}");
    }
    fs.rmdir(&at("p/q")).await.unwrap();
    fs.rmdir(&at("p")).await.unwrap();
    assert!(fs.info(&at("f")).await.unwrap().is_file());
}
