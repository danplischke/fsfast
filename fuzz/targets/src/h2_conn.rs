//! The HTTP/2 connection state machine of `fsfast-http-proto` with the fuzzer
//! as the server: the input is a script of server octets and client
//! operations.
//!
//! The oracles keep their own account from the script: what the server
//! granted in windows, read with the frame decoder (which has its own target),
//! and what it sent against ours.
//!
//! The format, after two octets that seed how server octets are cut into
//! reads: operations, each a tag octet and its arguments.
//!
//! | Tag | Arguments | Operation |
//! |---|---|---|
//! | 0 | length (2), octets | the server sends |
//! | 1 | flags (1): 1 no content, 2 `HEAD` | open a stream |
//! | 2 | stream (1), length (2), end (1) | send content |
//! | 3 | stream (1), length (2) | the reader takes |
//! | 4 | stream (1) | cancel |
//! | 5 | seconds (1) | 0: ping; else the clock goes on |
//! | 6 | | close |
//!
//! `tests/h2_conn/differential.rs` of the crate reads tags 0 and 1 of the
//! corpus and plays them to `h2::client` too.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use fsfast_http_proto::Method;
use fsfast_http_proto::h2::conn::{Config, Connection, Event, Request};
use fsfast_http_proto::h2::frame::{Frame, FrameDecoder, HEADER_LEN, Scope, StreamId};
use fsfast_http_proto::header::HeaderMap;

use crate::alloc::{Budget, check};

/// The connection holds at most its windows, one field block and the queues;
/// everything that grows does so with the input.
const BUDGET: Budget = Budget {
    base: 1 << 20,
    per_byte: 128,
};

static ZEROS: [u8; 1 << 16] = [0; 1 << 16];

#[derive(Debug)]
enum Op<'a> {
    Server(&'a [u8]),
    Open(u8),
    Send(u8, u16, bool),
    Take(u8, u16),
    Cancel(u8),
    Clock(u8),
    Close,
}

fn ops(mut data: &[u8]) -> impl Iterator<Item = Op<'_>> {
    std::iter::from_fn(move || {
        let (&tag, rest) = data.split_first()?;
        data = rest;
        let mut octet = || {
            let (&b, rest) = data.split_first()?;
            data = rest;
            Some(b)
        };
        Some(match tag % 7 {
            0 => {
                let len = u16::from_be_bytes([octet()?, octet()?]);
                let (octets, rest) = data.split_at(usize::from(len).min(data.len()));
                data = rest;
                Op::Server(octets)
            }
            1 => Op::Open(octet()?),
            2 => {
                let stream = octet()?;
                let len = u16::from_be_bytes([octet()?, octet()?]);
                Op::Send(stream, len, octet()? & 1 != 0)
            }
            3 => Op::Take(octet()?, u16::from_be_bytes([octet()?, octet()?])),
            4 => Op::Cancel(octet()?),
            5 => Op::Clock(octet()?),
            _ => Op::Close,
        })
    })
}

/// What the script granted and sent, counted apart from the connection.
struct Model {
    decoder: FrameDecoder,
    unread: BytesMut,
    broken: bool,
    /// Windows the server granted, less what we sent: the connection's, and
    /// per stream without the initial window.
    connection: i64,
    initial: i64,
    streams: HashMap<u32, i64>,
    /// `DATA` the server sent, padding included, and what we gave back.
    received: u64,
    returned: u64,
}

impl Model {
    fn server(&mut self, octets: &[u8]) {
        self.unread.extend_from_slice(octets);
        while !self.broken {
            match self.decoder.decode(&mut self.unread) {
                Ok(Some(Frame::Settings(s))) => {
                    if let Some(window) = s.initial_window_size {
                        self.initial = i64::from(window);
                    }
                }
                Ok(Some(Frame::WindowUpdate { stream, increment })) => match stream {
                    None => self.connection += i64::from(increment),
                    Some(id) => *self.streams.entry(id.get()).or_default() += i64::from(increment),
                },
                Ok(Some(Frame::Data { flow_len, .. })) => self.received += u64::from(flow_len),
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(e) => self.broken = e.scope == Scope::Connection,
            }
        }
    }
}

