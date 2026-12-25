//! G10: the blocks of curl's encoder (nghttp2), recorded by a raw server.
//!
//! The server frames HTTP/2 by hand, so that the test depends on no frame
//! code of ours. Skipped where `curl` or its nghttp2 is missing.

use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::thread;
use std::time::Duration;

use fsfast_http_proto::hpack::Decoder;

use crate::{Fields, decode, owned};

fn frame(to: &mut TcpStream, kind: u8, flags: u8, stream: u32, payload: &[u8]) -> io::Result<()> {
    let len = u32::try_from(payload.len()).unwrap().to_be_bytes();
    let mut out = vec![len[1], len[2], len[3], kind, flags];
    out.extend(stream.to_be_bytes());
    out.extend(payload);
    to.write_all(&out)
}

/// The header blocks of one connection, each request answered with 200.
fn record(mut socket: TcpStream, blocks: &mut Vec<Vec<u8>>) -> io::Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(20)))?;
    let mut preface = [0; 24];
    socket.read_exact(&mut preface)?;
    frame(&mut socket, 4, 0, 0, &[])?;
    let mut block = Vec::new();
    loop {
        let mut head = [0; 9];
        socket.read_exact(&mut head)?;
        let len = u32::from_be_bytes([0, head[0], head[1], head[2]]) as usize;
        let (kind, flags) = (head[3], head[4]);
        let stream = u32::from_be_bytes([head[5], head[6], head[7], head[8]]) & 0x7fff_ffff;
        let mut payload = vec![0; len];
        socket.read_exact(&mut payload)?;
        match kind {
            // SETTINGS
            4 if flags & 1 == 0 => frame(&mut socket, 4, 1, 0, &[])?,
            // HEADERS, without its padding and priority, and CONTINUATION.
            1 | 9 => {
                let mut part = &payload[..];
                if kind == 1 && flags & 8 != 0 {
                    part = &part[1..part.len() - usize::from(part[0])];
                }
                if kind == 1 && flags & 0x20 != 0 {
                    part = &part[5..];
                }
                block.extend_from_slice(part);
                if flags & 4 != 0 {
                    blocks.push(std::mem::take(&mut block));
                    // `:status: 200`, END_HEADERS and END_STREAM.
                    frame(&mut socket, 1, 5, stream, &[0x88])?;
                }
            }
            // GOAWAY
            7 => return Ok(()),
            _ => {}
        }
    }
}

// plan: G10
// spec: none
// nghttp2 chooses its own representations: Huffman strings, incremental
// indexing, references to earlier requests.
#[test]
fn g10_blocks_from_curl_and_nghttp2_decode() {
    let version = Command::new("curl").arg("--version").output();
    let has_nghttp2 =
        version.is_ok_and(|v| String::from_utf8_lossy(&v.stdout).contains("nghttp2/"));
    if !has_nghttp2 {
        eprintln!("skipped: no curl with nghttp2");
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        let mut blocks = Vec::new();
        // curl may close without a GOAWAY.
        let _ = record(socket, &mut blocks);
        blocks
    });
    let long = "The quick brown fox, 0123456789 {|}~ ".repeat(40);
    let longer = "v".repeat(20_000);
    let extra = [
        ("x-long", long.as_str()),
        ("x-longer", longer.as_str()),
        ("x-repeated", "one"),
        ("x-repeated", "one"),
        ("x-repeated", "two"),
        ("authorization", "Bearer abc.def-ghi"),
    ];
    let mut curl = Command::new("curl");
    curl.args(["-sS", "--http2-prior-knowledge", "--noproxy", "*"])
        .args(["--max-time", "20", "-A", "fsfast-test/1"]);
    for (name, value) in extra {
        curl.arg("-H").arg(format!("{name}: {value}"));
    }
    let paths = ["/first?q=%7B", "/second", "/first?q=%7B"];
    for path in paths {
        curl.arg(format!("http://127.0.0.1:{port}{path}"));
    }
    let run = curl.output().unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let blocks = server.join().unwrap();
    assert_eq!(blocks.len(), 3, "three requests on one connection");
    let mut decoder = Decoder::new();
    decoder.set_max_header_list_size(1 << 20);
    for (block, path) in blocks.iter().zip(paths) {
        let fields = decode(&mut decoder, block).unwrap();
        let authority = format!("127.0.0.1:{port}");
        let mut expected: Fields = owned(&[
            (":method", "GET"),
            (":path", path),
            (":scheme", "http"),
            (":authority", &authority),
            ("user-agent", "fsfast-test/1"),
            ("accept", "*/*"),
        ]);
        expected.extend(owned(&extra));
        let mut got = fields;
        // curl decides the order of the pseudo-headers.
        got.sort();
        expected.sort();
        assert_eq!(got, expected);
    }
    // The later blocks refer to the table: the 1,480 octets of `x-long` are
    // not sent again (`x-longer` is larger than the table).
    assert!(
        blocks[1].len() + 1000 < blocks[0].len(),
        "{}",
        blocks[1].len()
    );
    assert!(!decoder.table().is_empty());
}
