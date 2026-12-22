//! The gzip format (RFC 1952) and CRC-32, against files made by the
//! system's `gzip` (Apple gzip 487), Python's `zlib.crc32` and flate2.
// Helpers outside `#[test]` functions panic on purpose too (clippy.toml
// exempts only the test functions themselves).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use std::io::{Read, Write};

use common::sample;
use fsfast_deflate::gzip::{self, GzipDecoder, GzipEncoder, GzipHeader, MAX_HEADER_STRING};
use fsfast_deflate::{Crc32, Error, Flush, Level, Status, crc32, deflate};
use proptest::prelude::*;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// `gzip -c hello.txt`: FNAME set, MTIME 0x6b2a3846, XFL 0, OS 3.
const NAMED: &str = "1f8b080846382a6b000368656c6c6f2e74787400cb48cdc9c957482bcacf5528c9485528ae2c2e49cd5548afca2ce002004453280d1b000000";
/// `gzip -n -c hello.txt`: no name, MTIME 0.
const UNNAMED: &str = "1f8b0800000000000003cb48cdc9c957482bcacf5528c9485528ae2c2e49cd5548afca2ce002004453280d1b000000";
/// `gzip -9 -c second.txt`: XFL 2.
const SECOND: &str =
    "1f8b080846382a6b02037365636f6e642e747874002b4e4dcecf4b51c84dcd4d4a2de2020036184b0e0e000000";
/// A member with FTEXT, FHCRC, FEXTRA (subfield "AP", 3 bytes "xyz"),
/// FNAME "name.txt" and FCOMMENT "a comment", MTIME 1700000000, XFL 2,
/// OS 3; the CRC16 is `zlib.crc32(header) & 0xffff` from Python and
/// Python's gzip module reads the file.
const FULL: &str = "1f8b081f00f15365020307004150030078797a6e616d652e747874006120636f6d6d656e7400d78c4bccc951c82f28c9cccf4bcc51c8484d4c492d5248cb4ccd4929e60200491a119c1b000000";
const HELLO: &[u8] = b"hello from the system gzip\n";

/// A member with the given ten header bytes around `data`.
fn member(header: [u8; 10], after_header: &[u8], data: &[u8]) -> Vec<u8> {
    let mut m = header.to_vec();
    m.extend_from_slice(after_header);
    m.extend(deflate(data, Level::DEFAULT));
    m.extend(crc32(data).to_le_bytes());
    m.extend((data.len() as u32).to_le_bytes());
    m
}

const PLAIN: [u8; 10] = [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255];

// spec: RFC1952:8:1 RFC1952:8:4 RFC1952:8:6 RFC1952:8:7 RFC1952:8:8 RFC1952:8:9 RFC1952:8:10 RFC1952:8:11 RFC1952:2.3.1:55
// RFC 1952, 8: the CRC. The sample code gives no check values; these are
// Python's zlib.crc32 (zlib 1.3), among them the standard check value
// CBF43926 for "123456789". The CRC of no data is 0: conditioning is
// inside the function.
#[test]
fn crc32_known_values() {
    assert_eq!(crc32(b""), 0);
    assert_eq!(Crc32::new().value(), 0);
    assert_eq!(crc32(b"a"), 0xe8b7_be43);
    assert_eq!(crc32(b"abc"), 0x3524_41c2);
    assert_eq!(crc32(b"Wikipedia"), 0xadaa_c02e);
    assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    assert_eq!(
        crc32(b"The quick brown fox jumps over the lazy dog"),
        0x414f_a339
    );
    let all: Vec<u8> = (0..=255).collect();
    assert_eq!(crc32(&all), 0x2905_8c73);
    assert_eq!(crc32(&[0xff; 5552]), 0x7265_28c1);
    assert_eq!(crc32(&[0xff; 5553]), 0x1311_970e);
    assert_eq!(crc32(&vec![0xff; 100_000]), 0x68c6_cec4);
    let pattern: Vec<u8> = (0..1usize << 20)
        .map(|i| (i * i + (i >> 3)) as u8)
        .collect();
    assert_eq!(crc32(&pattern), 0x0a94_6b8d);
}

