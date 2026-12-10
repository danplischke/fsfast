//! SMB2 header (sync/async), Direct TCP framing, compound splitting and the
//! `RawMessage` classification helpers.

use bytes::BytesMut;

use super::{any_bytes, any_slice};
use crate::compound::split_compound;
use crate::framing::{FrameDecoder, MAX_TRANSPORT_FRAME_LEN, transport_header};
use crate::header::{HEADER_LEN, Header, HeaderFlags};
use crate::msg::{BreakMessage, RawMessage};

/// `Header::decode` never panics on any input up to 68 bytes (covers every
/// truncation point and both the sync and the async layout); a decoded
/// header's layout always agrees with its `ASYNC_COMMAND` flag.
#[kani::proof]
fn header_decode() {
    let buf = any_slice::<{ HEADER_LEN + 4 }>();
    match Header::decode(&buf) {
        Ok(h) => {
            assert!(buf.len() >= HEADER_LEN);
            assert_eq!(h.is_async(), h.flags.contains(HeaderFlags::ASYNC_COMMAND));
            kani::cover!(h.is_async());
            kani::cover!(!h.is_async());
        }
        Err(_) => {
            kani::cover!(buf.len() == HEADER_LEN);
        }
    }
}

/// The header encoding is canonical: every 64 bytes that decode re-encode
/// to exactly the same bytes (no field is dropped or normalised).
#[kani::proof]
fn header_encode_decode_canonical() {
    let buf: [u8; HEADER_LEN] = kani::any();
    if let Ok(h) = Header::decode(&buf) {
        assert_eq!(h.to_bytes(), buf);
        kani::cover!(h.is_async());
        kani::cover!(!h.is_async());
    }
}

/// `decode(encode(h)) == h` for every header, once the `ASYNC_COMMAND` flag
/// is normalised the way `encode` writes it (`wire_flags`).
#[kani::proof]
fn header_roundtrip() {
    let h = any_header();
    let back = Header::decode(&h.to_bytes()).expect("encoded header decodes");
    assert_eq!(
        back,
        Header {
            flags: h.wire_flags(),
            ..h
        }
    );
    kani::cover!(back.is_async());
}

pub(super) fn any_header() -> Header {
    use crate::header::{Command, HeaderId};
    use crate::status::NtStatus;
    let id = if kani::any() {
        HeaderId::Async {
            async_id: kani::any(),
        }
    } else {
        HeaderId::Sync {
            process_id: kani::any(),
            tree_id: kani::any(),
        }
    };
    Header {
        credit_charge: kani::any(),
        status: NtStatus(kani::any()),
        command: Command(kani::any()),
        credits: kani::any(),
        flags: HeaderFlags::from_bits_retain(kani::any()),
        next_command: kani::any(),
        message_id: kani::any(),
        id,
        session_id: kani::any(),
        signature: kani::any(),
    }
}

/// The 24-bit length written by `transport_header` is the one the frame
/// decoder parses back, for every length up to the 16 MiB maximum, and
/// `bytes_needed` reports exactly the missing payload.
#[kani::proof]
fn transport_header_roundtrip() {
    let len: usize = kani::any_where(|l: &usize| *l <= MAX_TRANSPORT_FRAME_LEN);
    let hdr = transport_header(len).expect("in range");
    let mut buf = BytesMut::from(&hdr[..]);
    let mut d = FrameDecoder::new();
    assert_eq!(d.bytes_needed(&buf), len);
    let r = d.decode(&mut buf).expect("valid header");
    if len == 0 {
        assert_eq!(r.map(|f| f.len()), Some(0));
    } else {
        assert!(r.is_none());
        assert_eq!(d.bytes_needed(&buf), len);
    }
    kani::cover!(len == MAX_TRANSPORT_FRAME_LEN);
    let too_big: usize = kani::any_where(|l: &usize| *l > MAX_TRANSPORT_FRAME_LEN);
    assert!(transport_header(too_big).is_err());
}

