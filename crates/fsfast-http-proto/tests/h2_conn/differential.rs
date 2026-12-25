//! H17: the same server scripts played to `h2::client` and to us.

use std::time::Duration;

use bytes::{Bytes, BytesMut};
use fsfast_http_proto::h2::conn::Config;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::support::Peer;
use crate::wire::{self, *};

/// What became of one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fate {
    Delivered(u16, usize),
    Failed,
    Waiting,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub fates: Vec<Fate>,
    /// (stream, code) of every `RST_STREAM` written.
    pub resets: Vec<(u32, u32)>,
    pub goaway: Option<u32>,
}

/// Requests, then the server's octets.
pub struct Script {
    pub requests: Vec<&'static str>,
    pub server: Vec<u8>,
}

fn outcome_of(written: &[u8], fates: Vec<Fate>) -> Outcome {
    let frames = wire::frames(written);
    Outcome {
        fates,
        resets: frames
            .iter()
            .filter(|f| f.kind == RST_STREAM)
            .map(|f| (f.stream, f.word(0)))
            .collect(),
        // NO_ERROR is a shutdown, which is the driver's to do.
        goaway: frames
            .iter()
            .find(|f| f.kind == GOAWAY)
            .map(|f| f.word(4))
            .filter(|code| *code != 0),
    }
}

pub fn ours(script: &Script) -> Outcome {
    let mut peer = Peer::with(Config::default());
    let ids: Vec<_> = script
        .requests
        .iter()
        .map(|m| {
            let method = fsfast_http_proto::Method::from_bytes(m.as_bytes()).unwrap();
            peer.open_with(&method, &Default::default(), true)
        })
        .collect();
    let _ = peer.server(&script.server);
    let fates = ids
        .iter()
        .map(|id| {
            if peer.complete(*id) {
                Fate::Delivered(peer.status(*id).unwrap(), peer.body(*id).len())
            } else if peer.failure(*id).is_some() {
                Fate::Failed
            } else {
                Fate::Waiting
            }
        })
        .collect();
    outcome_of(&peer.written, fates)
}

async fn theirs(script: &Script) -> Outcome {
    let (client_io, mut server_io) = tokio::io::duplex(1 << 22);
    let requests = script.requests.clone();
    let handshake = h2::client::Builder::new()
        .max_header_list_size(16_384)
        .initial_window_size(16 << 20)
        .initial_connection_window_size(64 << 20)
        .handshake::<_, Bytes>(client_io);
    let (mut client, connection) = handshake.await.unwrap();
    let driver = tokio::spawn(connection);
    let mut responses = Vec::new();
    for method in requests {
        let request = http::Request::builder()
            .method(method)
            .uri("https://example.com/x")
            .body(())
            .unwrap();
        client = client.ready().await.unwrap();
        let (response, _) = client.send_request(request, true).unwrap();
        responses.push(tokio::spawn(async move {
            let response = response.await.map_err(drop)?;
            let status = response.status().as_u16();
            let mut body = response.into_body();
            let mut len = 0;
            while let Some(chunk) = body.data().await {
                let chunk = chunk.map_err(drop)?;
                len += chunk.len();
                body.flow_control()
                    .release_capacity(chunk.len())
                    .map_err(drop)?;
            }
            body.trailers().await.map_err(drop)?;
            Ok::<_, ()>((status, len))
        }));
    }
    // Everything the client writes before the script, then the script.
    let mut written = BytesMut::new();
    let wait = Duration::from_millis(100);
    while let Ok(Ok(n)) = tokio::time::timeout(wait, server_io.read_buf(&mut written)).await {
        if n == 0 {
            break;
        }
    }
    let _ = server_io.write_all(&script.server).await;
    while let Ok(Ok(n)) = tokio::time::timeout(wait, server_io.read_buf(&mut written)).await {
        if n == 0 {
            break;
        }
    }
    let mut fates = Vec::new();
    for response in responses {
        let abort = response.abort_handle();
        fates.push(match tokio::time::timeout(wait, response).await {
            Ok(Ok(Ok((status, len)))) => Fate::Delivered(status, len),
            Ok(_) => Fate::Failed,
            Err(_) => {
                abort.abort();
                Fate::Waiting
            }
        });
    }
    driver.abort();
    outcome_of(&written, fates)
}

pub fn h2_outcome(script: &Script) -> Outcome {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(theirs(script))
}

fn one(server: Vec<u8>) -> Script {
    Script {
        requests: vec!["GET", "GET"],
        server: [hello(&[]), server, ok(3, true)].concat(),
    }
}