// spec: RFC1952:8:5 RFC1952:8:9
// RFC 1952, 8: update_crc "Update a running crc": any split of the input
// gives the CRC of the whole (the fast path takes 8 bytes at a time, so
// every length modulo 8 and every alignment is tried), and it equals the
// byte-at-a-time recurrence of the sample code.
#[test]
fn crc32_is_incremental_and_matches_the_sample_code() {
    // The sample code, bit by bit instead of by table.
    fn reference(data: &[u8]) -> u32 {
        let mut c = 0xffff_ffffu32;
        for &b in data {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xedb8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
        }
        c ^ 0xffff_ffff
    }
    let data = sample(0, 4000, 5);
    for len in 0..70 {
        assert_eq!(crc32(&data[..len]), reference(&data[..len]), "length {len}");
    }
    let whole = reference(&data);
    assert_eq!(crc32(&data), whole);
    for split in [0, 1, 7, 8, 9, 63, 64, 65, 3999, 4000] {
        let mut a = Crc32::new();
        a.update(&data[..split]);
        let mut b = Crc32::from_value(a.value());
        b.update(&data[split..]);
        assert_eq!(b.value(), whole, "split at {split}");
    }
    let mut c = Crc32::new();
    for chunk in data.chunks(3) {
        c.update(chunk);
    }
    assert_eq!(c.value(), whole);
}

// spec: RFC1952:2.3:1 RFC1952:2.3:6 RFC1952:2.3:7 RFC1952:2.3.1:1 RFC1952:2.3.1:2 RFC1952:2.3.1:3 RFC1952:2.3.1:4 RFC1952:2.3.1:5 RFC1952:2.3.1:6 RFC1952:2.3.1:7 RFC1952:2.3.1:8 RFC1952:2.3.1:9 RFC1952:2.3.1:10 RFC1952:2.3.1:11 RFC1952:2.3.1:12 RFC1952:2.3.1:15 RFC1952:2.3.1:17 RFC1952:2.3.1:25 RFC1952:2.3.1:34 RFC1952:2.3.1:53 RFC1952:2.3.1.2:1 RFC1952:2.3.1.2:2 RFC1952:2.3.1.2:3 RFC1952:1.3:1 RFC1952:2.2:1 RFC1952:2.2:2 RFC1952:2.1:1 RFC1952:2.1:3 RFC1952:2.3.1:18 RFC1952:2.3:2 RFC1952:2.3:3 RFC1952:2.3:4 RFC1952:2.3:5 RFC1952:2.3.1:14 RFC1952:2.3.1:23 RFC1952:2.3.1:24 RFC1952:2.3.1:28 RFC1952:2.3.1:36 RFC1952:2.3.1.1:5
// RFC 1952, 2.3: the member the encoder writes: ID1 1F, ID2 8B, CM 8, FLG
// 0 (no optional field, reserved bits zero, FTEXT clear), MTIME 0, XFL 0,
// OS 255 (the defaults of 2.3.1.2), the DEFLATE stream directly after
// these ten bytes, then CRC32 and ISIZE, least significant byte first, and
// nothing after them.
#[test]
fn encoder_writes_the_minimal_member() {
    for input in [&b""[..], b"a", HELLO, &sample(1, 70_000, 6)] {
        for level in [Level::FAST, Level::DEFAULT, Level::BEST] {
            let out = gzip::compress(input, level);
            assert_eq!(out[..10], [0x1f, 0x8b, 0x08, 0, 0, 0, 0, 0, 0, 0xff]);
            let body = deflate(input, level);
            assert_eq!(out.len(), 10 + body.len() + 8);
            assert!(out[10..10 + body.len()] == body);
            let trailer = &out[out.len() - 8..];
            assert_eq!(trailer[..4], crc32(input).to_le_bytes());
            assert_eq!(trailer[4..], (input.len() as u32).to_le_bytes());
        }
    }
    // The empty member's trailer is eight zero bytes.
    assert_eq!(
        gzip::compress(b"", Level::DEFAULT),
        hex("1f8b08000000000000ff03000000000000000000")
    );
    // Written in pieces with flushes, the member is still one member.
    let mut encoder = GzipEncoder::new(Level::DEFAULT);
    let mut out = Vec::new();
    encoder.write(b"one ", &mut out, Flush::Sync).unwrap();
    encoder.write(b"two ", &mut out, Flush::None).unwrap();
    encoder.write(b"three", &mut out, Flush::Finish).unwrap();
    let len = out.len();
    assert_eq!(
        encoder.write(b"four", &mut out, Flush::None),
        Err(Error::Finished)
    );
    assert_eq!(out.len(), len);
    let mut text = String::new();
    flate2::read::GzDecoder::new(&out[..])
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "one two three");
}