/// What happened, to compare two runs.
#[derive(Debug, Default, PartialEq)]
struct Trace {
    events: Vec<String>,
    written: Vec<u8>,
}

struct Run {
    conn: Connection,
    buf: BytesMut,
    model: Model,
    trace: Trace,
    ids: Vec<StreamId>,
    now: Instant,
    start: Instant,
    /// Octets written up to the end of the connection.
    at_end: Option<usize>,
    /// Streams that have had their head, and those that are over.
    heads: Vec<StreamId>,
    over: Vec<StreamId>,
    cut: u32,
}

impl Run {
    fn new(start: Instant, cut: u32) -> Run {
        let config = Config {
            stream_window: 70_000,
            connection_window: 140_000,
            settings_timeout: Some(Duration::from_secs(200)),
            ..Config::default()
        };
        Run {
            conn: Connection::new(config, start),
            buf: BytesMut::new(),
            model: Model {
                decoder: FrameDecoder::new(),
                unread: BytesMut::new(),
                broken: false,
                connection: 65_535,
                initial: 65_535,
                streams: HashMap::new(),
                received: 0,
                returned: 0,
            },
            trace: Trace::default(),
            ids: Vec::new(),
            now: start,
            start,
            at_end: None,
            heads: Vec::new(),
            over: Vec::new(),
            cut,
        }
    }

    fn events(&mut self) {
        while let Some(event) = self.conn.poll_event() {
            let stream = match &event {
                Event::Response { stream, .. }
                | Event::Data { stream, .. }
                | Event::End { stream }
                | Event::Failed { stream, .. }
                | Event::StopSending { stream } => *stream,
            };
            assert!(
                self.ids.contains(&stream),
                "an event of a stream never opened"
            );
            match &event {
                Event::Response { .. } => {
                    assert!(!self.heads.contains(&stream), "two heads");
                    assert!(!self.over.contains(&stream));
                    self.heads.push(stream);
                }
                Event::Data { .. } => {
                    assert!(self.heads.contains(&stream), "content before the head");
                    assert!(!self.over.contains(&stream), "content after the end");
                }
                Event::End { .. } => {
                    assert!(self.heads.contains(&stream));
                    assert!(!self.over.contains(&stream), "two ends");
                    self.over.push(stream);
                }
                Event::Failed { .. } => {
                    assert!(!self.over.contains(&stream), "failed after the end");
                    self.over.push(stream);
                }
                Event::StopSending { .. } => {}
            }
            let text = match event {
                Event::Data { stream, data } => format!("data {} {data:?}", stream.get()),
                other => format!("{other:?}"),
            };
            self.trace.events.push(text);
        }
    }

    /// Take the output and check it against the account.
    fn output(&mut self) {
        let mut out = BytesMut::new();
        self.conn.take_output(&mut out);
        let mut octets: &[u8] = &out;
        if let Some(rest) = octets.strip_prefix(&fsfast_http_proto::h2::conn::PREFACE[..]) {
            octets = rest;
        }
        while let Some(header) = octets.first_chunk::<HEADER_LEN>() {
            let len = u32::from_be_bytes([0, header[0], header[1], header[2]]) as usize;
            let stream = u32::from_be_bytes([header[5], header[6], header[7], header[8]]);
            if self.at_end.is_some() {
                assert_eq!(header[3], 7, "a frame after the end of the connection");
            }
            if header[3] == 8 && stream == 0 {
                let n = octets[HEADER_LEN..HEADER_LEN + 4].try_into().unwrap();
                self.model.returned += u64::from(u32::from_be_bytes(n));
            }
            octets = &octets[HEADER_LEN + len..];
        }
        assert!(octets.is_empty(), "a broken frame was written");
        // The first of them is the preface's.
        let preface = 140_000 - 65_535;
        assert!(
            self.model.returned <= preface + self.model.received,
            "more credit given back than content received"
        );
        self.trace.written.extend_from_slice(&out);
        if self.conn.error().is_some() {
            self.at_end.get_or_insert(self.trace.written.len());
        }
    }

