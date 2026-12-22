//! The fast paths of the decoder and the encoder at their edges: where
//! the decoder's fast loop hands over to the careful one, references of
//! every small distance (which the fast loop writes in chunks), references
//! into the output of earlier calls across the wrap of the window, and
//! the encoder's level 1 and matches of three bytes.
// Helpers outside `#[test]` functions panic on purpose too (clippy.toml
// exempts only the test functions themselves).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use common::{BitWriter, Rng, flate2_deflate, flate2_inflate, sample};
use fsfast_deflate::{
    Adler32, Deflater, Flush, Inflater, Level, Status, adler32, deflate, inflate,
};

/// Streams whose decoding spends its time in the fast loop: text and a
/// mix with long references, from both encoders, with dynamic and (level
/// 1 of ours on short input) fixed codes.
fn streams() -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut all = Vec::new();
    for (kind, n) in [(1u8, 6000usize), (3, 9000), (2, 5000), (4, 4000)] {
        let input = sample(kind, n, 77);
        all.push((flate2_deflate(&input, 6), input.clone()));
        all.push((deflate(&input, Level::DEFAULT), input.clone()));
        all.push((deflate(&input[..700], Level::FAST), input[..700].to_vec()));
    }
    all
}

// spec: RFC1951:3.3:3 RFC1951:3.3:4
// RFC 1951, 3.3: a decompressor reads a compliant data set however it is
// cut. The fast loop needs 16 bytes of input ahead and leaves the rest to
// the careful loop: for every number of bytes 0..=300 that the first call
// is short of the whole stream, the two calls together give the data, the
// first call consumes all it was given, and bytes after the end of the
// stream are not consumed (the fast loop reads ahead and gives back).
#[test]
fn hand_over_at_every_remaining_input() {
    for (stream, expected) in streams() {
        for short in 0..=300.min(stream.len()) {
            let (first, second) = stream.split_at(stream.len() - short);
            let mut inflater = Inflater::new();
            let mut out = Vec::new();
            let (used, status) = inflater.inflate(first, &mut out, usize::MAX).unwrap();
            if short == 0 {
                assert_eq!((used, status), (first.len(), Status::Done));
            } else {
                assert_eq!((used, status), (first.len(), Status::NeedInput), "{short}");
                // What follows the stream stays with the caller.
                let mut rest = second.to_vec();
                rest.extend_from_slice(&[0xff; 40]);
                let (used, status) = inflater.inflate(&rest, &mut out, usize::MAX).unwrap();
                assert_eq!((used, status), (second.len(), Status::Done), "{short}");
            }
            assert!(out == expected, "{short} bytes short");
        }
        // In one call with bytes behind the stream.
        let mut long = stream.clone();
        long.extend_from_slice(&[0xff; 40]);
        let (out, used) = inflate(&long, usize::MAX).unwrap();
        assert_eq!(used, stream.len());
        assert!(out == expected);
    }
}

// spec: RFC1950:1.1:1
// RFC 1950, 1.1: "an a priori bounded amount of intermediate storage".
// The fast loop needs 288 bytes of room and leaves the rest to the
// careful loop: for every limit that is 0..=300 bytes short of the whole
// output, the first call stops with exactly that much and OutputFull, and
// the next call delivers the rest; with the exact size it is Done.
#[test]
fn hand_over_at_every_remaining_output() {
    for (stream, expected) in streams() {
        for short in 0..=300.min(expected.len()) {
            let limit = expected.len() - short;
            let mut inflater = Inflater::new();
            let mut out = Vec::new();
            let (used, status) = inflater.inflate(&stream, &mut out, limit).unwrap();
            assert_eq!(out.len(), limit, "{short}");
            assert!(out == expected[..limit]);
            if short == 0 {
                assert_eq!((used, status), (stream.len(), Status::Done));
                continue;
            }
            assert_eq!(status, Status::OutputFull, "{short}");
            // The rest into a different buffer: the earlier output is
            // only in the decoder's window.
            let mut rest = Vec::new();
            let (more, status) = inflater
                .inflate(&stream[used..], &mut rest, usize::MAX)
                .unwrap();
            assert_eq!((used + more, status), (stream.len(), Status::Done));
            assert!(rest == expected[limit..], "{short} bytes short");
        }
    }
}