// spec: RFC1952:2.1:4 RFC1952:2.3.1:56
// RFC 1952, 2.1: "the decimal number 520 is stored as" 08 02 (least
// significant byte first): ISIZE of a member of 520 bytes.
#[test]
fn isize_of_520_bytes() {
    let out = gzip::compress(&sample(1, 520, 7), Level::DEFAULT);
    assert_eq!(out[out.len() - 4..], [0x08, 0x02, 0x00, 0x00]);
}

// spec: RFC1952:2.3.1:30 RFC1952:2.3.1:31 RFC1952:2.3.1:33 RFC1952:2.3.1:37 RFC1952:2.3.1:42
// RFC 1952, 2.3.1: MTIME (Unix time, least significant byte first) and
// OS are the caller's to set; 3 is Unix.
#[test]
fn encoder_writes_mtime_and_os_when_asked() {
    let mut encoder = GzipEncoder::new(Level::DEFAULT).mtime(1_700_000_000).os(3);
    let mut out = Vec::new();
    encoder.write(HELLO, &mut out, Flush::Finish).unwrap();
    assert_eq!(out[..10], [0x1f, 0x8b, 8, 0, 0x00, 0xf1, 0x53, 0x65, 0, 3]);
    let mut decoder = flate2::read::GzDecoder::new(&out[..]);
    let mut data = Vec::new();
    decoder.read_to_end(&mut data).unwrap();
    assert_eq!(data, HELLO);
    let header = decoder.header().unwrap();
    assert_eq!(header.mtime(), 1_700_000_000);
    assert_eq!(header.operating_system(), 3);
}

// spec: RFC1952:1.4:1 RFC1952:2.3.1:21 RFC1952:2.3.1:35 RFC1952:2.3.1:38 RFC1952:2.3.1.2:4 RFC1952:2.3.1.2:5 RFC1952:2.3.1.2:6 RFC1952:2.3.1:16
// RFC 1952, 1.4: a decompressor accepts every conforming file: here the
// files the system's gzip made, with a file name and without (-n), at -9
// (XFL 2). The header fields are reported; FTEXT and OS change nothing.
#[test]
fn reads_files_of_the_system_gzip() {
    let mut decoder = GzipDecoder::new();
    let mut out = Vec::new();
    let named = hex(NAMED);
    assert_eq!(
        decoder.read(&named, &mut out, usize::MAX).unwrap(),
        (named.len(), Status::Done)
    );
    assert_eq!(out, HELLO);
    assert_eq!(
        *decoder.header(),
        GzipHeader {
            text: false,
            mtime: 0x6b2a_3846,
            extra_flags: 0,
            os: 3,
            extra: None,
            name: Some(b"hello.txt".to_vec()),
            comment: None,
        }
    );
    decoder.finish().unwrap();

    assert_eq!(gzip::decompress(&hex(UNNAMED), 100).unwrap(), HELLO);
    let mut decoder = GzipDecoder::new();
    decoder
        .read(&hex(SECOND), &mut Vec::new(), usize::MAX)
        .unwrap();
    assert_eq!(decoder.header().extra_flags, 2);
    assert_eq!(decoder.header().name.as_deref(), Some(&b"second.txt"[..]));
}

// spec: RFC1952:2.3.1:38 RFC1952:2.3.1:39 RFC1952:2.3.1:40 RFC1952:2.3.1:41 RFC1952:2.3.1:42 RFC1952:2.3.1:43 RFC1952:2.3.1:44 RFC1952:2.3.1:45 RFC1952:2.3.1:46 RFC1952:2.3.1:47 RFC1952:2.3.1:48 RFC1952:2.3.1:49 RFC1952:2.3.1:50 RFC1952:2.3.1:51 RFC1952:2.3.1:52 RFC1952:2.3.1:53 RFC1952:2.3.1.2:6
// RFC 1952, 2.3.1: OS says where the file was made (0 FAT ... 13 Acorn
// RISCOS, 255 unknown) and "a decompressor may ignore FTEXT and OS":
// every value, also the ones without a meaning, is read, reported and
// changes nothing; so does XFL.
#[test]
fn every_os_value_is_read_and_ignored() {
    for os in 0..=255u8 {
        for xfl in [0u8, 2, 4, 0xff] {
            let mut header = PLAIN;
            header[8] = xfl;
            header[9] = os;
            let mut decoder = GzipDecoder::new();
            let mut out = Vec::new();
            decoder
                .read(&member(header, b"", b"data"), &mut out, 10)
                .unwrap();
            decoder.finish().unwrap();
            assert_eq!(out, b"data");
            assert_eq!(
                (decoder.header().os, decoder.header().extra_flags),
                (os, xfl)
            );
        }
    }
}