    fn server(&mut self, mut octets: &[u8]) {
        if self.conn.error().is_some() {
            return;
        }
        self.model.server(octets);
        let mut state = self.cut | 1 << 20;
        loop {
            let n = if self.cut == 0 {
                octets.len()
            } else {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (1 + state as usize % (1 + self.cut as usize % 97)).min(octets.len())
            };
            let (piece, rest) = octets.split_at(n);
            octets = rest;
            self.buf.extend_from_slice(piece);
            loop {
                let result = self.conn.receive(&mut self.buf);
                self.events();
                match result {
                    Ok(true) => self.output(),
                    Ok(false) => break,
                    Err(error) => {
                        assert_eq!(self.conn.receive(&mut self.buf), Err(error));
                        return;
                    }
                }
            }
            if octets.is_empty() {
                return;
            }
        }
    }

    fn pick(&self, stream: u8) -> Option<StreamId> {
        let n = self.ids.len();
        (n > 0).then(|| self.ids[usize::from(stream) % n])
    }

    fn op(&mut self, op: &Op<'_>) {
        match *op {
            Op::Server(octets) => self.server(octets),
            Op::Open(flags) => {
                let headers = HeaderMap::new();
                let method = if flags & 2 != 0 {
                    Method::HEAD
                } else {
                    Method::PUT
                };
                let allowed = self.conn.can_open();
                let before = self.conn.active_streams();
                let opened = self.conn.open(&Request {
                    method: &method,
                    scheme: "https",
                    authority: "example.com",
                    path: "/a",
                    headers: &headers,
                    end_stream: flags & 1 != 0,
                });
                assert_eq!(opened.is_ok(), allowed);
                if let Ok(id) = opened {
                    assert!(
                        before < self.conn.max_streams(),
                        "more streams than allowed"
                    );
                    assert!(self.ids.last().is_none_or(|last| *last < id));
                    self.ids.push(id);
                }
            }
            Op::Send(stream, len, end) => {
                let Some(id) = self.pick(stream) else { return };
                let mut content = Bytes::from_static(&ZEROS[..usize::from(len)]);
                loop {
                    self.output();
                    let Ok(Some((header, payload))) = self.conn.send_data(id, &mut content, end)
                    else {
                        break;
                    };
                    let n = payload.len() as i64;
                    let window = self.model.initial
                        + self.model.streams.get(&id.get()).copied().unwrap_or(0);
                    if n > 0 {
                        assert!(n <= window, "beyond the stream's window");
                        assert!(n <= self.model.connection, "beyond the connection's window");
                    }
                    self.model.connection -= n;
                    *self.model.streams.entry(id.get()).or_default() -= n;
                    self.trace.written.extend_from_slice(&header);
                    self.trace.written.extend_from_slice(&payload);
                    if content.is_empty() {
                        break;
                    }
                }
            }
            Op::Take(stream, len) => {
                if let Some(id) = self.pick(stream) {
                    self.conn.consume(id, usize::from(len));
                }
            }
            Op::Cancel(stream) => {
                if let Some(id) = self.pick(stream) {
                    self.conn.cancel(id);
                    // Its events are dropped with it.
                    self.over.push(id);
                }
            }
            Op::Clock(0) => {
                self.conn.ping(self.now);
            }
            Op::Clock(seconds) => {
                self.now += Duration::from_secs(u64::from(seconds));
                self.conn.handle_timeout(self.now);
                if let Some(at) = self.conn.poll_timeout() {
                    assert!(at > self.now && at >= self.start);
                }
            }
            Op::Close => self.conn.close(),
        }
        self.events();
        self.output();
        assert!(self.conn.tracked_streams() <= self.ids.len() + 1024);
    }
}