fn cases() -> Vec<(&'static str, Script)> {
    let h = |f: &[(&str, &str)]| one(headers(1, true, f));
    let open = |f: &[(&str, &str)]| one([headers(1, false, f), data(1, true, b"abc")].concat());
    vec![
        ("upper", h(&[(":status", "200"), ("X-A", "1")])),
        ("pseudo after", h(&[("a", "1"), (":status", "200")])),
        ("unknown pseudo", h(&[(":status", "200"), (":foo", "1")])),
        ("request pseudo", h(&[(":status", "200"), (":path", "/")])),
        ("two status", h(&[(":status", "200"), (":status", "200")])),
        ("no status", h(&[("a", "1")])),
        ("status 20", h(&[(":status", "20")])),
        ("status 0200", h(&[(":status", "0200")])),
        (
            "connection",
            h(&[(":status", "200"), ("connection", "close")]),
        ),
        ("keep-alive", h(&[(":status", "200"), ("keep-alive", "1")])),
        (
            "proxy-connection",
            h(&[(":status", "200"), ("proxy-connection", "1")]),
        ),
        (
            "te chunked",
            h(&[(":status", "200"), ("transfer-encoding", "chunked")]),
        ),
        ("upgrade", h(&[(":status", "200"), ("upgrade", "x")])),
        ("te trailers", h(&[(":status", "200"), ("te", "trailers")])),
        ("te gzip", h(&[(":status", "200"), ("te", "gzip")])),
        ("leading ws", h(&[(":status", "200"), ("a", " 1")])),
        ("trailing ws", h(&[(":status", "200"), ("a", "1\t")])),
        ("nul", h(&[(":status", "200"), ("a", "1\0")])),
        ("cr", h(&[(":status", "200"), ("a", "1\r")])),
        ("ctl", h(&[(":status", "200"), ("a", "1\x01")])),
        ("space name", h(&[(":status", "200"), ("a b", "1")])),
        ("quote name", h(&[(":status", "200"), ("a\"b", "1")])),
        ("paren name", h(&[(":status", "200"), ("a(b", "1")])),
        ("colon name", h(&[(":status", "200"), ("a:b", "1")])),
        ("empty name", h(&[(":status", "200"), ("", "1")])),
        (
            "cl short",
            open(&[(":status", "200"), ("content-length", "4")]),
        ),
        (
            "cl long",
            open(&[(":status", "200"), ("content-length", "2")]),
        ),
        (
            "cl right",
            open(&[(":status", "200"), ("content-length", "3")]),
        ),
        (
            "cl nan",
            open(&[(":status", "200"), ("content-length", "x")]),
        ),
        (
            "cl plus",
            open(&[(":status", "200"), ("content-length", "+3")]),
        ),
        (
            "cl differ",
            open(&[
                (":status", "200"),
                ("content-length", "3"),
                ("content-length", "4"),
            ]),
        ),
        (
            "cl twice",
            open(&[
                (":status", "200"),
                ("content-length", "3"),
                ("content-length", "3"),
            ]),
        ),
        (
            "cl list",
            open(&[(":status", "200"), ("content-length", "3, 3")]),
        ),
        (
            "cl on end",
            h(&[(":status", "200"), ("content-length", "3")]),
        ),
        ("204 cl", h(&[(":status", "204"), ("content-length", "3")])),
        ("304 cl", h(&[(":status", "304"), ("content-length", "3")])),
        ("204 data", open(&[(":status", "204")])),
        ("304 data", open(&[(":status", "304")])),
        (
            "head cl",
            Script {
                requests: vec!["HEAD", "GET"],
                server: [
                    hello(&[]),
                    headers(1, true, &[(":status", "200"), ("content-length", "3")]),
                    ok(3, true),
                ]
                .concat(),
            },
        ),
        (
            "head data",
            Script {
                requests: vec!["HEAD", "GET"],
                server: [hello(&[]), ok(1, false), data(1, true, b"abc"), ok(3, true)].concat(),
            },
        ),
        (
            "1xx",
            one([headers(1, false, &[(":status", "100")]), ok(1, true)].concat()),
        ),
        ("1xx end", one(headers(1, true, &[(":status", "100")]))),
        (
            "101",
            one([headers(1, false, &[(":status", "101")]), ok(1, true)].concat()),
        ),
        ("data first", one(data(1, true, b"a"))),
        (
            "second headers",
            one([ok(1, false), ok(1, false), data(1, true, b"a")].concat()),
        ),
        (
            "trailers",
            one([
                ok(1, false),
                data(1, false, b"a"),
                headers(1, true, &[("x", "1")]),
            ]
            .concat()),
        ),
        (
            "trailer pseudo",
            one([ok(1, false), headers(1, true, &[(":status", "200")])].concat()),
        ),
        (
            "trailer no end",
            one([
                ok(1, false),
                headers(1, false, &[("x", "1")]),
                data(1, true, b""),
            ]
            .concat()),
        ),
        (
            "after end data",
            one([ok(1, true), data(1, true, b"a")].concat()),
        ),
        (
            "after end headers",
            one([ok(1, true), ok(1, true)].concat()),
        ),
        (
            "after end window",
            one([ok(1, true), window_update(1, 5)].concat()),
        ),
        ("after end rst", one([ok(1, true), rst(1, 0)].concat())),
        ("idle data", one(data(5, true, b"a"))),
        ("idle headers", one(ok(5, true))),
        ("idle rst", one(rst(5, 0))),
        ("idle window", one(window_update(5, 1))),
        ("even data", one(data(2, true, b"a"))),
        ("even headers", one(ok(2, true))),
        (
            "push",
            one(frame(PUSH_PROMISE, END_HEADERS, 1, &[0, 0, 0, 2])),
        ),
        ("ack twice", one(settings_ack())),
        ("zero window stream", one(window_update(1, 0))),
        ("zero window conn", one(window_update(0, 0))),
        ("window overflow conn", one(window_update(0, 0x7fff_ffff))),
        ("window overflow stream", one(window_update(1, 0x7fff_ffff))),
        (
            "init window overflow",
            one([window_update(1, 100), settings(&[(4, 0x7fff_ffff)])].concat()),
        ),
        ("priority short", one(frame(PRIORITY, 0, 1, &[0; 4]))),
        ("ping", one(ping(false, [1; 8]))),
        ("unknown", one(unknown(1))),
        ("rst", one(rst(1, 8))),
        ("refused", one(rst(1, 7))),
        ("goaway", one(goaway(0, 0))),
        (
            "continuation alone",
            one(frame(CONTINUATION, END_HEADERS, 1, b"")),
        ),
        (
            "interleaved",
            one([
                frame(HEADERS, 0, 1, &block(&[(":status", "200")])),
                ping(false, [0; 8]),
            ]
            .concat()),
        ),
        (
            "bad hpack",
            one(frame(HEADERS, END_HEADERS | END_STREAM, 1, &[0x80])),
        ),
        (
            "big list",
            one(headers(
                1,
                true,
                &[(":status", "200"), ("a", &"x".repeat(16_400))],
            )),
        ),
        (
            "first not settings",
            Script {
                requests: vec!["GET"],
                server: ok(1, true),
            },
        ),
        (
            "http1",
            Script {
                requests: vec!["GET"],
                server: b"HTTP/1.1 400 Bad Request\r\n\r\n".to_vec(),
            },
        ),
    ]
}

