//! The `fsfast-testkit` suite: on the server in `common` behaving in several
//! ways, and on every live server that is configured (see `live.rs`), with one
//! connection and with four.

// The helpers are test code as well; clippy.toml only covers the tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use common::{Behaviour, Fake, Missing, Secured};
use fsfast_core::{FileSystem, Options, Value};
use fsfast_ftp::FtpFileSystem;
use fsfast_testkit::{SuiteConfig, run_suite};

/// The checks that the capabilities leave out: FTP has no create-if-absent.
const SKIPPED: [&str; 1] = ["open_write_create_new"];

fn filesystem(
    host: &str,
    port: u16,
    user: &str,
    password: &str,
    connections: i64,
    atomic: bool,
    more: &[(&str, Value)],
) -> FtpFileSystem {
    let mut options: Options = BTreeMap::from([
        ("host".to_owned(), Value::from(host)),
        ("port".to_owned(), Value::Int(port.into())),
        ("username".to_owned(), Value::from(user)),
        ("password".to_owned(), Value::from(password)),
        ("connections".to_owned(), Value::Int(connections)),
        ("atomic_writes".to_owned(), Value::Bool(atomic)),
    ]);
    options.extend(more.iter().map(|(k, v)| (k.to_string(), v.clone())));
    FtpFileSystem::from_options(options).unwrap()
}

/// The check with a `.hidden` name, which `LIST` leaves out on servers like
/// vsftpd, as for the reference: `ls` cannot show what the server does not.
const HIDDEN: &str = "special_names";

async fn suite(fs: FtpFileSystem, root: &str, config: SuiteConfig, what: &str) {
    let fs: Arc<dyn FileSystem> = Arc::new(fs);
    let mut expected: Vec<_> = SKIPPED.to_vec();
    expected.extend(config.skip.contains(HIDDEN).then_some(HIDDEN));
    let report = run_suite(fs.clone(), root, config).await;
    assert!(report.is_success(), "{what}: {report}");
    let skipped: Vec<_> = report.skipped().map(|outcome| outcome.name).collect();
    assert_eq!(skipped.len(), expected.len(), "{what}: {report}");
    assert!(
        skipped.iter().all(|s| expected.contains(s)),
        "{what}: {report}"
    );
    fs.close().await.unwrap();
}

fn config(large: u64) -> SuiteConfig {
    SuiteConfig::default().large_file_bytes(large)
}

async fn on_the_fake(name: &str, behaviour: impl Fn() -> Behaviour) {
    on_the_fake_with(name, behaviour, config(3 << 20)).await;
}

async fn on_the_fake_with(name: &str, behaviour: impl Fn() -> Behaviour, config: SuiteConfig) {
    on_the_fake_as(name, behaviour, config, &[]).await;
}

async fn on_the_fake_as(
    name: &str,
    behaviour: impl Fn() -> Behaviour,
    config: SuiteConfig,
    more: &[(&str, Value)],
) {
    for (connections, atomic) in [(1, false), (4, false), (4, true)] {
        let fake = Fake::start(behaviour()).await;
        let fs = filesystem(
            "127.0.0.1",
            fake.address.port(),
            "user",
            common::password(),
            connections,
            atomic,
            more,
        );
        let what = format!("{name}, connections={connections}, atomic={atomic}");
        suite(fs, "/scratch", config.clone(), &what).await;
        // The suite cleans up, and so do the writes.
        let left = fake.paths();
        assert!(!left.iter().any(|p| p.contains("fsfast-tmp")), "{left:?}");
    }
}

fn base() -> Behaviour {
    Behaviour::default().directory("/scratch")
}

// spec: none
#[tokio::test]
async fn a_server_with_mlsd() {
    on_the_fake("MLSD", base).await;
}

// spec: none
#[tokio::test]
async fn a_server_with_only_list() {
    let listed = || base().list_only();
    on_the_fake_with("LIST", listed, config(3 << 20).skip([HIDDEN])).await;
}

// spec: none
// Like vsftpd: nothing says why, and a missing path lists as empty.
#[tokio::test]
async fn a_server_that_explains_nothing() {
    let silent = || {
        let mut behaviour = base().list_only();
        behaviour.missing = Missing::Empty;
        behaviour
    };
    on_the_fake_with("LIST, silent", silent, config(3 << 20).skip([HIDDEN])).await;
}

