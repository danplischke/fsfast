//! The tests of the HTTP/1.1 codec (docs/phases/http-client-plan.md, group C).
//!
//! The oracles are octets written out from RFC 9112, the request transcripts
//! recorded from today's client (plan A4), a reference chunk decoder that
//! shares no code with ours, and `httparse`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod body;
mod chunked;
mod head;
mod reference;
mod request;

use bytes::BytesMut;
use fsfast_http_proto::h1::{BodyDecoder, BodyKind, DecodeError, Decoded, ResponseParser};
use fsfast_http_proto::{Method, Version};

/// How a run of the decoder over a server's octets ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum End {
    /// The message is complete.
    Complete,
    /// The octets ran out first.
    More,
    /// The message was refused.
    Refused(DecodeError),
}

/// Everything a caller learns from the octets of one response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Outcome {
    /// Status, version, body framing and persistence, once the head was read.
    pub(crate) head: Option<(u16, Version, BodyKind, bool)>,
    /// The field lines of the head, `name: value`.
    pub(crate) fields: Vec<String>,
    /// The content.
    pub(crate) body: Vec<u8>,
    pub(crate) end: End,
    /// The octets that belong to no part of this response.
    pub(crate) rest: Vec<u8>,
}

impl Outcome {
    pub(crate) fn status(&self) -> u16 {
        self.head.expect("a head").0
    }

    pub(crate) fn kind(&self) -> BodyKind {
        self.head.expect("a head").2
    }

    pub(crate) fn persistent(&self) -> bool {
        self.head.expect("a head").3
    }

    pub(crate) fn refused(&self) -> DecodeError {
        match self.end {
            End::Refused(e) => e,
            other => panic!("not refused: {other:?} {self:?}"),
        }
    }
}

/// Decode the response to `method` out of `pieces`, which arrive one after
/// another.
pub(crate) fn run(method: &Method, pieces: &[&[u8]]) -> Outcome {
    let mut parser = ResponseParser::new(method);
    let mut decoder: Option<BodyDecoder> = None;
    let mut buf = BytesMut::new();
    let mut out = Outcome {
        head: None,
        fields: Vec::new(),
        body: Vec::new(),
        end: End::More,
        rest: Vec::new(),
    };
    let mut pieces = pieces.iter();
    'feed: for piece in pieces.by_ref() {
        buf.extend_from_slice(piece);
        if decoder.is_none() {
            match parser.parse(&mut buf) {
                Ok(None) => continue,
                Ok(Some(r)) => {
                    out.head = Some((r.status.as_u16(), r.version, r.body, r.persistent));
                    out.fields = r
                        .headers
                        .iter()
                        .map(|(n, v)| format!("{n}: {}", String::from_utf8_lossy(v.as_bytes())))
                        .collect();
                    decoder = Some(BodyDecoder::new(r.body));
                }
                Err(e) => {
                    out.end = End::Refused(e);
                    break;
                }
            }
        }
        if let Some(d) = &mut decoder {
            loop {
                match d.decode(&mut buf) {
                    Ok(Decoded::Data(data)) => out.body.extend_from_slice(&data),
                    Ok(Decoded::More) => break,
                    Ok(Decoded::End) => {
                        out.end = End::Complete;
                        break 'feed;
                    }
                    Err(e) => {
                        out.end = End::Refused(e);
                        break 'feed;
                    }
                }
            }
        }
    }
    // What was not looked at is left over too; after a refusal it does not
    // matter, and would differ with the pieces.
    if !matches!(out.end, End::Refused(_)) {
        out.rest = buf.to_vec();
        for piece in pieces {
            out.rest.extend_from_slice(piece);
        }
    }
    out
}

/// The response to a GET in one piece.
pub(crate) fn get(wire: &[u8]) -> Outcome {
    run(&Method::GET, &[wire])
}

/// The outcome of `wire`, which is the same however the octets are cut: in
/// one piece, one by one and, if it is short, at every single place.
pub(crate) fn every_split(method: &Method, wire: &[u8]) -> Outcome {
    let whole = run(method, &[wire]);
    let octets: Vec<&[u8]> = wire.chunks(1).collect();
    assert_eq!(
        run(method, &octets),
        whole,
        "octet by octet: {}",
        show(wire)
    );
    if wire.len() <= 1024 {
        for at in 0..=wire.len() {
            let (a, b) = wire.split_at(at);
            assert_eq!(run(method, &[a, b]), whole, "split at {at}: {}", show(wire));
        }
    }
    whole
}

pub(crate) fn show(octets: &[u8]) -> String {
    String::from_utf8_lossy(octets).escape_debug().to_string()
}