/// The differences that are meant: the case, the row or decision that says
/// why, and what differs. An entry whose case no longer differs fails.
const ALLOWED: &str = include_str!("h2-differences.txt");

fn differences(cases: Vec<(String, Script)>) -> Vec<(String, String)> {
    cases
        .into_iter()
        .filter_map(|(name, script)| {
            let (a, b) = (ours(&script), h2_outcome(&script));
            (a != b).then(|| (name, format!("ours {a:?}\n  h2   {b:?}")))
        })
        .collect()
}

// spec: none
// Plan H17: the `h2` crate is the oracle that is not ours.
#[test]
fn h17_scripts_played_to_h2_and_to_us_end_alike() {
    let allowed: Vec<&str> = ALLOWED
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.split('\t').next().unwrap())
        .collect();
    let named = cases()
        .into_iter()
        .map(|(n, s)| (n.to_owned(), s))
        .collect();
    let differ = differences(named);
    let unexplained: Vec<_> = differ
        .iter()
        .filter(|(name, _)| !allowed.contains(&name.as_str()))
        .map(|(name, d)| format!("{name}:\n  {d}"))
        .collect();
    assert!(unexplained.is_empty(), "{}", unexplained.join("\n"));
    for name in allowed.iter().filter(|n| !n.starts_with("seed-")) {
        assert!(
            differ.iter().any(|(n, _)| n == *name),
            "{name} no longer differs: remove it from h2-differences.txt"
        );
    }
}

/// The requests and the server's octets of a corpus file of the fuzz target
/// `h2_conn` (its format is described there): the opened streams and what
/// the server sends; the client's other operations are left out.
fn script_of(mut data: &[u8]) -> Script {
    let mut script = Script {
        requests: Vec::new(),
        server: Vec::new(),
    };
    data = data.get(2..).unwrap_or_default();
    while let Some((&tag, rest)) = data.split_first() {
        let skip = match tag % 7 {
            0 => {
                let len = usize::from(u16::from_be_bytes([rest[0], rest[1]]));
                let octets = &rest[2..(2 + len).min(rest.len())];
                script.server.extend_from_slice(octets);
                2 + octets.len()
            }
            1 => {
                script
                    .requests
                    .push(if rest[0] & 2 != 0 { "HEAD" } else { "GET" });
                1
            }
            2 => 4,
            3 => 3,
            4 | 5 => 1,
            _ => 0,
        };
        data = &rest[skip..];
    }
    script
}

// spec: none
// Plan H17: the fuzz corpus too.
#[test]
fn h17_the_fuzz_corpus_ends_alike() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fuzz/corpus/h2_conn");
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("seed-")
        })
        .collect();
    files.sort();
    assert!(!files.is_empty());
    let named = files
        .iter()
        .map(|p| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            (name, script_of(&std::fs::read(p).unwrap()))
        })
        .collect();
    let differ = differences(named);
    let allowed: Vec<&str> = ALLOWED
        .lines()
        .map(|l| l.split('\t').next().unwrap())
        .collect();
    let unexplained: Vec<_> = differ
        .iter()
        .filter(|(name, _)| !allowed.contains(&name.as_str()))
        .map(|(name, d)| format!("{name}:\n  {d}"))
        .collect();
    assert!(unexplained.is_empty(), "{}", unexplained.join("\n"));
}
