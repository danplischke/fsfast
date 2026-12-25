//! Allocations of one request by the native client over HTTP/2, gated by the
//! resource ledger (`docs/resource-ledger.tsv`; plan section 5).
//!
//! One test only: the counter is process wide. The stack is chosen by a
//! variable read when a client is built, so the test runs itself again with
//! the variable set rather than changing its own environment.

use std::io::{Read, Write};
use std::net::TcpListener;

use fsfast_http_transport::{HttpClient, HttpConfig, ProxyConfig, Request, Version};
use fsfast_testkit::ledger::{CountingAllocator, gate};

#[global_allocator]
static ALLOC: CountingAllocator = CountingAllocator::new();

/// Read exactly `buf`; `false` at the end of the stream.
fn fill(socket: &mut std::net::TcpStream, buf: &mut [u8]) -> bool {
    socket.read_exact(buf).is_ok()
}

/// An HTTP/2 server that allocates nothing while it serves: it answers each
/// request (HEADERS that end their stream) with a 200 and two octets.
fn server() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut buf = [0u8; 16384];
        assert!(fill(&mut socket, &mut buf[..24]));
        // SETTINGS, empty.
        socket.write_all(&[0, 0, 0, 4, 0, 0, 0, 0, 0]).unwrap();
        loop {
            let mut head = [0u8; 9];
            if !fill(&mut socket, &mut head) {
                return;
            }
            let len = usize::from(head[1]) << 8 | usize::from(head[2]);
            if !fill(&mut socket, &mut buf[..len]) {
                return;
            }
            match (head[3], head[4] & 1) {
                (4, 0) => socket.write_all(&[0, 0, 0, 4, 1, 0, 0, 0, 0]).unwrap(),
                (1, _) => {
                    // HEADERS with `:status: 200`, DATA "ok" with END_STREAM.
                    let mut out = [
                        0, 0, 1, 1, 4, 0, 0, 0, 0, 0x88, 0, 0, 2, 0, 1, 0, 0, 0, 0, b'o', b'k',
                    ];
                    out[5..9].copy_from_slice(&head[5..9]);
                    out[15..19].copy_from_slice(&head[5..9]);
                    socket.write_all(&out).unwrap();
                }
                _ => {}
            }
        }
    });
    addr
}

// plan: F1
// spec: none
// The allocations of a small GET over an established HTTP/2 connection (plan
// section 5).
#[test]
fn a_small_request_over_http2_allocates_as_recorded() {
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
            http2_prior_knowledge: true,
            ..HttpConfig::default()
        })
        .unwrap();
        let url = format!("http://{addr}/bucket/key");
        let get = || async {
            let response = client.send(Request::get(&url).unwrap()).await.unwrap();
            assert_eq!(response.version(), Version::HTTP_2);
            assert_eq!(response.bytes().await.unwrap(), "ok");
        };
        // The connection and what is made once.
        for _ in 0..64 {
            get().await;
        }
        let mut counts = [0u64; 15];
        for count in &mut counts {
            let before = ALLOC.allocations();
            get().await;
            *count = ALLOC.allocations() - before;
        }
        counts.sort_unstable();
        gate("http2.request.small.allocs", counts[0]);
    });
}