// spec: none
// Why `special_names` is left out above. Should this start to pass, leave it
// in.
#[tokio::test]
async fn a_list_that_leaves_out_hidden_names() {
    let fake = Fake::start(base().list_only()).await;
    let port = fake.address.port();
    let fs = filesystem("127.0.0.1", port, "user", common::password(), 4, false, &[]);
    let only = config(1 << 20).only([HIDDEN]);
    let report = run_suite(Arc::new(fs), "/scratch", only).await;
    let failure = format!("{report}");
    assert_eq!(report.failed().count(), 1, "{failure}");
    assert!(failure.contains(".hidden"), "{failure}");
}

// spec: none
// Explicit TLS with data connections that must resume the session, under
// TLS 1.2 (the default) and 1.3.
#[tokio::test]
async fn a_server_with_tls() {
    for version in ["1.2", "1.3"] {
        let secured = || base().tls(Secured::default());
        let more = [
            ("tls", Value::Bool(true)),
            ("ca_bundle", Value::from(common::ca_file())),
            ("tls_max_version", Value::from(version)),
        ];
        on_the_fake_as(&format!("TLS {version}"), secured, config(3 << 20), &more).await;
    }
}

// spec: none
#[tokio::test]
async fn a_server_that_does_not_replace() {
    on_the_fake("no replacing", || {
        let mut behaviour = base();
        behaviour.replaces = false;
        behaviour.unix = true;
        behaviour
    })
    .await;
}

// spec: none
#[tokio::test]
async fn a_server_that_cannot_restart() {
    on_the_fake("no REST", || base().reply("REST", "502 no\r\n")).await;
}

// spec: none
// Every session ends after a few commands, at a command that may be sent
// again. (A connection lost at another one costs the operation: it may have
// been carried out.) The fewest here is what the longest single operation
// takes: with less, no connection lives long enough for it.
#[tokio::test]
async fn a_server_that_drops_connections() {
    for after in [6, 11] {
        on_the_fake(&format!("drops after {after}"), || {
            let mut behaviour = base();
            behaviour.drop_after = Some(after);
            behaviour
        })
        .await;
    }
}

// spec: none
#[tokio::test]
async fn live_servers() {
    let var = |name: &str| std::env::var(format!("FSFAST_TEST_FTP_{name}")).ok();
    let mut found = false;
    // The vsftpd of the test services has only `LIST`, which leaves out names
    // that start with a dot, as for the reference. So `special_names`, which
    // creates `.hidden`, cannot list it (see
    // `a_list_that_leaves_out_hidden_names`).
    // Over TLS, ProFTPD with required session reuse fails under 1.3 (pinned
    // in `tls_13_on_proftpd_runs_out_of_tickets`, live.rs).
    for (prefix, port, root, hides, ca, versions) in [
        (
            "",
            "PORT",
            Some("/home/fsfast".to_owned()),
            true,
            "TLS_CA",
            &["1.2", "1.3"][..],
        ),
        (
            "",
            "MLSD_PORT",
            Some("/home/fsfast".to_owned()),
            false,
            "MLSD_TLS_CA",
            &["1.2"][..],
        ),
        (
            "REAL_",
            "REAL_PORT",
            var("REAL_DIR"),
            false,
            "REAL_TLS_CA",
            &["1.2"][..],
        ),
    ] {
        let get = |name: &str| var(&format!("{prefix}{name}"));
        let (Some(host), Some(port), Some(user), Some(password), Some(root)) =
            (get("HOST"), var(port), get("USER"), get("PASSWORD"), root)
        else {
            continue;
        };
        found = true;
        let port: u16 = port.parse().unwrap();
        // In the clear, and over TLS where the server's CA is named.
        let mut modes = vec![(None, Vec::new())];
        if let Some(ca) = var(ca) {
            modes.extend(versions.iter().map(|&version| {
                let options = vec![
                    ("tls", Value::Bool(true)),
                    ("ca_bundle", Value::from(ca.clone())),
                    ("tls_max_version", Value::from(version)),
                ];
                (Some(version), options)
            }));
        }
        for (version, more) in modes {
            for connections in [1, 4] {
                let fs = filesystem(&host, port, &user, &password, connections, false, &more);
                let tls = version.unwrap_or("none");
                let what = format!("{prefix}{port}, tls={tls}, connections={connections}");
                let mut config = config(24 << 20);
                if hides {
                    config = config.skip([HIDDEN]);
                }
                eprintln!("{what}");
                suite(fs, &root, config, &what).await;
            }
        }
    }
    if !found {
        eprintln!("skipped: no FSFAST_TEST_FTP_* server is configured");
    }
}