// spec: RFC1952:2.2:1 RFC1952:2.2:2
// RFC 1952, 2.2: "A gzip file consists of a series of members ... The
// members simply appear one after another in the file": concatenated
// files decode to the concatenated data, in one call or byte by byte.
#[test]
fn reads_concatenated_members() {
    let file = [hex(NAMED), hex(SECOND), hex(UNNAMED)].concat();
    let expected = [HELLO, b"second member\n", HELLO].concat();
    assert_eq!(gzip::decompress(&file, 1000).unwrap(), expected);

    let mut decoder = GzipDecoder::new();
    let mut out = Vec::new();
    for (i, byte) in file.iter().enumerate() {
        let (used, status) = decoder.read(&[*byte], &mut out, usize::MAX).unwrap();
        assert_eq!(used, 1);
        let at_boundary = [
            hex(NAMED).len(),
            hex(NAMED).len() + hex(SECOND).len(),
            file.len(),
        ]
        .contains(&(i + 1));
        assert_eq!(status == Status::Done, at_boundary, "byte {i}");
    }
    assert_eq!(out, expected);
    assert_eq!(decoder.members(), 3);
    decoder.finish().unwrap();
    // flate2 agrees about the file.
    let mut theirs = Vec::new();
    flate2::read::MultiGzDecoder::new(&file[..])
        .read_to_end(&mut theirs)
        .unwrap();
    assert_eq!(theirs, expected);
}

// spec: RFC1952:2.3:2 RFC1952:2.3:3 RFC1952:2.3:4 RFC1952:2.3:5 RFC1952:2.3.1:13 RFC1952:2.3.1:18 RFC1952:2.3.1:19 RFC1952:2.3.1:20 RFC1952:2.3.1:21 RFC1952:2.3.1:26 RFC1952:2.3.1:54 RFC1952:2.3.1.1:1 RFC1952:2.3.1.1:2 RFC1952:2.3.1.1:3 RFC1952:2.3.1.1:6 RFC1952:2.3.1.1:7 RFC1952:2.3.1.2:5
// RFC 1952, 2.3: a member with every optional field, in the order XLEN
// and extra field, name, comment, CRC16. All are read (the decoder "must
// examine FEXTRA/XLEN, FNAME, FCOMMENT and FHCRC"), and the CRC16, the
// low two bytes of the CRC-32 of the header before it, is verified.
#[test]
fn reads_every_optional_header_field() {
    let file = hex(FULL);
    for piece in [file.len(), 1, 2, 3, 7] {
        let mut decoder = GzipDecoder::new();
        let mut out = Vec::new();
        for chunk in file.chunks(piece) {
            decoder.read(chunk, &mut out, usize::MAX).unwrap();
        }
        decoder.finish().unwrap();
        assert_eq!(out, b"all optional header fields\n");
        assert_eq!(
            *decoder.header(),
            GzipHeader {
                text: true,
                mtime: 1_700_000_000,
                extra_flags: 2,
                os: 3,
                // SI1 'A', SI2 'P', LEN 3, data.
                extra: Some(b"AP\x03\x00xyz".to_vec()),
                name: Some(b"name.txt".to_vec()),
                comment: Some(b"a comment".to_vec()),
            }
        );
    }
    // Each single optional field on its own.
    for (flag, field) in [
        (0x04u8, &b"\x05\x00AB\x01\x00z"[..]),
        (0x08, b"n\0"),
        (0x10, b"c\0"),
        (0x04, b"\x00\x00"),
        (0x08, b"\0"),
    ] {
        let mut header = PLAIN;
        header[3] = flag;
        assert_eq!(
            gzip::decompress(&member(header, field, b"x"), 10).unwrap(),
            b"x"
        );
    }
}

