//! The tests of the HTTP/2 frame codec (docs/phases/http-client-plan.md, H1 to
//! H3). The oracles are octets written out from the layouts of RFC 9113,
//! sections 4, 6 and 7: the codec never produces what the codec then reads.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod layouts;
mod rules;
mod split;
mod write;

use bytes::{Bytes, BytesMut};
use fsfast_http_proto::h2::frame::{
    ErrorCode, Fault, Frame, FrameDecoder, FrameError, Scope, StreamId,
};

/// The octets written out in `text`, two hex digits each, spaces ignored.
pub(crate) fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    assert_eq!(digits.len() % 2, 0, "{text}");
    digits
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

/// A frame of `len` zero octets, or with the payload given.
pub(crate) fn raw(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(payload.len()).unwrap().to_be_bytes()[1..].to_vec();
    out.extend([kind, flags]);
    out.extend(stream.to_be_bytes());
    out.extend(payload);
    out
}

pub(crate) fn id(n: u32) -> StreamId {
    StreamId::new(n).unwrap()
}

/// Decode the one frame `wire` holds, all of it.
pub(crate) fn one(wire: &[u8]) -> Result<Frame, FrameError> {
    let mut buf = BytesMut::from(wire);
    let frame = FrameDecoder::new().decode(&mut buf)?;
    assert!(buf.is_empty(), "octets left over");
    Ok(frame.expect("a complete frame"))
}

pub(crate) fn frame(text: &str) -> Frame {
    one(&hex(text)).unwrap()
}

pub(crate) fn error(wire: &[u8]) -> FrameError {
    let mut buf = BytesMut::from(wire);
    FrameDecoder::new()
        .decode(&mut buf)
        .expect_err("the frame is refused")
}

pub(crate) fn connection(code: ErrorCode, fault: Fault) -> FrameError {
    FrameError {
        scope: Scope::Connection,
        code,
        fault,
    }
}

pub(crate) fn stream_error(stream: u32, code: ErrorCode, fault: Fault) -> FrameError {
    FrameError {
        scope: Scope::Stream(id(stream)),
        code,
        fault,
    }
}

pub(crate) fn data(stream: u32, end_stream: bool, octets: &str, flow_len: u32) -> Frame {
    Frame::Data {
        stream: id(stream),
        end_stream,
        data: Bytes::copy_from_slice(octets.as_bytes()),
        flow_len,
    }
}

pub(crate) fn headers(stream: u32, end_stream: bool, end_headers: bool, f: &str) -> Frame {
    Frame::Headers {
        stream: id(stream),
        end_stream,
        end_headers,
        fragment: Bytes::copy_from_slice(f.as_bytes()),
    }
}
