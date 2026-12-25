//! Allocations of one request by the native HTTP/1.1 client, gated by the
//! resource ledger (`docs/resource-ledger.tsv`; plan section 5).
//!
//! One test only: the counter is process wide. The stack is chosen by a
//! variable read when a client is built, so the test runs itself again with
//! the variable set rather than changing its own environment.

use std::io::{Read, Write};
use std::net::TcpListener;

use fsfast_http_transport::{HttpClient, HttpConfig, ProxyConfig, Request};
use fsfast_testkit::ledger::{CountingAllocator, gate};

#[global_allocator]
static ALLOC: CountingAllocator = CountingAllocator::new();

/// A server that allocates nothing while it serves.
fn server() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let mut have = 0;
        loop {
            let n = socket.read(&mut buf[have..]).unwrap_or(0);
            if n == 0 {
                return;
            }
            have += n;
            if buf[..have].ends_with(b"\r\n\r\n") {
                have = 0;
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                    .unwrap();
            }
        }
    });
    addr
}

// plan: F1
// spec: none
// The allocations of a small GET on a kept connection (plan section 5).
#[test]
fn a_small_request_allocates_as_recorded() {
    const STACK: &str = "FSFAST_HTTP_CLIENT";
    if std::env::var_os(STACK).is_none_or(|v| v != "native") {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--nocapture")
            .env(STACK, "native")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let addr = server();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let client = HttpClient::new(HttpConfig {
            proxy: ProxyConfig::Disabled,
            ..HttpConfig::default()
        })
        .unwrap();
        let url = format!("http://{addr}/bucket/key");
        let get = || async {
            let response = client.send(Request::get(&url).unwrap()).await.unwrap();
            assert_eq!(response.bytes().await.unwrap(), "ok");
        };
        // The connection and what is made once.
        for _ in 0..16 {
            get().await;
        }
        let mut counts = [0u64; 5];
        for count in &mut counts {
            let before = ALLOC.allocations();
            get().await;
            *count = ALLOC.allocations() - before;
        }
        counts.sort_unstable();
        gate("http1.request.small.allocs", counts[0]);
    });
}
