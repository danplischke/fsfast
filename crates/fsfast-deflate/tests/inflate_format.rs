//! The decoder against bit streams built by hand from the text of RFC
//! 1951: one for each block type, each table row and each malformed input.
//! The streams are written with the tiny bit writer of `common`, the
//! expected output is typed from the RFC, so nothing here depends on our
//! own encoder.
// Helpers outside `#[test]` functions panic on purpose too (clippy.toml
// exempts only the test functions themselves).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use common::{BitWriter, Rng, flate2_deflate, sample};
use fsfast_deflate::{Alphabet, Error, Inflater, Status, inflate};

fn ok(stream: &[u8]) -> Vec<u8> {
    let (out, used) = inflate(stream, usize::MAX).unwrap();
    assert_eq!(used, stream.len(), "the whole stream is consumed");
    out
}

fn err(stream: &[u8]) -> Error {
    inflate(stream, usize::MAX).unwrap_err()
}

/// The canonical Huffman codes for these lengths, by the three steps of
/// RFC 1951, 3.2.2: (code, length) per symbol.
fn canonical(lens: &[u8]) -> Vec<(u32, u32)> {
    let mut bl_count = [0u32; 16];
    for &l in lens {
        bl_count[l as usize] += 1;
    }
    bl_count[0] = 0;
    let mut next_code = [0u32; 16];
    let mut code = 0;
    for bits in 1..16 {
        code = (code + bl_count[bits - 1]) << 1;
        next_code[bits] = code;
    }
    lens.iter()
        .map(|&l| {
            if l == 0 {
                return (0, 0);
            }
            let c = next_code[l as usize];
            next_code[l as usize] += 1;
            (c, u32::from(l))
        })
        .collect()
}

const CL_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// A complete code length code in which every symbol has a code: 0..=15
/// with 5 bits, 16 with 2, 17 and 18 with 3.
const CL_ALL: [u8; 19] = [5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 2, 3, 3];

/// Writes the header of a dynamic block: HLIT, HDIST, HCLEN, the code
/// length code and the given sequence of code length symbols (symbol,
/// value of its extra bits).
fn dynamic_header(
    w: &mut BitWriter,
    last: bool,
    hlit: usize,
    hdist: usize,
    cl_lens: &[u8; 19],
    sequence: &[(usize, u32)],
) {
    w.header(last, 2);
    w.bits(hlit as u32 - 257, 5);
    w.bits(hdist as u32 - 1, 5);
    let hclen = CL_ORDER
        .iter()
        .rposition(|&s| cl_lens[s] != 0)
        .map_or(4, |i| (i + 1).max(4));
    w.bits(hclen as u32 - 4, 4);
    for &s in &CL_ORDER[..hclen] {
        w.bits(u32::from(cl_lens[s]), 3);
    }
    let codes = canonical(cl_lens);
    for &(sym, extra) in sequence {
        let (code, len) = codes[sym];
        assert_ne!(len, 0, "code length symbol {sym} has no code");
        w.code(code, len);
        match sym {
            16 => w.bits(extra, 2),
            17 => w.bits(extra, 3),
            18 => w.bits(extra, 7),
            _ => w,
        };
    }
}

/// A dynamic block header that spells out every code length.
fn plain_header(w: &mut BitWriter, last: bool, lit: &[u8], dist: &[u8]) {
    let sequence: Vec<(usize, u32)> = lit
        .iter()
        .chain(dist)
        .map(|&l| (usize::from(l), 0))
        .collect();
    dynamic_header(w, last, lit.len(), dist.len(), &CL_ALL, &sequence);
}

/// Literal/length code lengths with the given (symbol, length) pairs.
fn lit_lens(n: usize, pairs: &[(usize, u8)]) -> Vec<u8> {
    let mut lens = vec![0u8; n];
    for &(sym, len) in pairs {
        lens[sym] = len;
    }
    lens
}

/// Writes symbols with the canonical code of `lens`.
fn put(w: &mut BitWriter, lens: &[u8], symbols: &[usize]) {
    let codes = canonical(lens);
    for &s in symbols {
        let (code, len) = codes[s];
        assert_ne!(len, 0, "symbol {s} has no code");
        w.code(code, len);
    }
}

// spec: RFC1951:3.2.4:2 RFC1951:3.2.4:3 RFC1951:3.2.4:4 RFC1951:3.2.3:6 RFC1951:3.1:3
// RFC 1951, 3.2.4 "Non-compressed blocks (BTYPE=00)": LEN, NLEN (its
// one's complement), then LEN bytes; 3.1: least significant byte first.
#[test]
fn stored_block_is_copied() {
    let mut w = BitWriter::new();
    w.header(true, 0).align();
    w.bytes(&[0x05, 0x00, 0xfa, 0xff]).bytes(b"hello");
    assert_eq!(
        w.finish(),
        [0x01, 0x05, 0x00, 0xfa, 0xff, b'h', b'e', b'l', b'l', b'o']
    );
    assert_eq!(ok(&w.finish()), b"hello");

    // LEN 0x0102 = 258 is the bytes 02 01.
    let data = sample(0, 258, 1);
    let mut w = BitWriter::new();
    w.header(true, 0).align();
    w.bytes(&[0x02, 0x01, 0xfd, 0xfe]).bytes(&data);
    assert_eq!(ok(&w.finish()), data);
}

// spec: RFC1951:3.1:4
// RFC 1951, 3.1: "the decimal number 520 is stored as" the bytes 0x08
// 0x02: a stored block with LEN bytes 08 02 holds 520 bytes.
#[test]
fn len_520_is_the_bytes_08_02() {
    let data = sample(1, 520, 2);
    let mut stream = vec![0x01, 0x08, 0x02, 0xf7, 0xfd];
    stream.extend_from_slice(&data);
    assert_eq!(ok(&stream), data);
    // One byte less of data is a truncated stream.
    assert_eq!(err(&stream[..stream.len() - 1]), Error::UnexpectedEof);
}

