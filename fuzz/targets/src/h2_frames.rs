//! The HTTP/2 frame codec of `fsfast-http-proto`, fed by a hostile server.

use bytes::BytesMut;
use fsfast_http_proto::h2::frame::{
    Frame, FrameDecoder, FrameError, HEADER_LEN, MaxFrameSize, Scope, StreamId, data_header,
    write_field_block, write_goaway, write_ping, write_rst_stream, write_settings,
    write_settings_ack, write_window_update,
};

use crate::alloc::{Budget, check};

const BUDGET: Budget = Budget {
    base: 1 << 20,
    per_byte: 128,
};

/// `data` in pieces of 1 to 64 octets chosen by `seed`.
fn pieces(data: &[u8], seed: u16) -> impl Iterator<Item = &[u8]> {
    let mut state = u32::from(seed) | 1 << 16;
    let mut rest = data;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        let n = (1 + state as usize % (1 + usize::from(seed % 64))).min(rest.len());
        let (piece, tail) = rest.split_at(n);
        rest = tail;
        Some(piece)
    })
}

/// A frame or error, and the octets of the stream up to its end.
type Event = (Result<Frame, FrameError>, usize);

fn events<'a>(pieces: impl Iterator<Item = &'a [u8]>) -> Vec<Event> {
    let mut decoder = FrameDecoder::new();
    let mut buf = BytesMut::new();
    let mut out = Vec::new();
    let mut fed = 0;
    for piece in pieces {
        buf.extend_from_slice(piece);
        fed += piece.len();
        loop {
            match decoder.decode(&mut buf) {
                Ok(None) => {
                    assert!(
                        buf.len() < HEADER_LEN + MaxFrameSize::MIN.get() as usize,
                        "more than one frame buffered"
                    );
                    break;
                }
                Ok(Some(frame)) => out.push((Ok(frame), fed - buf.len())),
                Err(error) if error.scope == Scope::Connection => {
                    assert_eq!(decoder.decode(&mut buf), Err(error), "an error is final");
                    out.push((Err(error), 0));
                    return out;
                }
                Err(error) => out.push((Err(error), fed - buf.len())),
            }
        }
    }
    out
}

/// The frame `wire` as we would write it: no undefined flag, no reserved bit,
/// no padding and no priority fields.
fn normalised(wire: &[u8], defined: u8) -> Vec<u8> {
    let kind = wire[3];
    let flags = wire[4];
    let mut payload = &wire[HEADER_LEN..];
    if matches!(kind, 0 | 1) && flags & 0x08 != 0 {
        let pad = usize::from(payload[0]);
        payload = &payload[1..payload.len() - pad];
    }
    if kind == 1 && flags & 0x20 != 0 {
        payload = &payload[5..];
    }
    let mut payload = payload.to_vec();
    if kind == 7 {
        payload.truncate(8);
        payload[0] &= 0x7f;
    }
    if kind == 8 {
        payload[0] &= 0x7f;
    }
    let mut out = (payload.len() as u32).to_be_bytes()[1..].to_vec();
    out.extend([kind, flags & defined, wire[5] & 0x7f]);
    out.extend_from_slice(&wire[6..HEADER_LEN]);
    out.extend(payload);
    out
}