// spec: RFC1952:2.3.1:19
// RFC 1952, 2.3.1: "The CRC16 consists of the two least significant bytes
// of the CRC32 for all bytes of the gzip header up to and not including
// the CRC16": a header changed in any byte, or a changed CRC16, fails.
#[test]
fn wrong_header_crc_is_rejected() {
    let good = hex(FULL);
    let header_len = good.iter().rposition(|&b| b == 0xd7).unwrap();
    assert_eq!(good[header_len..header_len + 2], [0xd7, 0x8c]);
    // MTIME, XFL, OS, the extra field (but not XLEN, which moves the
    // fields), name, comment and the CRC16 itself.
    for at in (4..header_len + 2).filter(|at| ![10, 11].contains(at)) {
        let mut bad = good.clone();
        bad[at] ^= 0x20;
        if bad[..header_len].iter().filter(|&&b| b == 0).count()
            != good[..header_len].iter().filter(|&&b| b == 0).count()
        {
            continue; // moved a string terminator: another error
        }
        assert!(
            matches!(
                gzip::decompress(&bad, 100),
                Err(Error::GzipHeaderCrc { .. })
            ),
            "byte {at}"
        );
    }
}

// spec: RFC1952:2.3.1.2:4 RFC1952:2.3.1:1 RFC1952:2.3.1:2 RFC1952:2.3.1:3 RFC1952:2.3.1:4
// RFC 1952, 2.3.1.2: "A compliant decompressor must check ID1, ID2, and
// CM, and provide an error indication if any of these have incorrect
// values."
#[test]
fn wrong_magic_and_method_are_rejected() {
    for (at, value) in [(0, 0x1e), (0, 0x8b), (1, 0x8c), (1, 0x1f)] {
        let mut header = PLAIN;
        header[at] = value;
        assert_eq!(
            gzip::decompress(&member(header, b"", b"x"), 10).unwrap_err(),
            Error::GzipMagic
        );
    }
    for cm in (0..=255u8).filter(|&cm| cm != 8) {
        let mut header = PLAIN;
        header[2] = cm;
        assert_eq!(
            gzip::decompress(&member(header, b"", b"x"), 10).unwrap_err(),
            Error::GzipMethod(cm)
        );
    }
}

// spec: RFC1952:2.3.1.2:7 RFC1952:2.3.1:29 RFC1952:2.3.1:10 RFC1952:2.3.1:11 RFC1952:2.3.1:12
// RFC 1952, 2.3.1.2: "A compliant decompressor must give an error
// indication if any reserved bit is non-zero".
#[test]
fn reserved_flag_bits_are_rejected() {
    for flg in [0x20u8, 0x40, 0x80, 0xe0, 0x21, 0xff] {
        let mut header = PLAIN;
        header[3] = flg;
        assert_eq!(
            gzip::decompress(&member(header, b"", b"x"), 10).unwrap_err(),
            Error::GzipReservedFlags(flg)
        );
    }
    // FTEXT alone is fine and changes nothing.
    let mut header = PLAIN;
    header[3] = 0x01;
    assert_eq!(
        gzip::decompress(&member(header, b"", b"x"), 10).unwrap(),
        b"x"
    );
}

// spec: RFC1952:4:1 RFC1951:6:1 RFC1952:2.3.1:55 RFC1952:2.3.1:56
// RFC 1952, 4, and RFC 1951, 6: "provide some means of validating the
// integrity of the compressed data": CRC32 and ISIZE are checked; any
// change of either, or of the data under them, is an error.
#[test]
fn wrong_crc32_and_isize_are_rejected() {
    let good = hex(UNNAMED);
    let n = good.len();
    for at in n - 8..n - 4 {
        let mut bad = good.clone();
        bad[at] ^= 0x80;
        assert!(matches!(
            gzip::decompress(&bad, 100).unwrap_err(),
            Error::Crc32Mismatch { computed, .. } if computed == crc32(HELLO)
        ));
    }
    for at in n - 4..n {
        let mut bad = good.clone();
        bad[at] ^= 0x01;
        assert!(matches!(
            gzip::decompress(&bad, 100).unwrap_err(),
            Error::SizeMismatch { computed: 27, .. }
        ));
    }
    // Other data of the same length under the old CRC.
    let mut bad = member(PLAIN, b"", b"hellp");
    let n = bad.len();
    bad[n - 8..n - 4].copy_from_slice(&crc32(b"hello").to_le_bytes());
    assert_eq!(
        gzip::decompress(&bad, 100).unwrap_err(),
        Error::Crc32Mismatch {
            stored: crc32(b"hello"),
            computed: crc32(b"hellp")
        }
    );
}