// spec: RFC1951:3.2.4:1 RFC1951:3.2.3:4
// RFC 1951, 3.2.4: "Any bits of input up to the next byte boundary are
// ignored"; 3.2.3: the header bits need not begin on a byte boundary.
#[test]
fn stored_block_after_bits_ignores_the_padding() {
    for garbage in [0u32, 0b1_1111, 0b1_0101] {
        // A stored header at bit 0: five bits of padding with any value.
        let mut w = BitWriter::new();
        w.header(true, 0).bits(garbage, 5);
        w.bytes(&[0x01, 0x00, 0xfe, 0xff, b'z']);
        assert_eq!(ok(&w.finish()), b"z");
    }
    // A fixed block of one literal first (3 + 8 + 7 bits), so the stored
    // header starts at bit 2 of the third byte and 3 bits are skipped.
    for garbage in [0u32, 0b111] {
        let mut w = BitWriter::new();
        w.header(false, 1).fixed(u32::from(b'q')).fixed(256);
        w.header(true, 0).bits(garbage, 3);
        w.bytes(&[0x02, 0x00, 0xfd, 0xff, b'r', b's']);
        assert_eq!(ok(&w.finish()), b"qrs");
    }
}

// spec: RFC1951:2:2
// RFC 1951, 2: "non-compressible blocks are limited to 65,535 bytes": the
// largest LEN is accepted.
#[test]
fn stored_block_of_65535_bytes() {
    let data = sample(0, 65_535, 3);
    let mut stream = vec![0x01, 0xff, 0xff, 0x00, 0x00];
    stream.extend_from_slice(&data);
    assert!(ok(&stream) == data);
}

// spec: RFC1951:3.2.4:4
// RFC 1951, 3.2.4: "NLEN is the one's complement of LEN"; anything else
// is corrupt data.
#[test]
fn stored_block_with_wrong_nlen_is_rejected() {
    let stream = [0x01, 0x05, 0x00, 0xfb, 0xff, b'h', b'e', b'l', b'l', b'o'];
    assert_eq!(
        err(&stream),
        Error::StoredLengthMismatch {
            len: 5,
            nlen: 0xfffb
        }
    );
    assert_eq!(
        err(&[0x01, 0x00, 0x00, 0x00, 0x00]),
        Error::StoredLengthMismatch { len: 0, nlen: 0 }
    );
}

// spec: RFC1951:3.2.3:9
// RFC 1951, 3.2.3: BTYPE "11 - reserved (error)".
#[test]
fn block_type_3_is_rejected() {
    for last in [false, true] {
        let mut w = BitWriter::new();
        w.header(last, 3).bits(0, 13);
        assert_eq!(err(&w.finish()), Error::ReservedBlockType);
    }
}

// spec: RFC1951:3.2.3:1 RFC1951:3.2.3:2 RFC1951:3.2.3:3 RFC1951:3.2.3:5 RFC1951:2:1
// RFC 1951, 3.2.3: each block begins with BFINAL and BTYPE; "BFINAL is set
// if and only if this is the last block of the data set". Decoding goes on
// through blocks without it and stops at the one with it, leaving what
// follows unread.
#[test]
fn the_final_bit_ends_the_stream() {
    let mut w = BitWriter::new();
    w.header(false, 0).align().bytes(&[1, 0, 0xfe, 0xff, b'1']);
    w.header(false, 1).fixed(u32::from(b'2')).fixed(256);
    w.header(false, 0).align().bytes(&[0, 0, 0xff, 0xff]);
    w.header(true, 1).fixed(u32::from(b'3')).fixed(256);
    let mut stream = w.finish();
    let len = stream.len();
    stream.extend_from_slice(b"trailing");
    let (out, used) = inflate(&stream, usize::MAX).unwrap();
    assert_eq!(out, b"123");
    assert_eq!(used, len);

    // Without a final block the stream never ends.
    let mut w = BitWriter::new();
    w.header(false, 1).fixed(u32::from(b'2')).fixed(256);
    assert_eq!(err(&w.finish()), Error::UnexpectedEof);
}

// spec: RFC1951:3.1:1 RFC1951:3.1.1:1 RFC1951:3.1.1:2 RFC1951:3.1.1:3
// RFC 1951, 3.1.1: elements are packed from bit 0 of each byte, Huffman
// codes most significant bit first. The bytes are what zlib 1.3 writes for
// the input "a" (Python: zlib.compress(b"a")[2:-4]), worked out here bit
// by bit: BFINAL 1, BTYPE 01 as bits 1,0; 'a' is the fixed code 10010001;
// end of block 0000000.
#[test]
fn bit_order_of_a_known_stream() {
    assert_eq!(ok(&[0x4b, 0x04, 0x00]), b"a");
    let mut w = BitWriter::new();
    w.header(true, 1).fixed(u32::from(b'a')).fixed(256);
    assert_eq!(w.finish(), [0x4b, 0x04, 0x00]);
}

// spec: RFC1951:3.2.6:1 RFC1951:3.2.6:2 RFC1951:3.2.6:3 RFC1951:3.2.6:4 RFC1951:3.2.6:5 RFC1951:3.2.6:6 RFC1951:3.2.3:7 RFC1951:3.2.5:1 RFC1951:3.2.5:5 RFC1951:3.2.5:6
// RFC 1951, 3.2.6: the fixed code. The first and last symbol of each of
// its four rows, written with the bit patterns of the table.
#[test]
fn fixed_code_table_rows() {
    let mut w = BitWriter::new();
    w.header(true, 1);
    w.code(0b0011_0000, 8); // literal 0
    w.code(0b1011_1111, 8); // literal 143
    w.code(0b1_1001_0000, 9); // literal 144
    w.code(0b1_1111_1111, 9); // literal 255
    w.code(0b001_0111, 7).bits(0, 4).fixed_dist(0); // 279: length 99-114, distance 1
    w.code(0b1100_0000, 8).bits(0, 4).fixed_dist(0); // 280: length 115-130
    w.code(0b000_0000, 7); // 256
    let mut expected = vec![0u8, 143, 144, 255];
    expected.extend_from_slice(&[255; 99 + 115]);
    assert_eq!(ok(&w.finish()), expected);

    // Every literal with its fixed code.
    let mut w = BitWriter::new();
    w.header(true, 1);
    for byte in 0..=255u32 {
        w.fixed(byte);
    }
    w.fixed(256);
    let all: Vec<u8> = (0..=255).collect();
    assert_eq!(ok(&w.finish()), all);
}

