//! D1, the codec's part: each limit of plan section 7.8 for HTTP/1.1 from
//! both sides, and the memory a peer can make us use.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use bytes::BytesMut;
use fsfast_http_proto::Method;
use fsfast_http_proto::h1::{
    BodyDecoder, BodyKind, DecodeError, Decoded, Limit, ResponseParser, limits,
};
use fsfast_testkit::alloc::{installed, measure};

fsfast_testkit::install_measuring_allocator!();

/// Parse a head given in pieces of `step` octets.
fn head(wire: &[u8], step: usize) -> Result<bool, DecodeError> {
    let mut parser = ResponseParser::new(&Method::GET);
    let mut buf = BytesMut::new();
    for piece in wire.chunks(step) {
        buf.extend_from_slice(piece);
        if parser.parse(&mut buf)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Decode a chunked body given in pieces of `step` octets; true at its end.
fn body(wire: &[u8], step: usize) -> Result<bool, DecodeError> {
    let mut decoder = BodyDecoder::new(BodyKind::Chunked);
    let mut buf = BytesMut::new();
    for piece in wire.chunks(step) {
        buf.extend_from_slice(piece);
        loop {
            match decoder.decode(&mut buf)? {
                Decoded::Data(_) => {}
                Decoded::More => break,
                Decoded::End => return Ok(true),
            }
        }
    }
    Ok(false)
}

fn both(
    run: fn(&[u8], usize) -> Result<bool, DecodeError>,
    largest: &[u8],
    over: &[u8],
    limit: Limit,
    message: &str,
) {
    for step in [1, 4096, usize::MAX] {
        assert_eq!(
            run(largest, step),
            Ok(true),
            "{message}: the largest, step {step}"
        );
        assert_eq!(
            run(over, step),
            Err(DecodeError::Limit(limit)),
            "{message}: one more, step {step}"
        );
    }
    assert_eq!(DecodeError::Limit(limit).to_string(), message);
}

// plan: D1
// spec: RFC9110:17.5:2 RFC9110:17.5:4
// spec: RFC9110:5.4:1
// Plan 7.8: a head of 417,792 octets passes and one octet more does not.
#[test]
fn d1_the_head_has_at_most_417_792_octets() {
    assert_eq!(limits::MAX_HEAD, 417_792);
    let of = |n: usize| {
        let start = "HTTP/1.1 200 OK\r\nx: ";
        format!("{start}{}\r\n\r\n", "v".repeat(n - start.len() - 4)).into_bytes()
    };
    both(
        head,
        &of(limits::MAX_HEAD),
        &of(limits::MAX_HEAD + 1),
        Limit::HeadSize,
        "response head above 417792 octets (limit)",
    );
    // A line that never ends is refused at the limit, not later.
    let endless = [
        b"HTTP/1.1 200 OK\r\nx: ".as_slice(),
        &vec![b'v'; limits::MAX_HEAD],
    ]
    .concat();
    assert_eq!(head(&endless, 1), Err(DecodeError::Limit(Limit::HeadSize)));
    let endless = [b"HTTP/1.1 200 ".as_slice(), &vec![b'v'; limits::MAX_HEAD]].concat();
    assert_eq!(
        head(&endless, 4096),
        Err(DecodeError::Limit(Limit::HeadSize))
    );
}

// plan: D1
// spec: RFC9110:5.4:1 RFC9110:5.4:3
// Plan 7.8: 100 field lines, and RFC9110 5.4 wants such limits to be ours.
#[test]
fn d1_a_head_has_at_most_100_field_lines() {
    let of = |n: usize| format!("HTTP/1.1 200 OK\r\n{}\r\n", "x: 1\r\n".repeat(n)).into_bytes();
    both(
        head,
        &of(100),
        &of(101),
        Limit::FieldLines,
        "more than 100 field lines in a response head (limit)",
    );
}

/// `n` octets of extensions after the ";" of each size line, over all chunks,
/// the last chunk's included.
fn extensions(n: usize, chunks: usize) -> Vec<u8> {
    let each = n / chunks;
    let mut wire = Vec::new();
    for i in 0..chunks {
        let len = if i == 0 {
            n - each * (chunks - 1)
        } else {
            each
        };
        let size = if i + 1 == chunks { "0" } else { "1" };
        wire.extend_from_slice(format!("{size};{}\r\n", "e".repeat(len)).as_bytes());
        if size == "1" {
            wire.extend_from_slice(b"x\r\n");
        }
    }
    wire.extend_from_slice(b"\r\n");
    wire
}

// plan: D1
// spec: none
// Plan 7.8, as today's client (hyper 1.13.1) counts: the octets after the
// first ";" of a size line, 16,383 per body however many chunks share them.
#[test]
fn d1_chunk_extensions_have_at_most_16383_octets_per_body() {
    for chunks in [1, 7] {
        both(
            body,
            &extensions(16_383, chunks),
            &extensions(16_384, chunks),
            Limit::ChunkExtensions,
            "more than 16383 octets of chunk extensions (limit)",
        );
    }
    // The ";" is not counted: 9,000 chunks with ";a" have 9,000 octets.
    let many = format!("{}0\r\n\r\n", "1;a\r\nx\r\n".repeat(9000));
    assert_eq!(body(many.as_bytes(), 4096), Ok(true));
}

// plan: D1
// spec: none
// The SP and HTAB after a chunk size, before ";" or CR, are not extensions.
// Today's client skips any number of them; we skip 16,384 on each size line,
// which holds no memory but must end somewhere.
#[test]
fn d1_padding_after_a_chunk_size_has_at_most_16_kib_per_line() {
    let line = |n: usize| format!("0{}\r\n\r\n", " ".repeat(n)).into_bytes();
    both(
        body,
        &line(16_384),
        &line(16_385),
        Limit::ChunkPadding,
        "more than 16384 octets of padding after a chunk size (limit)",
    );
    let many = format!("1{}\r\nx\r\n", "\t".repeat(16_000)).repeat(3) + "0\r\n\r\n";
    assert_eq!(body(many.as_bytes(), 4096), Ok(true));
}

// plan: D1
// spec: RFC9110:17.5:4
// Plan 7.8: 16 hex digits of a chunk size.
#[test]
fn d1_a_chunk_size_has_at_most_16_digits() {
    let of = |n: usize| format!("{}\r\n\r\n", "0".repeat(n)).into_bytes();
    both(
        body,
        &of(16),
        &of(17),
        Limit::ChunkSizeDigits,
        "chunk size of more than 16 hex digits (limit)",
    );
}

// plan: D1
// spec: RFC9110:17.5:4
// Plan 7.8 and A7: a trailer section of 16,383 octets with its final empty
// line passes, 16,384 does not; and at most 100 lines.
#[test]
fn d1_trailers_are_limited() {
    let of = |n: usize| {
        // `x: ` and the two line ends are 7 octets.
        format!("0\r\nx: {}\r\n\r\n", "v".repeat(n - 7)).into_bytes()
    };
    both(
        body,
        &of(16_383),
        &of(16_384),
        Limit::TrailerSize,
        "trailer section above 16383 octets (limit)",
    );
    let lines = |n: usize| format!("0\r\n{}\r\n", "x: 1\r\n".repeat(n)).into_bytes();
    both(
        body,
        &lines(100),
        &lines(101),
        Limit::TrailerLines,
        "more than 100 trailer lines (limit)",
    );
}

// plan: D1
// spec: none
// Plan D1: a server that never ends a line, or never stops sending interim
// responses, trailers or extensions, makes us hold no more than the limits.
#[test]
fn d1_memory_stays_within_the_limits() {
    assert!(installed());
    // Octets arrive 4 KiB at a time from a long source; the peak counts the
    // buffer and everything the codec keeps.
    fn pour(start: &[u8], repeat: &[u8], head_first: bool) -> usize {
        let piece = repeat.repeat(4096 / repeat.len() + 1);
        let (refused, peak) = measure(|| {
            let mut parser = ResponseParser::new(&Method::GET);
            let mut decoder = BodyDecoder::new(BodyKind::Chunked);
            let mut buf = BytesMut::new();
            buf.extend_from_slice(start);
            for _ in 0..4096 {
                buf.extend_from_slice(&piece);
                let result = if head_first {
                    parser.parse(&mut buf).map(|_| ())
                } else {
                    loop {
                        match decoder.decode(&mut buf) {
                            Ok(Decoded::Data(_)) => {}
                            Ok(_) => break Ok(()),
                            Err(e) => break Err(e),
                        }
                    }
                };
                if result.is_err() {
                    return true;
                }
            }
            false
        });
        assert!(refused, "16 MiB of {repeat:?} were taken");
        peak
    }
    // Twice the head limit (the buffer doubles) plus the lines' own records.
    let bound = 4 * limits::MAX_HEAD;
    for (start, repeat) in [
        (&b"HTTP/1.1 200 OK\r\nx: "[..], &b"v"[..]),
        (b"HTTP/1.1 200 ", b"v"),
        (b"HTTP/1.1 200 OK\r\nx: 1\r\n", b" v\r\n"),
        (b"HTTP/1.1 200 OK\r\n", b"x: 1\r\n"),
        (b"", b"\r\n"),
        (b"", b"HTTP/1.1 100 Continue\r\n\r\n"),
    ] {
        let peak = pour(start, repeat, true);
        assert!(peak < bound, "{repeat:?}: {peak} octets");
    }
    for (start, repeat) in [
        (&b"0;"[..], &b"e"[..]),
        (b"", b"1;eeee\r\nx\r\n"),
        (b"0\r\nx: ", b"v"),
        (b"0\r\n", b"x: 1\r\n"),
        (b"0\r\nx: 1\r\n", b" v\r\n"),
        (b"", b"0"),
    ] {
        let peak = pour(start, repeat, false);
        assert!(peak < 128 * 1024, "{repeat:?}: {peak} octets");
    }
}

#[path = "bounds/hpack.rs"]
mod hpack;

#[path = "bounds/h2.rs"]
mod h2;