// spec: none
// Zero bytes after a member are padding, not garbage: tar pads its output
// to a multiple of the block size, and a tape or block device gives the
// file back with it. RFC 1952 has no padding (2.2: "no additional
// information before, between, or after them"); the expectations are those
// of the tools. gzip(1), GNU: "decompression OK, trailing zero bytes
// ignored" (the gzip FAQ's advice for tapes, https://www.gzip.org/#faq8).
// CPython's gzip module skips zero bytes after every member and then reads
// on. Verified with Python 3.15.3 on this machine, `a = gzip.compress(b"hi")`
// and `b = gzip.compress(b"there")`, for gzip.decompress and GzipFile.read:
//
//   a + 512 zeros, a + 1 zero          -> b"hi"
//   a + 5 zeros + b, a + 1 zero + b    -> b"hithere"
//   a + 5 zeros + b + 7 zeros          -> b"hithere"
//   a + 5 zeros + b"xyz..."            -> BadGzipFile (not a gzip file)
//   a + 5 zeros + b[:5]                -> EOFError
//   5 zeros + a, zeros alone           -> BadGzipFile
//
// (Where the two tools differ, zeros between two members, we do what
// CPython does and read the second member: GNU gzip stops with "trailing
// garbage ignored" and drops it, which for us would be an error.)
#[test]
fn zero_padding_after_a_member_is_skipped() {
    let a = gzip::compress(b"hi", Level::DEFAULT);
    let b = gzip::compress(b"there", Level::DEFAULT);
    let z = |n: usize| vec![0u8; n];
    let cat = |parts: &[&[u8]]| parts.concat();
    let accepted: [(Vec<u8>, &[u8], u64); 5] = [
        (cat(&[&a, &z(512)]), b"hi", 1),
        (cat(&[&a, &z(1)]), b"hi", 1),
        (cat(&[&a, &z(5), &b]), b"hithere", 2),
        (cat(&[&a, &z(1), &b]), b"hithere", 2),
        (cat(&[&a, &z(5), &b, &z(7)]), b"hithere", 2),
    ];
    for (file, expected, members) in &accepted {
        assert_eq!(&gzip::decompress(file, 100).unwrap(), expected);
        // Byte by byte: the zeros arrive one per call, and every call that
        // ends after a member or inside its padding is `Done`.
        let mut decoder = GzipDecoder::new();
        let mut out = Vec::new();
        for (i, byte) in file.iter().enumerate() {
            let (used, status) = decoder.read(&[*byte], &mut out, usize::MAX).unwrap();
            assert_eq!(used, 1, "byte {i}");
            // In the padding after the first member.
            if i + 1 >= a.len() && file[a.len()..=i].iter().all(|&b| b == 0) {
                assert_eq!(status, Status::Done, "byte {i}");
            }
        }
        assert_eq!(&out, expected);
        assert_eq!(decoder.members(), *members);
        decoder.finish().unwrap();
        // Split inside the padding, with the next member in the same call
        // as the rest of the zeros.
        let cut = a.len() + 1;
        let mut decoder = GzipDecoder::new();
        let mut out = Vec::new();
        let (used, status) = decoder.read(&file[..cut], &mut out, usize::MAX).unwrap();
        assert_eq!((used, status), (cut, Status::Done));
        let (used, status) = decoder.read(&file[cut..], &mut out, usize::MAX).unwrap();
        assert_eq!((used, status), (file.len() - cut, Status::Done));
        assert_eq!(&out, expected);
        decoder.finish().unwrap();
    }

    // What follows the zeros must be a member.
    let garbage = b"xyz, and no member";
    for file in [
        cat(&[&a, &z(5), garbage]),
        cat(&[&a, garbage]),
        cat(&[&a, &z(5), &b, &z(3), garbage]),
    ] {
        assert_eq!(gzip::decompress(&file, 100).unwrap_err(), Error::GzipMagic);
    }
    // The same when the zeros and the garbage come in different calls: the
    // error is found in the call that brings the garbage, and it sticks.
    let mut decoder = GzipDecoder::new();
    let mut out = Vec::new();
    decoder.read(&a, &mut out, 100).unwrap();
    for _ in 0..3 {
        assert_eq!(
            decoder.read(&[0, 0], &mut out, 100).unwrap(),
            (2, Status::Done)
        );
    }
    assert_eq!(
        decoder.read(garbage, &mut out, 100).unwrap_err(),
        Error::GzipMagic
    );
    assert_eq!(decoder.finish().unwrap_err(), Error::GzipMagic);
    assert_eq!(out, b"hi");
    // A member cut short after padding is a truncated file.
    assert_eq!(
        gzip::decompress(&cat(&[&a, &z(5), &b[..5]]), 100).unwrap_err(),
        Error::UnexpectedEof
    );
    assert_eq!(
        gzip::decompress(&cat(&[&a, &z(5), &b[..b.len() - 1]]), 100).unwrap_err(),
        Error::UnexpectedEof
    );
    // Padding is what follows a member: zeros before the first one, or
    // alone, are not a gzip file.
    assert_eq!(
        gzip::decompress(&cat(&[&z(5), &a]), 100).unwrap_err(),
        Error::GzipMagic
    );
    assert_eq!(
        gzip::decompress(&z(512), 100).unwrap_err(),
        Error::GzipMagic
    );
    let mut decoder = GzipDecoder::new();
    assert_eq!(
        decoder.read(&z(3), &mut Vec::new(), 100).unwrap(),
        (3, Status::NeedInput)
    );
    assert_eq!(decoder.finish().unwrap_err(), Error::UnexpectedEof);
    // The output limit is not spent on padding.
    assert_eq!(gzip::decompress(&cat(&[&a, &z(512)]), 2).unwrap(), b"hi");
}