// spec: RFC1951:3.2.6:7
// RFC 1951, 3.2.6: "Literal/length values 286-287 will never actually
// occur in the compressed data, but participate in the code construction":
// their codes 11000110 and 11000111 are an error, and 285 right below
// them still works.
#[test]
fn fixed_symbols_286_and_287_are_rejected() {
    for (code, symbol) in [(0b1100_0110, 286), (0b1100_0111, 287)] {
        let mut w = BitWriter::new();
        w.header(true, 1).fixed(u32::from(b'a')).code(code, 8);
        w.fixed_dist(0).fixed(256).bits(0, 16);
        assert_eq!(err(&w.finish()), Error::InvalidLengthSymbol(symbol));
    }
    let mut w = BitWriter::new();
    w.header(true, 1)
        .fixed(u32::from(b'a'))
        .code(0b1100_0101, 8);
    w.fixed_dist(0).fixed(256);
    assert_eq!(ok(&w.finish()), vec![b'a'; 259]);
}

// spec: RFC1951:3.2.6:8 RFC1951:3.2.6:9
// RFC 1951, 3.2.6: distance codes are 5 bits; "distance codes 30-31 will
// never actually occur in the compressed data".
#[test]
fn fixed_distance_symbols_30_and_31_are_rejected() {
    for symbol in [30u32, 31] {
        let mut w = BitWriter::new();
        w.header(true, 1).fixed(u32::from(b'a')).fixed(257);
        w.fixed_dist(symbol).fixed(256).bits(0, 16);
        assert_eq!(
            err(&w.finish()),
            Error::InvalidDistanceSymbol(symbol as u16)
        );
    }
}

/// The length table of RFC 1951, 3.2.5, typed from the text: symbol, extra
/// bits, first and last length.
const LENGTHS: [(u32, u32, usize, usize); 29] = [
    (257, 0, 3, 3),
    (258, 0, 4, 4),
    (259, 0, 5, 5),
    (260, 0, 6, 6),
    (261, 0, 7, 7),
    (262, 0, 8, 8),
    (263, 0, 9, 9),
    (264, 0, 10, 10),
    (265, 1, 11, 12),
    (266, 1, 13, 14),
    (267, 1, 15, 16),
    (268, 1, 17, 18),
    (269, 2, 19, 22),
    (270, 2, 23, 26),
    (271, 2, 27, 30),
    (272, 2, 31, 34),
    (273, 3, 35, 42),
    (274, 3, 43, 50),
    (275, 3, 51, 58),
    (276, 3, 59, 66),
    (277, 4, 67, 82),
    (278, 4, 83, 98),
    (279, 4, 99, 114),
    (280, 4, 115, 130),
    (281, 5, 131, 162),
    (282, 5, 163, 194),
    (283, 5, 195, 226),
    (284, 5, 227, 257),
    (285, 0, 258, 258),
];

// spec: RFC1951:3.2.5:2 RFC1951:3.2.5:4 RFC1951:3.2.5:7 RFC1951:3.2.5:8 RFC1951:3.2.5:9 RFC1951:3.2.5:10 RFC1951:3.2.5:11
// RFC 1951, 3.2.5: the length symbols 257..285, their extra bits and the
// lengths 3..258 they stand for. Every symbol with every value of its
// extra bits; the extra bits are a plain number in the stream's usual bit
// order (3.1.1).
#[test]
fn length_table() {
    let mut covered = 0;
    for &(symbol, extra, first, last) in &LENGTHS {
        // Symbol 284 with all extra bits set would be 258, which has its
        // own symbol; zlib accepts it and so do we.
        for value in 0..(1u32 << extra) {
            let length = first + value as usize;
            let mut w = BitWriter::new();
            w.header(true, 1).fixed(u32::from(b'L')).fixed(symbol);
            w.bits(value, extra).fixed_dist(0).fixed(256);
            assert_eq!(ok(&w.finish()), vec![b'L'; 1 + length], "symbol {symbol}");
            if length <= last {
                covered += 1;
            }
        }
    }
    // 3..=258 each once within the ranges of the table.
    assert_eq!(covered, 256);
}

/// The distance table of RFC 1951, 3.2.5: extra bits and first distance of
/// the symbols 0..29.
const DISTANCES: [(u32, usize); 30] = [
    (0, 1),
    (0, 2),
    (0, 3),
    (0, 4),
    (1, 5),
    (1, 7),
    (2, 9),
    (2, 13),
    (3, 17),
    (3, 25),
    (4, 33),
    (4, 49),
    (5, 65),
    (5, 97),
    (6, 129),
    (6, 193),
    (7, 257),
    (7, 385),
    (8, 513),
    (8, 769),
    (9, 1025),
    (9, 1537),
    (10, 2049),
    (10, 3073),
    (11, 4097),
    (11, 6145),
    (12, 8193),
    (12, 12289),
    (13, 16385),
    (13, 24577),
];

/// 32768 bytes in which every position differs from its neighbours at
/// every distance used below, so a wrong distance is seen.
fn history() -> Vec<u8> {
    Rng(0x5eed).bytes(32_768)
}