/// What is written for a decoded frame equals what arrived, normalised.
fn written_again(wire: &[u8], frame: &Frame) {
    let max = MaxFrameSize::MIN;
    let mut out = BytesMut::new();
    let defined = match frame {
        Frame::Data {
            stream,
            end_stream,
            data,
            flow_len,
        } => {
            assert_eq!(*flow_len as usize, wire.len() - HEADER_LEN);
            out.extend_from_slice(&data_header(*stream, data.len(), *end_stream, max).unwrap());
            out.extend_from_slice(data);
            0x01
        }
        Frame::Headers {
            stream,
            end_stream,
            end_headers: true,
            fragment,
        } => {
            write_field_block(*stream, fragment, *end_stream, max, &mut out);
            0x05
        }
        Frame::RstStream { stream, code } => {
            write_rst_stream(*stream, *code, &mut out);
            0
        }
        Frame::Settings(settings) => {
            // Unknown and repeated parameters are not written again, so the
            // values are compared, not the octets.
            write_settings(settings, &mut out).unwrap();
            let again = FrameDecoder::new().decode(&mut out);
            assert_eq!(again.as_ref(), Ok(&Some(frame.clone())));
            return;
        }
        Frame::SettingsAck => {
            write_settings_ack(&mut out);
            0x01
        }
        Frame::Ping { ack, payload } => {
            write_ping(*ack, *payload, &mut out);
            0x01
        }
        Frame::GoAway {
            last_stream, code, ..
        } => {
            write_goaway(*last_stream, *code, &mut out);
            0
        }
        Frame::WindowUpdate { stream, increment } => {
            write_window_update(*stream, *increment, &mut out).unwrap();
            0
        }
        // A client writes no PRIORITY and no unknown frame, and a part of a
        // block only as a part of `write_field_block`.
        Frame::Headers { .. }
        | Frame::Priority { .. }
        | Frame::Continuation { .. }
        | Frame::Unknown { .. } => return,
    };
    assert_eq!(out.to_vec(), normalised(wire, defined), "{frame:?}");
}

/// A block written by us reads back whole, its end marked once.
fn field_block(block: &[u8]) {
    let stream = StreamId::new(1).unwrap();
    let mut out = BytesMut::new();
    write_field_block(stream, block, false, MaxFrameSize::MIN, &mut out);
    let mut decoder = FrameDecoder::new();
    let mut read = Vec::new();
    let mut ended = false;
    while let Some(frame) = decoder.decode(&mut out).unwrap() {
        assert!(!ended, "a frame after END_HEADERS");
        match frame {
            Frame::Headers {
                fragment,
                end_headers,
                ..
            } if read.is_empty() => {
                read.extend_from_slice(&fragment);
                ended = end_headers;
            }
            Frame::Continuation {
                fragment,
                end_headers,
                ..
            } => {
                read.extend_from_slice(&fragment);
                ended = end_headers;
            }
            other => panic!("not a part of a field block: {other:?}"),
        }
    }
    assert!(ended && out.is_empty() && read == block);
}

/// Octets 0 and 1 seed the piece sizes; the rest is a server's stream.
pub fn h2_frames(data: &[u8]) {
    let Some((&[a, b], wire)) = data.split_first_chunk() else {
        return;
    };
    check("h2_frames", data.len(), BUDGET, || {
        let whole = events(std::iter::once(wire));
        assert_eq!(events(pieces(wire, u16::from_be_bytes([a, b]))), whole);
        let mut start = 0;
        for (event, end) in &whole {
            if let Ok(frame) = event {
                written_again(&wire[start..*end], frame);
            }
            start = *end;
        }
        field_block(wire);
        0
    });
}

/// Seeds: every frame type and the errors.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    const STREAMS: [&str; 7] = [
        "000000 04 00 00000000 000006 04 00 00000000 000300000064 000000 04 01 00000000",
        "000007 01 2c 00000001 000000000010 82 000001 09 04 00000001 84",
        "000006 00 08 00000001 0161626364 00 000000 00 01 00000001",
        "000005 02 00 00000003 0000000010 000004 02 00 00000003 00000000 000004 03 00 00000001 00000008",
        "000004 08 00 00000000 00010000 000004 08 00 00000001 00000000 000008 06 00 00000000 0102030405060708",
        "000003 42 ff 80000001 616263 00000a 07 00 00000000 00000001 0000000b 6869",
        "000004 05 04 00000001 00000002",
    ];
    STREAMS
        .iter()
        .zip(0_u8..)
        .map(|(text, i)| {
            let digits: Vec<u8> = text.bytes().filter(|b| *b != b' ').collect();
            let mut out = vec![0, i];
            out.extend(digits.chunks(2).map(|pair| {
                let pair = std::str::from_utf8(pair).unwrap();
                u8::from_str_radix(pair, 16).unwrap()
            }));
            ("h2_frames", out)
        })
        .collect()
}
