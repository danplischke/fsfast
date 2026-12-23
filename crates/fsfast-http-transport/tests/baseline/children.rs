//! A5 (`ALL_PROXY` with a SOCKS URL) and A9 (`SSL_CERT_FILE`): behaviour that
//! depends on the process environment.
//!
//! As in `tests/env_proxy.rs`, the variables are read when a client is
//! built, and changing them in a running multi-threaded test process is
//! unsound, so the client runs in a child process: this binary again, with
//! exactly the variables of the case.

use std::sync::atomic::Ordering;

use fsfast_http_transport::{HttpConfig, ProxyConfig};

use crate::peer::{answer, chain, client, config, drain, get, outcome, serve};

const TARGET: &str = "FSFAST_BASELINE_CHILD_TARGET";
/// Variables that would change what the child does.
const CLEARED: &[&str] = &[
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
    "REQUEST_METHOD",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

/// GET `target` in a child with `vars`: the outcome and the source chain.
async fn in_child(target: String, vars: Vec<(&'static str, String)>) -> String {
    let run = move || {
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["children::child_half", "--exact", "--nocapture"]);
        for v in CLEARED {
            cmd.env_remove(v);
        }
        cmd.env(TARGET, target).envs(vars);
        let out = cmd.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(out.status.success(), "{text}");
        text.lines()
            .find_map(|l| l.split_once("RESULT ").map(|(_, r)| r.to_owned()))
            .unwrap_or_else(|| panic!("no result from the child: {text}"))
    };
    tokio::task::spawn_blocking(run).await.unwrap()
}

/// The child: does nothing unless started by [`in_child`].
#[tokio::test]
async fn child_half() {
    let Ok(target) = std::env::var(TARGET) else {
        return;
    };
    let c = client(HttpConfig {
        proxy: ProxyConfig::Environment,
        ..config()
    });
    let r = get(&c, &target).await;
    let causes = r.as_ref().err().map(chain).unwrap_or_default();
    println!("RESULT {} | {causes}", outcome(&r));
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A5: as with an
// explicit SOCKS proxy, every request fails; it is not sent directly.
// plan: A5
#[tokio::test]
async fn a_socks_url_in_all_proxy() {
    let (proxy, accepted) = serve(|_, s| async move { drain(s).await }).await;
    let origin = answer("HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\ndirect").await;
    for scheme in ["socks5", "socks5h", "socks4"] {
        let vars = vec![("ALL_PROXY", format!("{scheme}://{proxy}"))];
        let r = in_child(format!("http://{origin}/x"), vars).await;
        assert!(
            r.starts_with("ConnectionFailed, retryable: connection failed | "),
            "{scheme}: {r}"
        );
        assert!(r.ends_with(&format!("unsupported scheme {scheme}")), "{r}");
    }
    assert_eq!(accepted.load(Ordering::SeqCst), 0);
}

// spec: none
// Today's client (reqwest 0.13.5), recorded 2026-12-22, plan A9. Only on
// Unix systems other than Apple's: elsewhere `rustls-platform-verifier` asks
// the system's verifier, which does not read the variable.
// plan: A9
#[cfg(all(unix, not(target_vendor = "apple")))]
#[tokio::test]
async fn ssl_cert_file_names_trusted_roots() {
    let port = crate::common::serve_tls().await;
    let target = format!("https://localhost:{port}/x");
    let file = crate::peer::ca_file().display().to_string();
    let r = in_child(target.clone(), vec![("SSL_CERT_FILE", file)]).await;
    assert!(r.starts_with(r#"200 HTTP/1.1 "ok""#), "{r}");
    // The control: without the variable the certificate is unknown.
    let r = in_child(target, vec![]).await;
    assert!(
        r.starts_with("ConnectionFailed, final: TLS handshake failed"),
        "{r}"
    );
}