/// `FrameDecoder::decode` on an arbitrary byte stream (two calls, so the
/// "header parsed, payload pending" state is exercised) never panics, skips
/// keepalives, consumes exactly header + frame, and never yields a frame
/// longer than the configured maximum.
///
/// The input is bounded to 6 bytes and the configured maximum to 2 (CBMC
/// memory: `BytesMut::split_to` promotes the buffer to its shared,
/// reference-counted representation, which is expensive to model; 8 bytes
/// with a maximum of 4 passed 6.5 GB). 6 bytes still hold a 4-byte header
/// followed by a complete 2-byte frame, and the second iteration then
/// sees an empty buffer. The
/// configured maximum is bounded here: with the default 16 MiB
/// limit a 4-byte header makes `decode` `reserve` up to 16 MiB for the
/// pending payload, which exhausts CBMC's memory. That reservation is
/// bounded by `max_frame_len` (checked just before it), which is the
/// documented allocation bound for this decoder; see
/// `transport_header_roundtrip` for the full 24-bit length range.
#[kani::proof]
#[kani::unwind(5)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
#[kani::stub(
    <bytes::BytesMut as std::ops::Drop>::drop,
    crate::kani_proofs::bytes_mut_drop_model
)]
fn frame_decoder_decode() {
    // Concrete length 6 (symbolic contents): with a symbolic length up to 6
    // the `BytesMut` model passed 6.5 GB. Inputs shorter than the 4-byte
    // header are `frame_decoder_short`; the length field still makes the
    // announced frame shorter than, equal to or longer than the data.
    let input: [u8; 6] = kani::any();
    let max: usize = kani::any_where(|m: &usize| *m <= 2);
    let mut d = FrameDecoder::with_max_frame_len(max);
    let mut buf = BytesMut::from(&input[..]);
    for _ in 0..2 {
        let before = buf.len();
        let _ = d.bytes_needed(&buf);
        match d.decode(&mut buf) {
            Ok(Some(frame)) => {
                assert!(frame.len() <= max.min(MAX_TRANSPORT_FRAME_LEN));
                assert!(frame.len() + buf.len() <= before);
                kani::cover!(!frame.is_empty());
            }
            Ok(None) => {
                assert!(buf.len() <= before);
            }
            Err(_) => break,
        }
    }
}

/// `FrameDecoder::decode` on fewer than 4 bytes (no complete transport
/// header): never panics, consumes nothing and asks for more data.
#[kani::proof]
#[kani::unwind(5)]
#[kani::stub(
    <bytes::BytesMut as std::ops::Drop>::drop,
    crate::kani_proofs::bytes_mut_drop_model
)]
fn frame_decoder_short() {
    let input = any_slice::<3>();
    let mut d = FrameDecoder::new();
    let mut buf = BytesMut::from(input);
    let r = d.decode(&mut buf);
    assert!(matches!(r, Ok(None)));
    assert_eq!(buf.len(), input.len());
    kani::cover!(input.len() == 3);
}

/// Compound splitting (`NextCommand` chain) never panics, always makes
/// progress (every member is at least one header long), terminates within
/// `len / 64 + 1` steps, and every member is a sub-slice of the frame.
///
/// Bound: a 68-byte frame, which holds one full member plus the start of a
/// second, so the step after the first member is proven: an out-of-range
/// `NextCommand`, or a truncated second header. (72 bytes passed 6.5 GB.) Decoding a header at the
/// symbolic offset `NextCommand` is translation-invariant: `next` decodes
/// `frame[pos..]` and checks `NextCommand` against `rest.len()`. With a
/// 128-byte frame and two full members, CBMC passed 6.5 GB.
#[kani::proof]
#[kani::unwind(5)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
fn compound_split() {
    const N: usize = HEADER_LEN + 4;
    let frame = any_bytes::<N>();
    let len = frame.len();
    let mut it = split_compound(frame);
    let mut n = 0usize;
    let mut total = 0usize;
    let mut oks = 0usize;
    for _ in 0..3 {
        match it.next() {
            None => break,
            Some(Ok(m)) => {
                assert!(m.bytes().len() >= HEADER_LEN);
                total += m.bytes().len();
                assert!(total <= len);
                oks += 1;
            }
            Some(Err(_)) => {}
        }
        n += 1;
    }
    assert!(it.next().is_none());
    assert!(n <= len / HEADER_LEN + 1);
    kani::cover!(oks == 1 && n == 2);
}

/// `RawMessage::parse`, `body` and `is_error_response` (the status /
/// StructureSize classification every response goes through) never panic
/// on any message up to 68 bytes. (`decode_error` is `ErrorResponse::
/// decode_body`, proven in `messages::error_response`.)
#[kani::proof]
#[kani::unwind(5)]
fn raw_message_classify() {
    let bytes = any_bytes::<{ HEADER_LEN + 4 }>();
    if let Ok(raw) = RawMessage::parse(bytes) {
        assert!(raw.body().len() + HEADER_LEN == raw.bytes().len());
        let err = raw.is_error_response();
        kani::cover!(err);
        kani::cover!(!err);
    }
}

/// `BreakMessage::decode` (oplock/lease break classification by
/// StructureSize and MessageId) never panics.
#[kani::proof]
#[kani::unwind(5)]
fn break_message_decode() {
    let bytes = any_bytes::<{ HEADER_LEN + 44 }>();
    if let Ok(raw) = RawMessage::parse(bytes) {
        let r = BreakMessage::decode(&raw);
        kani::cover!(matches!(r, Ok(BreakMessage::LeaseNotification(_))));
        kani::cover!(matches!(r, Ok(BreakMessage::OplockNotification(_))));
    }
}