/// `history()` as a stored block that is not the last.
fn history_block(w: &mut BitWriter, history: &[u8]) {
    w.header(false, 0).align();
    let len = history.len() as u16;
    w.bytes(&len.to_le_bytes()).bytes(&(!len).to_le_bytes());
    w.bytes(history);
}

// spec: RFC1951:3.2.5:3 RFC1951:3.2.5:12 RFC1951:3.2.5:13 RFC1951:2:4 RFC1951:3.3:3
// RFC 1951, 3.2.5: the distance symbols 0..29, their extra bits and the
// distances 1..32768. Every symbol with its smallest, its largest and a
// middle extra value, against 32768 bytes of history.
#[test]
fn distance_table() {
    let history = history();
    for (symbol, &(extra, first)) in DISTANCES.iter().enumerate() {
        let top = (1u32 << extra) - 1;
        for value in [0, top / 2, top] {
            let distance = first + value as usize;
            let mut w = BitWriter::new();
            history_block(&mut w, &history);
            w.header(true, 1).fixed(259).fixed_dist(symbol as u32);
            w.bits(value, extra).fixed(256);
            let mut expected = history.clone();
            for _ in 0..5 {
                expected.push(expected[expected.len() - distance]);
            }
            assert!(ok(&w.finish()) == expected, "symbol {symbol} extra {value}");
        }
    }
    // The last row ends at 32768.
    assert_eq!(DISTANCES[29].1 + (1 << 13) - 1, 32_768);
}

// spec: RFC1951:3.2.3:14 RFC1951:3.2.3:15
// RFC 1951, 3.2.3: "if the last 2 bytes decoded have values X and Y, a
// string reference with <length = 5, distance = 2> adds X,Y,X,Y,X".
#[test]
fn overlapping_reference() {
    let mut w = BitWriter::new();
    w.header(true, 1)
        .fixed(u32::from(b'X'))
        .fixed(u32::from(b'Y'));
    w.fixed(259).fixed_dist(1).fixed(256);
    assert_eq!(ok(&w.finish()), b"XYXYXYX");

    // The same with every distance up to 9 and a length that is not a
    // multiple of it.
    for distance in 1..=9usize {
        let mut w = BitWriter::new();
        w.header(true, 1);
        for byte in b"123456789" {
            w.fixed(u32::from(*byte));
        }
        // Symbol 272 with extra 3 is length 34.
        w.fixed(272).bits(3, 2);
        let (extra, first) = DISTANCES
            .iter()
            .rev()
            .find(|&&(_, first)| first <= distance)
            .copied()
            .unwrap();
        let symbol = DISTANCES.iter().position(|d| d.1 == first).unwrap();
        w.fixed_dist(symbol as u32)
            .bits((distance - first) as u32, extra);
        w.fixed(256);
        let mut expected = b"123456789".to_vec();
        for _ in 0..34 {
            expected.push(expected[expected.len() - distance]);
        }
        assert_eq!(ok(&w.finish()), expected, "distance {distance}");
    }
}

// spec: RFC1951:3.2.3:12
// RFC 1951, 3.2.3: "a distance cannot refer past the beginning of the
// output stream".
#[test]
fn distance_before_the_start_is_rejected() {
    // As the very first symbol.
    let mut w = BitWriter::new();
    w.header(true, 1)
        .fixed(257)
        .fixed_dist(0)
        .fixed(256)
        .bits(0, 16);
    assert_eq!(
        err(&w.finish()),
        Error::DistanceTooFar {
            distance: 1,
            available: 0
        }
    );
    // One byte too far after two literals.
    let mut w = BitWriter::new();
    w.header(true, 1).fixed(0).fixed(0);
    w.fixed(257).fixed_dist(2).fixed(256).bits(0, 16);
    assert_eq!(
        err(&w.finish()),
        Error::DistanceTooFar {
            distance: 3,
            available: 2
        }
    );
    // The largest distance with one byte less of history than it needs,
    // and with exactly enough.
    let history = history();
    for (have, good) in [(32_767, false), (32_768, true)] {
        let mut w = BitWriter::new();
        history_block(&mut w, &history[..have]);
        w.header(true, 1).fixed(257).fixed_dist(29).bits(0x1fff, 13);
        w.fixed(256).bits(0, 16);
        let stream = w.finish();
        if good {
            let (out, _) = inflate(&stream, usize::MAX).unwrap();
            assert_eq!(out[32_768..], history[..3]);
        } else {
            assert_eq!(
                err(&stream),
                Error::DistanceTooFar {
                    distance: 32_768,
                    available: 32_767
                }
            );
        }
    }
}

// spec: RFC1951:3.2.3:11 RFC1951:2:3
// RFC 1951, 3.2.3: "a duplicated string reference may refer to a string
// in a previous block", up to 32K bytes before; also when the blocks
// arrive in separate calls, so that the earlier output is no longer in
// the caller's buffer.
#[test]
fn reference_into_an_earlier_block_and_call() {
    let history = history();
    let mut first = BitWriter::new();
    history_block(&mut first, &history);
    let first = first.finish();
    // The second block starts on a byte boundary, so the stream can be
    // cut between the two.
    let mut second = BitWriter::new();
    second.header(true, 1);
    // Length 258 from 32768 back, then 258 from 300 back.
    second.fixed(285).fixed_dist(29).bits(0x1fff, 13);
    second.fixed(285).fixed_dist(16).bits(300 - 257, 7);
    second.fixed(256);
    let second = second.finish();

    let mut expected = history.clone();
    expected.extend_from_slice(&history[..258]);
    for _ in 0..258 {
        expected.push(expected[expected.len() - 300]);
    }

    let whole = [first.clone(), second.clone()].concat();
    assert!(ok(&whole) == expected);

    let mut inflater = Inflater::new();
    let mut out = Vec::new();
    assert_eq!(
        inflater.inflate(&first, &mut out, usize::MAX).unwrap(),
        (first.len(), Status::NeedInput)
    );
    assert!(out == history);
    // A fresh buffer: the reference must come from the decoder's window.
    let mut out = Vec::new();
    assert_eq!(
        inflater.inflate(&second, &mut out, usize::MAX).unwrap(),
        (second.len(), Status::Done)
    );
    assert!(out == expected[32_768..]);
}

