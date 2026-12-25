//! Our connection with a scripted server in front of it.

use std::time::Instant;

use bytes::{Bytes, BytesMut};
use fsfast_http_proto::Method;
use fsfast_http_proto::h2::conn::{Config, Connection, ConnectionError, Event, Failure, Request};
use fsfast_http_proto::h2::frame::StreamId;
use fsfast_http_proto::header::HeaderMap;

use crate::wire::{self, Sent};

pub struct Peer {
    pub conn: Connection,
    pub events: Vec<Event>,
    /// Everything the client wrote, preface included.
    pub written: Vec<u8>,
    buf: BytesMut,
    pub now: Instant,
}

pub fn request<'a>(method: &'a Method, headers: &'a HeaderMap, end: bool) -> Request<'a> {
    Request {
        method,
        scheme: "https",
        authority: "example.com",
        path: "/x",
        headers,
        end_stream: end,
    }
}

impl Peer {
    pub fn with(config: Config) -> Peer {
        let now = Instant::now();
        let mut peer = Peer {
            conn: Connection::new(config, now),
            events: Vec::new(),
            written: Vec::new(),
            buf: BytesMut::new(),
            now,
        };
        peer.flush();
        peer
    }

    /// A connection on which the server has said hello.
    pub fn hello(config: Config, entries: &[(u16, u32)]) -> Peer {
        let mut peer = Peer::with(config);
        peer.server(&wire::hello(entries)).unwrap();
        peer
    }

    pub fn new() -> Peer {
        Peer::hello(Config::default(), &[])
    }

    pub fn flush(&mut self) {
        let mut out = BytesMut::new();
        self.conn.take_output(&mut out);
        self.written.extend_from_slice(&out);
    }

    /// Feed the server's octets; read the events and write the output.
    pub fn server(&mut self, octets: &[u8]) -> Result<(), ConnectionError> {
        self.buf.extend_from_slice(octets);
        loop {
            let result = self.conn.receive(&mut self.buf);
            while let Some(event) = self.conn.poll_event() {
                self.events.push(event);
            }
            self.flush();
            match result {
                Ok(true) => {}
                Ok(false) => return Ok(()),
                Err(error) => return Err(error),
            }
        }
    }

    /// Open a request with `method`; `end` for one without content.
    pub fn open_with(&mut self, method: &Method, headers: &HeaderMap, end: bool) -> StreamId {
        let id = self.conn.open(&request(method, headers, end)).unwrap();
        self.flush();
        id
    }

    pub fn get(&mut self) -> StreamId {
        self.open_with(&Method::GET, &HeaderMap::new(), true)
    }

    pub fn put(&mut self) -> StreamId {
        self.open_with(&Method::PUT, &HeaderMap::new(), false)
    }

    /// Send as much of `data` as the windows allow; the octets sent.
    pub fn upload(&mut self, id: StreamId, data: &mut Bytes, end: bool) -> usize {
        let mut sent = 0;
        while let Some((header, payload)) = self.conn.send_data(id, data, end).unwrap() {
            sent += payload.len();
            self.written.extend_from_slice(&header);
            self.written.extend_from_slice(&payload);
            if data.is_empty() {
                break;
            }
        }
        sent
    }

    pub fn frames(&self) -> Vec<Sent> {
        wire::frames(&self.written)
    }

    pub fn sent(&self, kind: u8) -> Vec<Sent> {
        self.frames()
            .into_iter()
            .filter(|f| f.kind == kind)
            .collect()
    }

    /// The codes of the `RST_STREAM` frames we wrote for `stream`.
    pub fn resets(&self, stream: u32) -> Vec<u32> {
        self.sent(wire::RST_STREAM)
            .iter()
            .filter(|f| f.stream == stream)
            .map(|f| f.word(0))
            .collect()
    }

    pub fn goaway(&self) -> Option<(u32, u32)> {
        self.sent(wire::GOAWAY)
            .first()
            .map(|f| (f.word(0), f.word(4)))
    }

    /// The octets of `WINDOW_UPDATE` credit given for `stream` (0: the
    /// connection).
    pub fn credit(&self, stream: u32) -> u64 {
        self.sent(wire::WINDOW_UPDATE)
            .iter()
            .filter(|f| f.stream == stream)
            .map(|f| u64::from(f.word(0)))
            .sum()
    }

    pub fn failure(&self, id: StreamId) -> Option<Failure> {
        self.events.iter().find_map(|e| match e {
            Event::Failed { stream, failure } if *stream == id => Some(*failure),
            _ => None,
        })
    }

    pub fn status(&self, id: StreamId) -> Option<u16> {
        self.events.iter().find_map(|e| match e {
            Event::Response { stream, status, .. } if *stream == id => Some(status.as_u16()),
            _ => None,
        })
    }

    pub fn ended(&self, id: StreamId) -> bool {
        self.events
            .iter()
            .any(|e| matches!(e, Event::End { stream } if *stream == id))
    }

    pub fn body(&self, id: StreamId) -> Vec<u8> {
        self.events
            .iter()
            .filter_map(|e| match e {
                Event::Data { stream, data } if *stream == id => Some(data.to_vec()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    /// Delivered: a head and the end, and no failure.
    pub fn complete(&self, id: StreamId) -> bool {
        self.status(id).is_some() && self.ended(id) && self.failure(id).is_none()
    }
}
