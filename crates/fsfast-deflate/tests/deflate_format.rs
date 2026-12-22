//! The encoder's output examined as bytes: which block type it chooses,
//! what incompressible input costs, where a flush ends, and what the
//! limits it sets itself are.
// Helpers outside `#[test]` functions panic on purpose too (clippy.toml
// exempts only the test functions themselves).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use common::{BitWriter, Rng, flate2_inflate, sample};
use fsfast_deflate::{Deflater, Error, Flush, Level, deflate, inflate};

fn levels() -> impl Iterator<Item = Level> {
    (1..=9).map(|n| Level::new(n).unwrap())
}

/// Walks a stream that consists of stored blocks only and returns the
/// LEN of each; panics if a block is not stored or NLEN is wrong.
fn stored_blocks(mut stream: &[u8]) -> Vec<usize> {
    let mut lens = Vec::new();
    loop {
        let header = stream[0];
        assert_eq!(header & 0b110, 0, "not a stored block");
        assert_eq!(header >> 3, 0, "padding bits are zero");
        let len = u16::from_le_bytes([stream[1], stream[2]]);
        let nlen = u16::from_le_bytes([stream[3], stream[4]]);
        assert_eq!(len, !nlen);
        lens.push(usize::from(len));
        stream = &stream[5 + usize::from(len)..];
        if header & 1 == 1 {
            assert!(stream.is_empty(), "the final block is the last");
            return lens;
        }
    }
}

// spec: RFC1951:1.1:1 RFC1951:2:2 RFC1951:3.2.4:2 RFC1951:3.2.4:3 RFC1951:3.2.4:4 RFC1951:3.2.3:6
// RFC 1951, 1.1: "the worst case expansion is 5 bytes per 32K-byte block".
// Random bytes do not compress, and fixed codes alone would grow them by
// an eighth; the encoder writes stored blocks instead, each of at least
// 32 506 and at most 65 535 bytes with LEN, NLEN and the data unchanged.
#[test]
fn incompressible_input_costs_five_bytes_per_block() {
    let input = Rng(42).bytes(1 << 20);
    for level in levels() {
        let out = deflate(&input, level);
        let blocks = stored_blocks(&out);
        assert_eq!(blocks.iter().sum::<usize>(), input.len());
        assert_eq!(out.len(), input.len() + 5 * blocks.len());
        let (last, full) = blocks.split_last().unwrap();
        assert!(
            full.iter().all(|&len| (32_506..=65_535).contains(&len)),
            "{full:?}"
        );
        assert!(*last <= 65_535);
        // The bound a caller can rely on.
        assert!(out.len() <= input.len() + 5 * (input.len() / 32_506 + 1));
        assert!(flate2_inflate(&out).unwrap() == input);
    }
    // The same when the input arrives in small writes.
    let mut deflater = Deflater::new(Level::DEFAULT);
    let mut out = Vec::new();
    for piece in input.chunks(1000) {
        deflater.deflate(piece, &mut out, Flush::None).unwrap();
    }
    deflater.deflate(&[], &mut out, Flush::Finish).unwrap();
    assert!(out.len() <= input.len() + 5 * (input.len() / 32_506 + 1));
    assert!(flate2_inflate(&out).unwrap() == input);
}

// spec: RFC1951:3.2.3:7 RFC1951:3.2.6:1 RFC1951:3.2.6:2 RFC1951:3.2.6:4 RFC1951:3.1.1:1 RFC1951:3.1.1:2 RFC1951:3.1.1:3 RFC1951:3.2.3:5
// RFC 1951, 3.2.6: short input is smallest with the fixed codes. Our
// bytes are the bytes zlib 1.3 writes (Python: zlib.compress(x)[2:-4]):
// 4b 04 00 for "a", 03 00 for no input: bit order, the fixed code of a
// literal, the end-of-block code and BFINAL all agree.
#[test]
fn short_input_is_a_fixed_block_with_zlibs_bytes() {
    for level in levels() {
        assert_eq!(deflate(b"a", level), [0x4b, 0x04, 0x00]);
        assert_eq!(deflate(b"", level), [0x03, 0x00]);
    }
}

// spec: RFC1951:3.2.3:8 RFC1951:3.2.7:1 RFC1951:3.2.7:9 RFC1951:3.2.7:10 RFC1951:3.2.7:11
// RFC 1951, 3.2.7: text is smallest with codes made for it: the first
// block is of type 10 with HLIT, HDIST and HCLEN in range, and beats the
// fixed-code size by a wide margin.
#[test]
fn text_is_a_dynamic_block() {
    let input = sample(1, 30_000, 5);
    for level in levels() {
        let out = deflate(&input, level);
        assert_eq!(out[0] & 0b111, 0b101, "BFINAL with BTYPE 10");
        let bits = u32::from_le_bytes([out[0], out[1], out[2], 0]);
        let hlit = 257 + ((bits >> 3) & 31);
        let hdist = 1 + ((bits >> 8) & 31);
        let hclen = 4 + ((bits >> 13) & 15);
        assert!((257..=286).contains(&hlit));
        assert!((1..=30).contains(&hdist));
        assert!((4..=19).contains(&hclen));
        assert!(out.len() < input.len() / 2, "{} bytes", out.len());
        assert!(flate2_inflate(&out).unwrap() == input);
    }
}