// spec: RFC1951:3.2.2:1 RFC1951:3.2.2:2 RFC1951:3.2.2:3 RFC1951:3.2.2:4 RFC1951:3.2.2:5 RFC1951:3.2.2:6 RFC1951:3.2.2:7 RFC1951:3.2.2:9
// RFC 1951, 3.2.2: the two worked examples. The codes are typed from the
// text (ABCD with lengths 2,1,3,3: 10, 0, 110, 111; ABCDEFGH with lengths
// 3,3,3,3,3,2,4,4: 010 011 100 101 110 00 1110 1111); the block gives the
// decoder only the lengths, with the last symbol of each example being the
// end-of-block symbol 256.
#[test]
fn the_code_examples_of_the_rfc() {
    let lens = lit_lens(257, &[(65, 2), (66, 1), (67, 3), (256, 3)]);
    assert_eq!(
        [65, 66, 67, 256].map(|s| canonical(&lens)[s]),
        [(0b10, 2), (0b0, 1), (0b110, 3), (0b111, 3)]
    );
    let mut w = BitWriter::new();
    plain_header(&mut w, true, &lens, &[0]);
    w.code(0b110, 3)
        .code(0b0, 1)
        .code(0b10, 2)
        .code(0b0, 1)
        .code(0b111, 3);
    assert_eq!(ok(&w.finish()), b"CBAB");

    let lens = lit_lens(
        257,
        &[
            (65, 3),
            (66, 3),
            (67, 3),
            (68, 3),
            (69, 3),
            (70, 2),
            (71, 4),
            (256, 4),
        ],
    );
    let mut w = BitWriter::new();
    plain_header(&mut w, true, &lens, &[0]);
    for (code, len) in [
        (0b00, 2),   // F
        (0b010, 3),  // A
        (0b011, 3),  // B
        (0b100, 3),  // C
        (0b101, 3),  // D
        (0b110, 3),  // E
        (0b1110, 4), // G
        (0b00, 2),   // F
        (0b1111, 4), // H: end of block
    ] {
        w.code(code, len);
    }
    assert_eq!(ok(&w.finish()), b"FABCDEGF");
}