fn run(start: Instant, cut: u32, script: &[u8]) -> Trace {
    let mut run = Run::new(start, cut);
    run.output();
    for op in ops(script) {
        run.op(&op);
    }
    run.conn.eof();
    run.events();
    run.output();
    run.trace
}

/// Octets 0 and 1 seed the piece sizes; the rest is the script.
pub fn h2_conn(data: &[u8]) {
    let Some((&[a, b], script)) = data.split_first_chunk() else {
        return;
    };
    let start = Instant::now();
    check("h2_conn", data.len(), BUDGET, || {
        let whole = run(start, 0, script);
        let cut = u32::from(u16::from_be_bytes([a, b]));
        assert_eq!(
            run(start, cut, script),
            whole,
            "the result depends on the reads"
        );
        // The traces are produced output.
        whole.written.len() + whole.events.iter().map(String::len).sum::<usize>()
    });
}

fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    digits
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

/// Seeds: a request and its answer, both directions of flow control, resets,
/// `GOAWAY` and a few errors.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    // The server's SETTINGS and the acknowledgement of ours.
    const HELLO: &str = "000000 04 00 00000000 000000 04 01 00000000";
    // Operations: "O" opens (flags in hex), "S" is followed by server frames.
    let scripts: [&[&str]; 8] = [
        // A GET answered with content in two frames and trailers.
        &[
            "O01",
            "H",
            "S000001 01 04 00000001 88 000003 00 00 00000001 616263 000001 01 05 00000001 89",
        ],
        // Two requests: a reset and a GOAWAY.
        &[
            "O01",
            "O01",
            "H",
            "S000004 03 00 00000001 00000007 000008 07 00 00000000 00000001 00000000",
        ],
        // An upload, the window made smaller, credit, a response.
        &[
            "O00",
            "H",
            "X02 00 ffff 00",
            // Room on the stream and none on the connection.
            "S000004 08 00 00000001 0000ffff",
            "X02 00 0100 00",
            "S000006 04 00 00000000 0004 00004000 000004 08 00 00000001 0000ffff 000004 08 00 00000000 0000ffff",
            "X02 00 0100 01",
            "S000001 01 05 00000001 88",
        ],
        // Content that the reader takes late, padded; then cancelled.
        &[
            "O01",
            "H",
            "S000001 01 04 00000001 88 000005 00 08 00000001 02 6162 0000",
            "X03 00 0002",
            "X04 00",
            "S000001 00 01 00000001 63",
        ],
        // A field block in two frames, pings, an unknown frame, a priority.
        &[
            "O01",
            "H",
            "S000000 01 01 00000001 000001 09 04 00000001 88 000008 06 00 00000000 0102030405060708",
            "S000002 42 00 00000000 6869 000005 02 00 00000001 0000000001",
            "X05 00",
            "X05 0b",
        ],
        // Errors: content on an idle stream.
        &["O01", "H", "S000001 00 01 00000005 61"],
        // A block that does not decode.
        &["O01", "H", "S000001 01 05 00000001 80"],
        // HEAD with a content-length, then close.
        &[
            "O03",
            "H",
            "S000013 01 05 00000001 88 000e 636f6e74656e742d6c656e677468 01 33",
            "X06",
        ],
    ];
    scripts
        .iter()
        .zip(0_u8..)
        .map(|(script, i)| {
            let mut out = vec![0, i];
            for step in *script {
                let (kind, rest) = step.split_at(1);
                match kind {
                    "O" => {
                        out.push(1);
                        out.extend(hex(rest));
                    }
                    "X" => out.extend(hex(rest)),
                    _ => {
                        let octets = hex(if kind == "H" { HELLO } else { rest });
                        out.push(0);
                        out.extend((octets.len() as u16).to_be_bytes());
                        out.extend(octets);
                    }
                }
            }
            ("h2_conn", out)
        })
        .collect()
}
