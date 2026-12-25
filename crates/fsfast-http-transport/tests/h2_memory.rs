//! What a stalled HTTP/2 stream keeps alive (plan 7.7 rule 2, test I11),
//! measured as the peak of live bytes of the client's thread.
//!
//! The stack is chosen by a variable read when a client is built, so the test
//! runs itself again with the variable set.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use fsfast_http_transport::{HttpClient, HttpConfig, ProxyConfig, Request};
use fsfast_testkit::alloc::measure;

fsfast_testkit::install_measuring_allocator!();

const STREAMS: u32 = 16;
const FRAME: usize = 16_384;
/// One stream window: what each response holds.
const EACH: usize = 16 << 20;

fn frame(kind: u8, flags: u8, stream: u32, len: usize) -> [u8; 9] {
    let l = u32::try_from(len).unwrap().to_be_bytes();
    let s = stream.to_be_bytes();
    [l[1], l[2], l[3], kind, flags, s[0], s[1], s[2], s[3]]
}

/// Take in the client's frames: connection credit, and the requests.
fn listen(mut socket: TcpStream, credit: Arc<AtomicI64>, requests: std::sync::mpsc::Sender<u32>) {
    let mut preface = [0; 24];
    socket.read_exact(&mut preface).unwrap();
    let mut head = [0u8; 9];
    let mut payload = vec![0u8; 1 << 16];
    while socket.read_exact(&mut head).is_ok() {
        let len = usize::from(head[1]) << 8 | usize::from(head[2]);
        if socket.read_exact(&mut payload[..len]).is_err() {
            return;
        }
        let stream = u32::from_be_bytes([head[5], head[6], head[7], head[8]]);
        match head[3] {
            1 => {
                let _ = requests.send(stream);
            }
            8 if stream == 0 => {
                let n = u32::from_be_bytes(payload[..4].try_into().unwrap());
                credit.fetch_add(i64::from(n), Ordering::SeqCst);
            }
            _ => {}
        }
    }
}

/// Answer [`STREAMS`] requests with [`EACH`] octets each, a frame of each
/// stream in turn, as the connection window allows.
fn server() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let credit = Arc::new(AtomicI64::new(65_535));
        let (tx, rx) = std::sync::mpsc::channel();
        let (reader, c) = (socket.try_clone().unwrap(), credit.clone());
        std::thread::spawn(move || listen(reader, c, tx));
        socket.write_all(&frame(4, 0, 0, 0)).unwrap();
        let ids: Vec<u32> = (0..STREAMS).map(|_| rx.recv().unwrap()).collect();
        for &id in &ids {
            socket.write_all(&frame(1, 4, id, 1)).unwrap();
            socket.write_all(&[0x88]).unwrap();
        }
        let mut data = vec![0u8; 9 + FRAME];
        for n in 0..EACH / FRAME {
            for &id in &ids {
                while credit.load(Ordering::SeqCst) < FRAME as i64 {
                    std::thread::yield_now();
                }
                credit.fetch_sub(FRAME as i64, Ordering::SeqCst);
                let end = u8::from(n + 1 == EACH / FRAME);
                data[..9].copy_from_slice(&frame(0, end, id, FRAME));
                data[9..].fill(u8::try_from(id).unwrap());
                if socket.write_all(&data).is_err() {
                    return;
                }
            }
        }
        // Hold the connection open.
        std::thread::park();
    });
    addr
}

// plan: I11
// spec: none
// Plan 7.7: one stalled stream among 15 that are read, in 16 KiB frames that
// take turns: each read buffer holds one frame of the stalled stream, and
// without rule 2 its 16 MiB would keep 1,024 buffers of 256 KiB alive. With
// it the client's live bytes stay below the bound, and the stalled stream's
// octets arrive intact.
#[test]
fn a_stalled_stream_does_not_pin_a_read_buffer_for_every_frame() {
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
    let ((), peak) = measure(|| {
        runtime.block_on(async {
            let client = HttpClient::new(HttpConfig {
                proxy: ProxyConfig::Disabled,
                http2_prior_knowledge: true,
                initial_connections_per_host: 32,
                max_connections_per_host: 32,
                ..HttpConfig::default()
            })
            .unwrap();
            let url = format!("http://{addr}/x");
            let send = || client.send(Request::get(&url).unwrap());
            let all = futures::future::join_all((0..STREAMS).map(|_| send())).await;
            let mut all = all.into_iter().map(Result::unwrap);
            let stalled = all.next().unwrap();
            let read = all.map(|mut response| async move {
                let mut got = 0;
                while let Some(piece) = response.chunk().await.unwrap() {
                    got += piece.len();
                }
                assert_eq!(got, EACH);
            });
            futures::future::join_all(read).await;
            let mut stalled = stalled;
            let mut got = 0;
            let mut fill = None;
            while let Some(piece) = stalled.chunk().await.unwrap() {
                let fill = *fill.get_or_insert(piece[0]);
                assert!(piece.iter().all(|&b| b == fill));
                got += piece.len();
            }
            assert_eq!(got, EACH);
        });
    });
    println!("peak {} MiB", peak >> 20);
    assert!(peak < 200 << 20, "{peak}");
}