// spec: RFC1952:2.2:2
// RFC 1952, 2.2: members follow each other "with no additional
// information before, between, or after them": bytes that are not a
// member are an error (except zero bytes, which the tools take as padding
// and so do we), and so is a file that ends inside a member or has no
// member at all.
#[test]
fn garbage_and_truncation_are_rejected() {
    let good = hex(FULL);
    let mut bad = good.clone();
    bad.extend_from_slice(b"garbage after the member");
    assert_eq!(gzip::decompress(&bad, 100).unwrap_err(), Error::GzipMagic);
    // One byte that is not zero (zeros are padding: see
    // `zero_padding_after_a_member_is_skipped`) is the start of a member
    // that the file ends in.
    let mut bad = good.clone();
    bad.push(0x1f);
    assert_eq!(
        gzip::decompress(&bad, 100).unwrap_err(),
        Error::UnexpectedEof
    );

    assert_eq!(
        gzip::decompress(b"", 100).unwrap_err(),
        Error::UnexpectedEof
    );
    for cut in 1..good.len() {
        assert_eq!(
            gzip::decompress(&good[..cut], 100).unwrap_err(),
            Error::UnexpectedEof,
            "cut at {cut}"
        );
    }
    let two = [hex(NAMED), hex(SECOND)].concat();
    for cut in hex(NAMED).len() + 1..two.len() {
        assert_eq!(
            gzip::decompress(&two[..cut], 100).unwrap_err(),
            Error::UnexpectedEof
        );
    }
}

// spec: none
// RFC 1952 sets no limit on the length of the name and the comment; ours
// is MAX_HEADER_STRING (65535, the format's own limit for the extra
// field), so that a file cannot make the reader hold a header of any
// size. At the limit the string is read, one byte more is an error, also
// when it arrives in pieces.
#[test]
fn header_strings_are_limited() {
    for flag in [0x08u8, 0x10] {
        let mut header = PLAIN;
        header[3] = flag;
        let mut field = vec![b'n'; MAX_HEADER_STRING];
        field.push(0);
        let file = member(header, &field, b"x");
        let mut decoder = GzipDecoder::new();
        let mut out = Vec::new();
        for chunk in file.chunks(1000) {
            decoder.read(chunk, &mut out, 10).unwrap();
        }
        decoder.finish().unwrap();
        assert_eq!(out, b"x");
        let h = decoder.header();
        let read = if flag == 0x08 { &h.name } else { &h.comment };
        assert_eq!(read.as_ref().unwrap().len(), MAX_HEADER_STRING);

        field.insert(0, b'n');
        let file = member(header, &field, b"x");
        assert_eq!(
            gzip::decompress(&file, 10).unwrap_err(),
            Error::GzipHeaderTooLong
        );
        let mut decoder = GzipDecoder::new();
        let result: Result<Vec<_>, _> = file
            .chunks(1000)
            .map(|chunk| decoder.read(chunk, &mut Vec::new(), 10))
            .collect();
        assert_eq!(result.unwrap_err(), Error::GzipHeaderTooLong);
    }
    // The extra field at the largest XLEN.
    let mut header = PLAIN;
    header[3] = 0x04;
    let mut field = vec![0xff, 0xff];
    field.extend(vec![b'e'; 65_535]);
    assert_eq!(
        gzip::decompress(&member(header, &field, b"x"), 10).unwrap(),
        b"x"
    );
}