// spec: RFC1951:3.2.3:8 RFC1951:3.2.7:1 RFC1951:3.2.7:2 RFC1951:3.2.7:9 RFC1951:3.2.7:10 RFC1951:3.2.7:11 RFC1951:3.2.7:12 RFC1951:3.2.7:13 RFC1951:3.2.7:14 RFC1951:3.2.7:15 RFC1951:3.2.7:16 RFC1951:2:6 RFC1951:3.2.1:2
// RFC 1951, 3.2.7: a dynamic block: HLIT, HDIST, HCLEN, the code length
// code lengths in the order 16, 17, 18, 0, 8, ..., then HLIT + 257 and
// HDIST + 1 code lengths, the data and symbol 256. With the largest HLIT
// and HDIST of the text (286 and 30 codes), code lengths from 1 to 15 and
// separate codes for literals/lengths and distances.
#[test]
fn dynamic_block_with_the_largest_alphabets() {
    // 'x' 1 bit; then a chain of lengths 2..=15 ending in two codes of 15
    // bits: a complete code using every length.
    let mut pairs = vec![(usize::from(b'x'), 1u8)];
    let chain = [b'y' as usize, 256, 257, 285, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    for (&sym, len) in chain.iter().zip(2u8..) {
        pairs.push((sym, len));
    }
    pairs.push((10, 15));
    pairs.push((11, 15));
    let lit = lit_lens(286, &pairs);
    // Distances: symbol 0 (distance 1) and 29 with 1 bit each.
    let mut dist = vec![0u8; 30];
    dist[0] = 1;
    dist[29] = 1;

    let mut w = BitWriter::new();
    plain_header(&mut w, true, &lit, &dist);
    put(&mut w, &lit, &[b'x' as usize, b'y' as usize, 10, 11, 9]);
    put(&mut w, &lit, &[257]);
    put(&mut w, &dist, &[0]);
    put(&mut w, &lit, &[285]);
    put(&mut w, &dist, &[0]);
    put(&mut w, &lit, &[256]);
    let mut expected = vec![b'x', b'y', 10, 11, 9];
    expected.extend_from_slice(&[9; 3 + 258]);
    assert_eq!(ok(&w.finish()), expected);

    // The smallest: 257 literal/length codes, one distance code, and a
    // code length code that needs only the first 16 entries of the order
    // (symbols 18, 0 and 2), so HCLEN is 12 (16 lengths) and not 15 (19).
    let lit = lit_lens(257, &[(65, 2), (66, 2), (67, 2), (256, 2)]);
    let mut cl = [0u8; 19];
    cl[18] = 1;
    cl[0] = 2;
    cl[2] = 2;
    let mut w = BitWriter::new();
    dynamic_header(
        &mut w,
        true,
        257,
        1,
        &cl,
        &[
            (18, 65 - 11),
            (2, 0),
            (2, 0),
            (2, 0),
            (18, 138 - 11),
            (18, 50 - 11),
            (2, 0),
            (0, 0),
        ],
    );
    put(&mut w, &lit, &[67, 65, 66, 256]);
    let stream = w.finish();
    // BFINAL 1, BTYPE 10 (bits 0,1), HLIT 0, HDIST 0, HCLEN 12 (bits
    // 0,0,1,1), in this order from bit 0 of the first byte.
    assert_eq!(stream[..2], [0b0000_0101, 0b1000_0000]);
    assert_eq!(stream[2] & 1, 1);
    assert_eq!(ok(&stream), b"CAB");
}

// spec: RFC1951:3.2.7:3 RFC1951:3.2.7:4 RFC1951:3.2.7:5
// RFC 1951, 3.2.7: code length symbols 16 (copy the previous length 3 - 6
// times), 17 (3 - 10 zeros) and 18 (11 - 138 zeros), each with its
// smallest and largest extra value. Both spellings describe the same code:
// 'A'..'G' and 256 with 3 bits each.
#[test]
fn code_length_repeat_symbols() {
    let lens = lit_lens(
        257,
        &[
            (65, 3),
            (66, 3),
            (67, 3),
            (68, 3),
            (69, 3),
            (70, 3),
            (71, 3),
            (256, 3),
        ],
    );
    let spellings: [&[(usize, u32)]; 2] = [
        &[
            (18, 0),   // 11 zeros
            (18, 43),  // 54 zeros: symbols 0..=64
            (3, 0),    // 'A'
            (16, 3),   // six more: 'B'..='G'
            (18, 127), // 138 zeros
            (17, 7),   // 10 zeros
            (17, 0),   // 3 zeros
            (18, 22),  // 33 zeros: symbols 72..=255
            (3, 0),    // 256
            (0, 0),    // the one distance length
        ],
        &[
            (18, 54),
            (3, 0),
            (16, 0), // three more
            (16, 0), // three more
            (18, 127),
            (17, 7),
            (17, 7),
            (17, 7),
            (17, 7),
            (17, 3), // 138 + 4 * 10 + 6 = 184 zeros
            (3, 0),
            (0, 0),
        ],
    ];
    for sequence in spellings {
        let mut w = BitWriter::new();
        dynamic_header(&mut w, true, 257, 1, &CL_ALL, sequence);
        put(&mut w, &lens, &[71, 65, 66, 67, 68, 69, 70, 256]);
        assert_eq!(ok(&w.finish()), b"GABCDEF");
    }
}

// spec: RFC1951:3.2.7:17
// RFC 1951, 3.2.7: "The code length repeat codes can cross from HLIT + 257
// to the HDIST + 1 code lengths": one symbol 16 gives the last
// literal/length code (257) and all four distance codes their length.
#[test]
fn repeat_crosses_from_lengths_to_distances() {
    let lit = lit_lens(258, &[(65, 2), (66, 2), (256, 2), (257, 2)]);
    let dist = [2u8; 4];
    let mut w = BitWriter::new();
    dynamic_header(
        &mut w,
        true,
        258,
        4,
        &CL_ALL,
        &[
            (18, 54),
            (2, 0),
            (2, 0),
            (18, 127),
            (18, 51 - 11),
            (2, 0),  // 256
            (16, 2), // five more: 257 and the distance symbols 0..=3
        ],
    );
    put(&mut w, &lit, &[65, 66, 257]);
    put(&mut w, &dist, &[1]); // distance 2
    put(&mut w, &lit, &[256]);
    assert_eq!(ok(&w.finish()), b"ABABA");
}

// spec: RFC1951:3.2.7:3
// RFC 1951, 3.2.7: symbol 16 copies "the previous code length"; as the
// first symbol there is none.
#[test]
fn repeat_without_a_previous_length_is_rejected() {
    let mut w = BitWriter::new();
    dynamic_header(&mut w, true, 257, 1, &CL_ALL, &[(16, 0)]);
    w.bits(0, 32);
    assert_eq!(err(&w.finish()), Error::RepeatWithoutPrevious);
}

// spec: RFC1951:3.2.7:14 RFC1951:3.2.7:15
// RFC 1951, 3.2.7: there are exactly HLIT + 257 and HDIST + 1 code
// lengths; a repeat that would write more is corrupt (zlib: "invalid bit
// length repeat"). One length too many is rejected, the exact count is
// read.
#[test]
fn repeat_past_the_announced_lengths_is_rejected() {
    // 138 + 121 = 259 lengths for 257 + 1.
    let mut w = BitWriter::new();
    dynamic_header(&mut w, true, 257, 1, &CL_ALL, &[(18, 127), (18, 121 - 11)]);
    w.bits(0, 32);
    assert_eq!(err(&w.finish()), Error::CodeLengthsOverflow);
    // 138 + 120 = 258 is read in full; all lengths are zero then, so the
    // block has no end-of-block code, which is the next check.
    let mut w = BitWriter::new();
    dynamic_header(&mut w, true, 257, 1, &CL_ALL, &[(18, 127), (18, 120 - 11)]);
    w.bits(0, 32);
    assert_eq!(err(&w.finish()), Error::MissingEndOfBlock);
}

// spec: RFC1951:3.2.7:9
// RFC 1951, 3.2.7: "HLIT, # of Literal/Length codes - 257 (257 - 286)":
// the field can say 287 and 288, which is outside the range.
#[test]
fn more_than_286_length_codes_are_rejected() {
    for hlit in [30u32, 31] {
        let mut w = BitWriter::new();
        w.header(true, 2)
            .bits(hlit, 5)
            .bits(0, 5)
            .bits(15, 4)
            .bits(0, 64);
        assert_eq!(
            err(&w.finish()),
            Error::TooManyLengthCodes(257 + hlit as u16)
        );
    }
}

// spec: RFC1951:3.2.7:16
// RFC 1951, 3.2.7: a block ends with "the literal/length symbol 256 (end
// of data)"; a code without it could never end (zlib: "invalid code --
// missing end-of-block").
#[test]
fn a_code_without_end_of_block_is_rejected() {
    let lit = lit_lens(257, &[(65, 1), (66, 1)]);
    let mut w = BitWriter::new();
    plain_header(&mut w, true, &lit, &[0]);
    w.bits(0, 32);
    assert_eq!(err(&w.finish()), Error::MissingEndOfBlock);
}

// spec: none
// Not stated by RFC 1951, which only describes valid codes: lengths that
// claim more codes than exist cannot be decoded. zlib rejects them
// ("invalid code lengths set", "invalid literal/lengths set", "invalid
// distances set"), inflate_table() in inftrees.c.
#[test]
fn over_subscribed_codes_are_rejected() {
    let lit = lit_lens(257, &[(65, 1), (66, 1), (256, 1)]);
    let mut w = BitWriter::new();
    plain_header(&mut w, true, &lit, &[0]);
    w.bits(0, 32);
    assert_eq!(
        err(&w.finish()),
        Error::OversubscribedCode(Alphabet::LiteralLength)
    );

    let lit = lit_lens(257, &[(65, 1), (256, 1)]);
    let mut w = BitWriter::new();
    plain_header(&mut w, true, &lit, &[1, 1, 1]);
    w.bits(0, 32);
    assert_eq!(
        err(&w.finish()),
        Error::OversubscribedCode(Alphabet::Distance)
    );

    let mut cl = [0u8; 19];
    cl[0] = 1;
    cl[1] = 1;
    cl[2] = 1;
    let mut w = BitWriter::new();
    dynamic_header(&mut w, true, 257, 1, &cl, &[]);
    w.bits(0, 32);
    assert_eq!(
        err(&w.finish()),
        Error::OversubscribedCode(Alphabet::CodeLength)
    );
}

// spec: none
// Not stated by RFC 1951: codes that leave code space unused. We follow
// zlib (inflate_table() in inftrees.c): an incomplete code is an error
// unless it is a single code of one bit in the literal/length or distance
// alphabet; the code length code must be complete.
#[test]
fn incomplete_codes_are_rejected_as_zlib_does() {
    // Two literal/length codes of two bits.
    let lit = lit_lens(257, &[(65, 2), (256, 2)]);
    let mut w = BitWriter::new();
    plain_header(&mut w, true, &lit, &[0]);
    w.bits(0, 32);
    assert_eq!(
        err(&w.finish()),
        Error::IncompleteCode(Alphabet::LiteralLength)
    );
    // One literal/length code of two bits.
    let lit = lit_lens(257, &[(256, 2)]);
    let mut w = BitWriter::new();
    plain_header(&mut w, true, &lit, &[0]);
    w.bits(0, 32);
    assert_eq!(
        err(&w.finish()),
        Error::IncompleteCode(Alphabet::LiteralLength)
    );
    // Two distance codes of two bits.
    let lit = lit_lens(257, &[(65, 1), (256, 1)]);
    let mut w = BitWriter::new();
    plain_header(&mut w, true, &lit, &[2, 2]);
    w.bits(0, 32);
    assert_eq!(err(&w.finish()), Error::IncompleteCode(Alphabet::Distance));
    // A code length code of one code, and none at all.
    for symbols in [&[0usize][..], &[]] {
        let mut cl = [0u8; 19];
        for &s in symbols {
            cl[s] = 1;
        }
        let mut w = BitWriter::new();
        dynamic_header(&mut w, true, 257, 1, &cl, &[]);
        w.bits(0, 32);
        assert_eq!(
            err(&w.finish()),
            Error::IncompleteCode(Alphabet::CodeLength)
        );
    }

    // Accepted: the end-of-block symbol as the only code, with one bit.
    let lit = lit_lens(257, &[(256, 1)]);
    let mut w = BitWriter::new();
    plain_header(&mut w, true, &lit, &[0]);
    w.code(0, 1);
    assert_eq!(ok(&w.finish()), b"");
    // Its other bit pattern is no code.
    let mut w = BitWriter::new();
    plain_header(&mut w, true, &lit, &[0]);
    w.code(1, 1).bits(0, 32);
    assert_eq!(
        err(&w.finish()),
        Error::InvalidCode(Alphabet::LiteralLength)
    );
}

// spec: RFC1951:3.2.7:7
// RFC 1951, 3.2.7: "If only one distance code is used, it is encoded
// using one bit, not zero bits; in this case there is a single code length
// of one, with one unused code."
#[test]
fn a_single_distance_code_of_one_bit() {
    let lit = lit_lens(258, &[(65, 2), (256, 2), (257, 1)]);
    let mut w = BitWriter::new();
    plain_header(&mut w, true, &lit, &[1]);
    put(&mut w, &lit, &[65, 257]);
    w.code(0, 1);
    put(&mut w, &lit, &[256]);
    assert_eq!(ok(&w.finish()), b"AAAA");

    // The unused code.
    let mut w = BitWriter::new();
    plain_header(&mut w, true, &lit, &[1]);
    put(&mut w, &lit, &[65, 257]);
    w.code(1, 1).bits(0, 32);
    assert_eq!(err(&w.finish()), Error::InvalidCode(Alphabet::Distance));
}

// spec: RFC1951:3.2.7:8 RFC1951:3.2.7:6 RFC1951:3.2.2:8
// RFC 1951, 3.2.7: "One distance code of zero bits means that there are
// no distance codes used at all (the data is all literals)"; a length of
// zero means the symbol has no code.
#[test]
fn no_distance_code_at_all() {
    let lit = lit_lens(258, &[(65, 2), (256, 2), (257, 1)]);
    let mut w = BitWriter::new();
    plain_header(&mut w, true, &lit, &[0]);
    put(&mut w, &lit, &[65, 65, 256]);
    assert_eq!(ok(&w.finish()), b"AA");

    // A length symbol in such a block has no distance to go with.
    let mut w = BitWriter::new();
    plain_header(&mut w, true, &lit, &[0]);
    put(&mut w, &lit, &[65, 257]);
    w.bits(0, 32);
    assert_eq!(err(&w.finish()), Error::InvalidCode(Alphabet::Distance));
}

// spec: none
// The HDIST field can announce 31 and 32 distance codes although only 30
// have a meaning. RFC 1951 gives the range of the field as 1 - 32, so we
// accept the header (zlib refuses it: "too many length or distance
// symbols"); using symbol 30 or 31 is an error as in the fixed code.
#[test]
fn hdist_31_and_32_are_accepted_but_the_symbols_are_not() {
    let lit = lit_lens(258, &[(65, 2), (256, 2), (257, 1)]);
    let mut dist = vec![0u8; 32];
    dist[0] = 1;
    dist[31] = 1;
    let mut w = BitWriter::new();
    plain_header(&mut w, true, &lit, &dist);
    put(&mut w, &lit, &[65, 257]);
    put(&mut w, &dist, &[0]);
    put(&mut w, &lit, &[256]);
    assert_eq!(ok(&w.finish()), b"AAAA");

    let mut w = BitWriter::new();
    plain_header(&mut w, true, &lit, &dist);
    put(&mut w, &lit, &[65, 257]);
    put(&mut w, &dist, &[31]);
    w.bits(0, 32);
    assert_eq!(err(&w.finish()), Error::InvalidDistanceSymbol(31));
}

/// Streams of every block type for the tests that cut and limit them.
fn streams() -> Vec<(Vec<u8>, Vec<u8>)> {
    let text = sample(1, 20_000, 11);
    let mixed = sample(3, 70_000, 12);
    let mut all = vec![
        (flate2_deflate(&text, 0), text.clone()),
        (flate2_deflate(&text, 1), text.clone()),
        (flate2_deflate(&text, 9), text.clone()),
        (flate2_deflate(&mixed, 6), mixed),
    ];
    let mut w = BitWriter::new();
    w.header(false, 1)
        .fixed(u32::from(b'a'))
        .fixed(285)
        .fixed_dist(0)
        .fixed(256);
    w.header(false, 0)
        .align()
        .bytes(&[3, 0, 0xfc, 0xff])
        .bytes(b"bcd");
    let lit = lit_lens(258, &[(65, 2), (256, 2), (257, 1)]);
    plain_header(&mut w, true, &lit, &[1]);
    put(&mut w, &lit, &[65, 257]);
    w.code(0, 1);
    put(&mut w, &lit, &[256]);
    let mut expected = vec![b'a'; 259];
    expected.extend_from_slice(b"bcdAAAA");
    all.push((w.finish(), expected));
    all
}

// spec: none
// "End of input inside a block" is not a case RFC 1951 names; a decoder
// must not take a prefix for the whole. Every proper prefix of a stream
// asks for more input, has produced a prefix of the output, and is an
// error for the one-call form.
#[test]
fn every_truncation_is_detected() {
    for (stream, expected) in streams() {
        let step = (stream.len() / 400).max(1);
        for cut in (0..stream.len())
            .step_by(step)
            .chain(stream.len() - 8..stream.len())
        {
            let mut inflater = Inflater::new();
            let mut out = Vec::new();
            let (used, status) = inflater
                .inflate(&stream[..cut], &mut out, usize::MAX)
                .unwrap();
            assert_eq!((used, status), (cut, Status::NeedInput), "cut at {cut}");
            assert!(expected.starts_with(&out));
            assert!(!inflater.is_done());
            assert_eq!(
                inflate(&stream[..cut], usize::MAX).unwrap_err(),
                Error::UnexpectedEof
            );
            // The rest completes it.
            let (used, status) = inflater
                .inflate(&stream[cut..], &mut out, usize::MAX)
                .unwrap();
            assert_eq!((used, status), (stream.len() - cut, Status::Done));
            assert!(out == expected);
        }
    }
}

// spec: RFC1950:1.1:1
// RFC 1950, 1.1: decompression "using only an a priori bounded amount of
// intermediate storage". The caller names the most output a call may
// produce: at the limit the data is delivered, one byte below it the
// one-call form fails with OutputLimit and the streaming form stops with
// OutputFull without losing anything.
#[test]
fn output_limit_is_exact() {
    for (stream, expected) in streams() {
        let n = expected.len();
        assert!(inflate(&stream, n).unwrap().0 == expected);
        assert_eq!(
            inflate(&stream, n - 1).unwrap_err(),
            Error::OutputLimit { limit: n - 1 }
        );
        assert_eq!(
            inflate(&stream, 0).unwrap_err(),
            Error::OutputLimit { limit: 0 }
        );

        for max_out in [1usize, 2, 7, 257, 258, 259, 4096, n - 1, n] {
            let mut inflater = Inflater::new();
            let mut out = Vec::new();
            let mut rest = &stream[..];
            let mut calls = 0;
            loop {
                let before = out.len();
                let (used, status) = inflater.inflate(rest, &mut out, max_out).unwrap();
                assert!(out.len() - before <= max_out, "more than the maximum");
                rest = &rest[used..];
                calls += 1;
                match status {
                    Status::Done => break,
                    Status::OutputFull => assert_eq!(out.len() - before, max_out),
                    Status::NeedInput => panic!("all input was given"),
                }
            }
            assert!(out == expected);
            assert!(rest.is_empty());
            assert!(calls >= n.div_ceil(max_out));
        }
    }
    // A stream of no output passes a limit of zero.
    assert_eq!(inflate(&[0x03, 0x00], 0).unwrap(), (vec![], 2));
}

// spec: none
// Our contract (documented on Inflater): after an error every further
// call returns the same error and produces nothing.
#[test]
fn an_error_is_sticky() {
    let mut inflater = Inflater::new();
    let mut out = Vec::new();
    let bad = [0x07u8, 0, 0];
    assert_eq!(
        inflater.inflate(&bad, &mut out, usize::MAX).unwrap_err(),
        Error::ReservedBlockType
    );
    assert_eq!(
        inflater
            .inflate(&[0x4b, 0x04, 0x00], &mut out, usize::MAX)
            .unwrap_err(),
        Error::ReservedBlockType
    );
    assert!(out.is_empty());
    inflater.reset();
    assert_eq!(
        inflater
            .inflate(&[0x4b, 0x04, 0x00], &mut out, usize::MAX)
            .unwrap(),
        (3, Status::Done)
    );
    assert_eq!(out, b"a");
}