// spec: RFC1951:3.3:1 RFC1951:2:4 RFC1951:4:1
// RFC 1951, 3.3: "A compressor may limit further the ranges of values".
// Ours uses distances up to 32 505 (the window less the lookahead, like
// zlib), found through the hash chains of section 4: a repeat of 300
// random bytes that far back becomes references, one byte further it is
// literals again.
#[test]
fn the_farthest_distance_used_is_32505() {
    let size = |distance: usize| {
        let mut rng = Rng(7);
        let repeat = rng.bytes(300);
        let mut input = repeat.clone();
        input.extend(rng.bytes(distance - 300));
        input.extend_from_slice(&repeat);
        let out = deflate(&input, Level::BEST);
        assert!(inflate(&out, usize::MAX).unwrap().0 == input);
        (input.len(), out.len())
    };
    let (n, with_match) = size(32_505);
    assert!(with_match < n - 200, "{with_match} of {n}");
    let (n, without) = size(32_506);
    assert!(without > n, "{without} of {n}");
}

// spec: RFC1951:2:5 RFC1951:3.3:4 RFC1951:3.2.5:2
// RFC 1951, 2 and 3.3: the format "does not limit the size of a block"
// and a decompressor "must accept blocks of arbitrary size": one fixed
// block of 4000 references of length 258, a megabyte of output.
#[test]
fn one_block_of_a_megabyte() {
    let mut w = BitWriter::new();
    w.header(true, 1).fixed(u32::from(b'm'));
    for _ in 0..4000 {
        w.fixed(285).fixed_dist(0);
    }
    w.fixed(256);
    assert!(inflate(&w.finish(), usize::MAX).unwrap().0 == vec![b'm'; 1 + 4000 * 258]);
}

// spec: RFC4253:6.2:13 RFC4253:6.2:14
// RFC 4253, 6.2: a flush ends the current block, outputs all data and
// adds an empty block. Ours adds the empty stored block: after any input
// the output ends, on a byte boundary, with 00 00 FF FF, and a flush with
// no input writes exactly the five bytes of that block.
#[test]
fn sync_flush_ends_with_an_empty_stored_block() {
    for level in levels() {
        let mut deflater = Deflater::new(level);
        let mut out = Vec::new();
        deflater.deflate(b"abc", &mut out, Flush::Sync).unwrap();
        assert!(out.ends_with(&[0x00, 0x00, 0xff, 0xff]));
        let first = out.len();
        deflater.deflate(b"", &mut out, Flush::Sync).unwrap();
        assert_eq!(out[first..], [0x00, 0x00, 0x00, 0xff, 0xff]);
        // The stream goes on and can still be finished.
        deflater.deflate(b"abc", &mut out, Flush::Finish).unwrap();
        assert_eq!(flate2_inflate(&out).unwrap(), b"abcabc");
    }
}

// spec: RFC1951:2:3 RFC1951:3.2.3:11
// RFC 1951, 2: a reference may point into a previous block. The window
// survives a flush: the second copy of a text costs a fraction of the
// first.
#[test]
fn the_window_is_kept_across_a_flush() {
    let text = sample(1, 20_000, 9);
    let mut deflater = Deflater::new(Level::DEFAULT);
    let mut first = Vec::new();
    deflater.deflate(&text, &mut first, Flush::Sync).unwrap();
    let mut second = Vec::new();
    deflater.deflate(&text, &mut second, Flush::Sync).unwrap();
    assert!(
        second.len() * 20 < first.len(),
        "{} then {}",
        first.len(),
        second.len()
    );
    let stream = [first, second, deflate(b"", Level::DEFAULT)].concat();
    assert!(flate2_inflate(&stream).unwrap() == [&text[..], &text[..]].concat());
}

// spec: none
// Our contract (documented on Deflater::deflate): after Flush::Finish the
// stream is complete; a write is an error and adds no bytes, a repeated
// finish is harmless.
#[test]
fn nothing_is_written_after_finish() {
    let mut deflater = Deflater::new(Level::DEFAULT);
    let mut out = Vec::new();
    deflater.deflate(b"abc", &mut out, Flush::Finish).unwrap();
    assert!(deflater.is_finished());
    let len = out.len();
    assert_eq!(
        deflater.deflate(b"more", &mut out, Flush::None),
        Err(Error::Finished)
    );
    assert_eq!(
        deflater.deflate(b"", &mut out, Flush::Sync),
        Err(Error::Finished)
    );
    assert_eq!(deflater.deflate(b"", &mut out, Flush::Finish), Ok(()));
    assert_eq!(out.len(), len);
    deflater.reset();
    let mut again = Vec::new();
    deflater.deflate(b"abc", &mut again, Flush::Finish).unwrap();
    assert_eq!(again, out);
}

// spec: none
// A quality bar rather than a requirement: at the default level our
// output is within 3 % of zlib-compatible miniz_oxide's on text, on mixed
// data and on a small alphabet (measured: see docs/BENCHMARKS.md).
#[test]
fn compression_ratio_is_close_to_flate2() {
    for kind in [1u8, 3, 4] {
        let input = sample(kind, 400_000, 21);
        let ours = deflate(&input, Level::DEFAULT).len();
        let theirs = common::flate2_deflate(&input, 6).len();
        assert!(
            ours as f64 <= theirs as f64 * 1.03,
            "kind {kind}: {ours} against {theirs}"
        );
    }
}