// spec: RFC1950:1.1:1
// Bounded storage: the output limit covers all members of a file
// together.
#[test]
fn output_limit_covers_all_members() {
    let one = gzip::compress(&vec![b'z'; 50_000], Level::DEFAULT);
    let file = [one.clone(), one].concat();
    assert_eq!(gzip::decompress(&file, 100_000).unwrap().len(), 100_000);
    assert_eq!(
        gzip::decompress(&file, 99_999).unwrap_err(),
        Error::OutputLimit { limit: 99_999 }
    );
    // Streaming with a small buffer never exceeds it.
    let mut decoder = GzipDecoder::new();
    let mut rest = &file[..];
    let mut total = 0;
    loop {
        let mut out = Vec::new();
        let (used, status) = decoder.read(rest, &mut out, 4096).unwrap();
        assert!(out.len() <= 4096);
        total += out.len();
        rest = &rest[used..];
        if status == Status::Done {
            break;
        }
        assert_eq!(status, Status::OutputFull);
    }
    assert_eq!(total, 100_000);
}

fn data() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        (0u8..5, 0usize..100_000, any::<u64>()).prop_map(|(k, n, s)| sample(k, n, s)),
        proptest::collection::vec(any::<u8>(), 0..300),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: common::cases(32), ..ProptestConfig::default() })]

    // spec: RFC1952:1.4:1 RFC1952:2.3.1:22 RFC1952:2.3.1:27 RFC1952:2.3.1:35 RFC1952:2.3.1:36
    // RFC 1952, 1.4: we read what a compliant compressor (flate2's
    // GzBuilder, with a name, a comment and an extra field in any
    // combination, Latin-1 bytes included) writes, in pieces of any size.
    #[test]
    fn reads_what_flate2_writes(
        input in data(),
        level in 0u32..=9,
        name in proptest::option::of(proptest::collection::vec(1u8..=255, 0..40)),
        comment in proptest::option::of(proptest::collection::vec(1u8..=255, 0..40)),
        extra in proptest::option::of(proptest::collection::vec(any::<u8>(), 0..40)),
        mtime in any::<u32>(),
        piece in 1usize..3000,
    ) {
        let mut builder = flate2::GzBuilder::new().mtime(mtime);
        if let Some(name) = &name { builder = builder.filename(name.clone()); }
        if let Some(comment) = &comment { builder = builder.comment(comment.clone()); }
        if let Some(extra) = &extra { builder = builder.extra(extra.clone()); }
        let mut e = builder.write(Vec::new(), flate2::Compression::new(level));
        e.write_all(&input).unwrap();
        let file = e.finish().unwrap();

        let mut decoder = GzipDecoder::new();
        let mut out = Vec::new();
        for chunk in file.chunks(piece) {
            let (used, _) = decoder.read(chunk, &mut out, usize::MAX).unwrap();
            prop_assert_eq!(used, chunk.len());
        }
        decoder.finish().unwrap();
        prop_assert!(out == input);
        let header = decoder.header();
        prop_assert_eq!(header.mtime, mtime);
        // flate2 sets XFL as the text says: 2 at its best level, 4 at its
        // fastest, else 0.
        let xfl = if level >= 9 { 2 } else if level <= 1 { 4 } else { 0 };
        prop_assert_eq!(header.extra_flags, xfl);
        prop_assert_eq!(&header.name, &name);
        prop_assert_eq!(&header.comment, &comment);
        prop_assert_eq!(&header.extra, &extra);
    }

    // spec: RFC1952:1.4:2 RFC1952:2.3.1.2:1
    // RFC 1952, 1.4 and 2.3.1.2: what we write is read by a compliant
    // decompressor, which checks ID1, ID2, CM, CRC32 and ISIZE.
    #[test]
    fn flate2_reads_what_we_write(input in data(), level in 1u8..=9, piece in 1usize..50_000) {
        let mut encoder = GzipEncoder::new(Level::new(level).unwrap());
        let mut file = Vec::new();
        for chunk in input.chunks(piece) {
            encoder.write(chunk, &mut file, Flush::None).unwrap();
        }
        encoder.write(&[], &mut file, Flush::Finish).unwrap();
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(&file[..]).read_to_end(&mut out).unwrap();
        prop_assert!(out == input);
        prop_assert!(gzip::decompress(&file, input.len()).unwrap() == input);
    }
}