/// Symbol, number of extra bits and their value of a length (3.2.5).
fn length_symbol(len: usize) -> (u32, u32, u32) {
    const BASE: [usize; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const EXTRA: [u32; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    let i = BASE.iter().rposition(|&b| b <= len).unwrap();
    (257 + i as u32, EXTRA[i], (len - BASE[i]) as u32)
}

/// Symbol, number of extra bits and their value of a distance.
fn distance_symbol(dist: usize) -> (u32, u32, u32) {
    const BASE: [usize; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    let i = BASE.iter().rposition(|&b| b <= dist).unwrap();
    let extra = (i as u32 / 2).saturating_sub(1);
    (i as u32, extra, (dist - BASE[i]) as u32)
}

/// A reference in the fixed codes, and what it does to `expected`.
fn reference(w: &mut BitWriter, expected: &mut Vec<u8>, len: usize, dist: usize) {
    let (symbol, extra, value) = length_symbol(len);
    w.fixed(symbol).bits(value, extra);
    let (symbol, extra, value) = distance_symbol(dist);
    w.fixed_dist(symbol).bits(value, extra);
    for _ in 0..len {
        expected.push(expected[expected.len() - dist]);
    }
}

// spec: RFC1951:3.2.3:14 RFC1951:3.2.3:15 RFC1951:3.2.5:2
// RFC 1951, 3.2.3: "the referenced string may overlap the current
// position", byte by byte. The fast loop copies in chunks of 16 and 8
// bytes and writes a period of fewer than 8 bytes from a pattern: every
// distance 1..=40 with every length 3..=70 and the longest, 258, against
// the definition (one byte at a time) and against flate2. Each reference
// is followed by 4 literals, so that a chunk that ran past the end of its
// reference would be seen; decoded in one call (the fast loop), with the
// exact output size (the careful loop at the end) and one input byte at a
// time (the careful loop only).
#[test]
fn overlapping_references_of_every_small_distance() {
    let mut lengths: Vec<usize> = (3..=70).collect();
    lengths.push(258);
    for dist in 1..=40usize {
        let mut w = BitWriter::new();
        w.header(true, 1);
        let mut expected = Vec::new();
        let mut rng = Rng(dist as u64);
        // Distinct bytes to refer to.
        for i in 0..40u32 {
            let byte = b'A' + i as u8;
            w.fixed(u32::from(byte));
            expected.push(byte);
        }
        for &len in &lengths {
            reference(&mut w, &mut expected, len, dist);
            for _ in 0..4 {
                let byte = (rng.next() >> 40) as u8;
                w.fixed(u32::from(byte));
                expected.push(byte);
            }
        }
        w.fixed(256);
        let stream = w.finish();
        assert!(flate2_inflate(&stream).unwrap() == expected, "the test");
        assert!(
            inflate(&stream, usize::MAX).unwrap().0 == expected,
            "{dist}"
        );
        assert!(inflate(&stream, expected.len()).unwrap().0 == expected);
        let mut inflater = Inflater::new();
        let mut out = Vec::new();
        for byte in &stream {
            inflater
                .inflate(std::slice::from_ref(byte), &mut out, usize::MAX)
                .unwrap();
        }
        assert!(inflater.is_done() && out == expected, "{dist} bytewise");
    }
}

// spec: RFC1951:3.2.3:11 RFC1951:2:3 RFC1951:2:4
// RFC 1951, 2: "a pointer ... up to 32K bytes" back, into whatever was
// output before. With the output of every call in a new buffer, all
// earlier output is in the decoder's ring of 32 KiB only, which wraps
// several times in 300 KiB; pieces from 1 byte (careful loop) over 17
// and 100 bytes (the fast loop's short copies from the ring) to 5000.
// References of every length come to lie across the wrap and across the
// border between the ring and the new buffer.
#[test]
fn references_into_earlier_calls_across_the_wrap_of_the_window() {
    let input = sample(3, 300_000, 5);
    let runs = sample(2, 150_000, 6);
    for (data, level) in [(&input, 6), (&input, 1), (&runs, 6)] {
        let stream = flate2_deflate(data, level);
        for piece in [1usize, 2, 7, 16, 17, 31, 100, 1000, 5000] {
            let mut inflater = Inflater::new();
            let mut all = Vec::with_capacity(data.len());
            let mut out = Vec::new();
            for chunk in stream.chunks(piece) {
                out.clear();
                let (used, _) = inflater.inflate(chunk, &mut out, usize::MAX).unwrap();
                assert_eq!(used, chunk.len());
                all.extend_from_slice(&out);
            }
            assert!(inflater.is_done());
            assert!(all == *data, "pieces of {piece}");
        }
        // And with a small limit on the output of a call.
        for limit in [1usize, 15, 16, 17, 300, 4097] {
            let mut inflater = Inflater::new();
            let mut all = Vec::with_capacity(data.len());
            let mut rest = &stream[..];
            loop {
                let mut out = Vec::new();
                let (used, status) = inflater.inflate(rest, &mut out, limit).unwrap();
                assert!(out.len() <= limit);
                rest = &rest[used..];
                all.extend_from_slice(&out);
                if status == Status::Done {
                    break;
                }
                assert_eq!(status, Status::OutputFull);
            }
            assert!(all == *data, "limit {limit}");
        }
    }
}

// spec: RFC1951:3.2.7:2 RFC1951:3.2.7:3 RFC1951:3.2.7:5
// RFC 1951, 3.2.7: the code lengths of a dynamic block are themselves
// Huffman coded, with repeat codes. The decoder reads them three per
// refill while eight bytes of input are ahead and one at a time after
// that: a stream of many small dynamic blocks (a flush every 300 bytes),
// cut at every position of its first 600 bytes, decodes to the same data.
#[test]
fn dynamic_block_headers_cut_anywhere() {
    let input = sample(1, 20_000, 3);
    let mut deflater = Deflater::new(Level::DEFAULT);
    let mut stream = Vec::new();
    for piece in input.chunks(300) {
        deflater.deflate(piece, &mut stream, Flush::Sync).unwrap();
    }
    deflater.deflate(&[], &mut stream, Flush::Finish).unwrap();
    assert!(flate2_inflate(&stream).unwrap() == input);
    for cut in 0..600 {
        let mut inflater = Inflater::new();
        let mut out = Vec::new();
        inflater
            .inflate(&stream[..cut], &mut out, usize::MAX)
            .unwrap();
        let (_, status) = inflater
            .inflate(&stream[cut..], &mut out, usize::MAX)
            .unwrap();
        assert_eq!(status, Status::Done);
        assert!(out == input, "cut at {cut}");
    }
}

/// Little-endian 32-bit numbers that count up in steps of 3: three of
/// every four bytes repeat the number before, and no four bytes do.
fn counters(n: usize) -> Vec<u8> {
    (0..n as u32)
        .flat_map(|i| 0x1234_5678u32.wrapping_add(i * 3).to_le_bytes())
        .collect()
}

// spec: RFC1951:3.2.5:2 RFC1951:4:1
// RFC 1951, 3.2.5 and 4: the shortest reference is 3 bytes, and the
// compressor of section 4 finds them through a hash of 3 bytes. Ours
// finds positions through 4 bytes and has a second, small table for 3:
// without it an array of counters stays at 68 % of its size (measured),
// with it every level is below 40 %, as flate2 is (35 %).
#[test]
fn matches_of_three_bytes_are_found_at_every_level() {
    let input = counters(100_000);
    for level in 1..=9 {
        let out = deflate(&input, Level::new(level).unwrap());
        assert!(flate2_inflate(&out).unwrap() == input);
        assert!(
            out.len() * 100 < input.len() * 40,
            "level {level}: {} of {}",
            out.len(),
            input.len()
        );
    }
}

// spec: none
// Our level 1 steps over data in which it finds no match, by up to 32
// bytes at a time. It must still find what comes after: 200 KiB of
// random bytes cost their size, and the text between and after them
// compresses nearly as it does alone. The allowance of 12 % is for the
// blocks that hold both kinds of data and code them with one set of
// codes (measured: 8 % at level 1, 6 % at level 6 which does not skip,
// 19 % for flate2 at level 1); text that was skipped would cost 100 %.
#[test]
fn level_1_finds_text_after_incompressible_data() {
    let text = sample(1, 60_000, 11);
    let random = Rng(5).bytes(200_000);
    let alone = deflate(&text, Level::FAST).len();
    let input = [&random[..], &text[..], &random[..], &text[..]].concat();
    let out = deflate(&input, Level::FAST);
    assert!(flate2_inflate(&out).unwrap() == input);
    let budget = 2 * random.len() + 2 * alone + 2 * alone * 12 / 100;
    assert!(out.len() <= budget, "{} of {budget}", out.len());
}

// spec: RFC1951:3.2.3:4 RFC1951:3.2.3:10
// RFC 1951, 3.2.3: a block ends where the compressor says; ours ends one
// after 32768 literals and references. Level 1 on data without matches
// produces exactly that many literals per block, so that for inputs
// around a multiple of it a block ends on the last byte, one before and
// one after: every such stream is complete and decodes, written in one
// piece and with a flush in the middle.
#[test]
fn blocks_that_end_at_the_end_of_the_input() {
    let random = Rng(9).bytes(3 * 32_768 + 8);
    for level in [1u8, 2, 6] {
        for n in (32_768 - 4..=32_768 + 4).chain(3 * 32_768 - 4..=3 * 32_768 + 4) {
            let input = &random[..n];
            let out = deflate(input, Level::new(level).unwrap());
            assert!(flate2_inflate(&out).unwrap() == input, "{n}");
            let mut deflater = Deflater::new(Level::new(level).unwrap());
            let mut out = Vec::new();
            deflater
                .deflate(&input[..32_768 - 4], &mut out, Flush::Sync)
                .unwrap();
            deflater
                .deflate(&input[32_768 - 4..], &mut out, Flush::Finish)
                .unwrap();
            assert!(flate2_inflate(&out).unwrap() == input, "{n} flushed");
        }
    }
}

// spec: RFC4253:6.2:13
// RFC 4253, 6.2: the stream continues over the packets, so data of an
// earlier packet can be referred to. The last three bytes of a flushed
// packet cannot be hashed until the next packet brings a fourth byte;
// they are entered then. Each packet repeats the packet before from its
// last three bytes on (a match that starts at exactly those positions),
// and costs a few bytes at every level instead of its 40.
#[test]
fn the_last_bytes_before_a_flush_are_matched_by_the_next_packet() {
    for level in 1..=9 {
        let mut rng = Rng(u64::from(level) + 100);
        let mut deflater = Deflater::new(Level::new(level).unwrap());
        let mut inflater = Inflater::new();
        let mut previous = rng.bytes(40);
        let mut out = Vec::new();
        deflater.deflate(&previous, &mut out, Flush::Sync).unwrap();
        let mut decoded = Vec::new();
        inflater.inflate(&out, &mut decoded, usize::MAX).unwrap();
        for round in 0..20 {
            // The tail of the packet before, then its start again.
            let mut packet = previous[37..].to_vec();
            packet.extend_from_slice(&previous[..37]);
            out.clear();
            deflater.deflate(&packet, &mut out, Flush::Sync).unwrap();
            if round > 0 {
                assert!(out.len() <= 16, "level {level}: {} bytes", out.len());
            }
            decoded.clear();
            inflater.inflate(&out, &mut decoded, usize::MAX).unwrap();
            assert!(decoded == packet);
            previous = packet;
        }
    }
}

// spec: RFC1950:9:6 RFC1950:9:7 RFC1950:8.2:1
// RFC 1950, 9: "s1 = (s1 + buf[n]) % BASE; s2 = (s2 + s1) % BASE;" per
// byte. Ours adds 64 bytes at a time and reduces every 5552 bytes: every
// length 0..=300 and around the multiples of 64 and of 5552, of random
// bytes and of FF bytes (the largest sums before a reduction), gives
// what the definition gives, also when continued from any earlier part.
#[test]
fn adler32_in_blocks_is_the_definition() {
    let reference = |data: &[u8]| {
        let (mut s1, mut s2) = (1u32, 0u32);
        for &b in data {
            s1 = (s1 + u32::from(b)) % 65_521;
            s2 = (s2 + s1) % 65_521;
        }
        (s2 << 16) + s1
    };
    let random = Rng(21).bytes(3 * 5552 + 300);
    let ones = vec![0xffu8; 3 * 5552 + 300];
    for data in [&random, &ones] {
        let lengths = (0..=300)
            .chain(5552 - 70..=5552 + 70)
            .chain(2 * 5552 - 70..=2 * 5552 + 70)
            .chain([3 * 5552, data.len()]);
        for len in lengths {
            let expected = reference(&data[..len]);
            assert_eq!(adler32(&data[..len]), expected, "length {len}");
            // In two parts, cut where blocks begin and end and elsewhere.
            for cut in [0, 1, 15, 16, 63, 64, 65, 127, 128, 5551, 5552, 5553] {
                if cut <= len {
                    let mut a = Adler32::new();
                    a.update(&data[..cut]);
                    a.update(&data[cut..len]);
                    assert_eq!(a.value(), expected, "length {len} cut at {cut}");
                }
            }
        }
    }
}
