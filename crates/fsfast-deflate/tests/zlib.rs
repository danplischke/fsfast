//! The zlib container (RFC 1950) and Adler-32, against the bytes of the
//! real zlib (made with Python's `zlib` module, zlib 1.3) and against
//! flate2.
// Helpers outside `#[test]` functions panic on purpose too (clippy.toml
// exempts only the test functions themselves).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use std::io::{Read, Write};

use common::{flate2_deflate, sample};
use fsfast_deflate::zlib::{self, ZlibDecoder, ZlibEncoder};
use fsfast_deflate::{Adler32, Error, Flush, Level, Status, adler32, deflate};
use proptest::prelude::*;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// A header with these fields and the FCHECK that makes it valid.
fn header(cm: u8, cinfo: u8, fdict: bool, flevel: u8) -> [u8; 2] {
    let cmf = (cinfo << 4) | cm;
    let flg = (flevel << 6) | (u8::from(fdict) << 5);
    let rem = (u16::from(cmf) * 256 + u16::from(flg)) % 31;
    [cmf, flg + ((31 - rem) % 31) as u8]
}

/// A zlib stream with the given header around `data`.
fn stream(header: [u8; 2], data: &[u8]) -> Vec<u8> {
    let mut s = header.to_vec();
    s.extend(deflate(data, Level::DEFAULT));
    s.extend(adler32(data).to_be_bytes());
    s
}

// spec: RFC1950:8.2:1 RFC1950:8.2:2 RFC1950:9:2 RFC1950:9:3 RFC1950:9:4 RFC1950:9:5 RFC1950:9:6 RFC1950:9:7 RFC1950:9:8 RFC1950:9:9 RFC1950:2.2:29 RFC1950:2.2:30 RFC1950:2.2:31
// RFC 1950, 8.2 and 9: Adler-32. The values are those of Python's
// zlib.adler32 (zlib 1.3); 5552 and 5553 bytes of 0xFF sit on both sides
// of the point where the sums must be reduced, 100 000 of them far beyond.
#[test]
fn adler32_known_values() {
    assert_eq!(adler32(b""), 0x0000_0001);
    assert_eq!(adler32(b"a"), 0x0062_0062);
    assert_eq!(adler32(b"abc"), 0x024d_0127);
    assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
    assert_eq!(adler32(b"123456789"), 0x091e_01de);
    let all: Vec<u8> = (0..=255).collect();
    assert_eq!(adler32(&all), 0xadf6_7f81);
    assert_eq!(adler32(&[0xff; 5552]), 0xf18f_9b8c);
    assert_eq!(adler32(&[0xff; 5553]), 0x8e29_9c8b);
    assert_eq!(adler32(&vec![0xff; 100_000]), 0x149a_302c);
    let pattern: Vec<u8> = (0..1usize << 20)
        .map(|i| (i * i + (i >> 3)) as u8)
        .collect();
    assert_eq!(adler32(&pattern), 0x27e6_7789);

    // "If the bytes are a, b, c, the second sum is 3a + 2b + c + 3."
    let (a, b, c) = (7u32, 11, 200);
    let value = adler32(&[a as u8, b as u8, c as u8]);
    assert_eq!(value >> 16, 3 * a + 2 * b + c + 3);
    assert_eq!(value & 0xffff, a + b + c + 1);
}

// spec: RFC1950:9:9 RFC1950:9:4 RFC1950:9:5
// RFC 1950, 9: update_adler32 continues from a running value: any split
// of the input gives the checksum of the whole, also across the reduction
// point, and a value can be taken apart into its sums and continued.
#[test]
fn adler32_is_incremental() {
    let data = sample(0, 50_000, 3);
    let whole = adler32(&data);
    for split in [0, 1, 2, 5551, 5552, 5553, 11_104, 49_999, 50_000] {
        let mut a = Adler32::new();
        a.update(&data[..split]);
        let mut b = Adler32::from_value(a.value());
        b.update(&data[split..]);
        assert_eq!(b.value(), whole, "split at {split}");
    }
    let mut a = Adler32::new();
    for chunk in data.chunks(7) {
        a.update(chunk);
    }
    assert_eq!(a.value(), whole);
}

// spec: RFC1950:2.2:1 RFC1950:2.2:4 RFC1950:2.2:5 RFC1950:2.2:6 RFC1950:2.2:7 RFC1950:2.2:9 RFC1950:2.2:12 RFC1950:2.2:14 RFC1950:2.2:15 RFC1950:2.2:21 RFC1950:2.2:22 RFC1950:2.2:23 RFC1950:2.2:24 RFC1950:2.3:1 RFC1950:2.3:3 RFC1950:2.3:4 RFC1950:2.1:1 RFC1950:2.2:26
// RFC 1950, 2.2: CMF is CM 8 with CINFO 7, FLG has FLEVEL, no FDICT and
// the FCHECK that makes CMF*256 + FLG a multiple of 31. The four headers
// are the ones zlib writes for the same levels: 78 01, 78 5E, 78 9C,
// 78 DA.
#[test]
fn encoder_writes_zlibs_headers() {
    for (level, expected) in [
        (1, [0x78, 0x01]),
        (2, [0x78, 0x5e]),
        (5, [0x78, 0x5e]),
        (6, [0x78, 0x9c]),
        (7, [0x78, 0xda]),
        (9, [0x78, 0xda]),
    ] {
        let out = zlib::compress(b"header", Level::new(level).unwrap());
        assert_eq!(out[..2], expected);
        let (cmf, flg) = (out[0], out[1]);
        assert_eq!(cmf & 0x0f, 8, "CM");
        assert_eq!(cmf >> 4, 7, "CINFO");
        assert_eq!(flg & 0x20, 0, "FDICT");
        assert_eq!((u32::from(cmf) * 256 + u32::from(flg)) % 31, 0);
        assert_eq!(header(8, 7, false, flg >> 6), expected);
    }
    // The whole stream for "a" is zlib's, byte for byte.
    assert_eq!(
        zlib::compress(b"a", Level::DEFAULT),
        hex("789c4b040000620062")
    );
}

// spec: RFC1950:2.2:28 RFC1950:2.2:32 RFC1950:2.1:3 RFC1950:2.1:4
// RFC 1950, 2.2: ADLER32 follows the compressed data, most significant
// byte first. For the bytes FF FF 09 the first sum is 520, which the text
// says "is stored as" 02 08: the last two bytes of the stream.
#[test]
fn trailer_is_big_endian() {
    let data = [0xff, 0xff, 0x09];
    let out = zlib::compress(&data, Level::DEFAULT);
    assert_eq!(out[out.len() - 2..], [0x02, 0x08]);
    assert_eq!(out[out.len() - 4..], adler32(&data).to_be_bytes());
    assert_eq!(
        zlib::decompress(&out, 3).unwrap(),
        (data.to_vec(), out.len())
    );

    let out = zlib::compress(b"Wikipedia", Level::DEFAULT);
    assert_eq!(out[out.len() - 4..], [0x11, 0xe6, 0x03, 0x98]);
}

// spec: RFC1950:1.4:1 RFC1950:2.2:9 RFC1950:2.2:25 RFC1950:2.3:9
// RFC 1950, 1.4: a decompressor accepts every conforming stream. Streams
// of the real zlib for each window size (CINFO 1 to 7, Python:
// compressobj(6, DEFLATED, wbits) for wbits 9..15) and a hand-made header
// for CINFO 0; FLEVEL may be anything and is ignored.
#[test]
fn reads_every_window_size_and_level_flag() {
    for s in [
        "18954b4c4a4e042300113d0373",
        "28914b4c4a4e042300113d0373",
        "388d4b4c4a4e042300113d0373",
        "48894b4c4a4e042300113d0373",
        "58854b4c4a4e042300113d0373",
        "68814b4c4a4e042300113d0373",
        "789c4b4c4a4e042300113d0373",
    ] {
        let s = hex(s);
        assert_eq!(
            zlib::decompress(&s, 100).unwrap(),
            (b"abcabcabc".to_vec(), s.len())
        );
    }
    assert_eq!(
        zlib::decompress(&hex("78dacb48cdc9c9d751c8c0a4b8008555093f"), 100)
            .unwrap()
            .0,
        b"hello, hello, hello, hello\n"
    );
    for cinfo in 0..=7 {
        for flevel in 0..=3 {
            let s = stream(header(8, cinfo, false, flevel), b"window");
            assert_eq!(zlib::decompress(&s, 100).unwrap().0, b"window");
        }
    }
}

// spec: RFC1950:2.3:5 RFC1950:2.2:15 RFC1950:2.2:12
// RFC 1950, 2.3: "A compliant decompressor must check CMF, FLG, and
// ADLER32, and provide an error indication if any of these have incorrect
// values": every FCHECK but the right one is rejected.
#[test]
fn wrong_fcheck_is_rejected() {
    let good = header(8, 7, false, 2);
    assert_eq!(good, [0x78, 0x9c]);
    for fcheck in 0..32u8 {
        let flg = (good[1] & 0xe0) | fcheck;
        let result = zlib::decompress(&stream([good[0], flg], b"x"), 10);
        if flg == good[1] {
            assert_eq!(result.unwrap().0, b"x");
        } else {
            assert_eq!(result.unwrap_err(), Error::ZlibHeaderCheck);
        }
    }
}

// spec: RFC1950:2.3:6 RFC1950:2.3:7 RFC1950:2.2:8 RFC1950:2.2:10
// RFC 1950, 2.3: "must give an error indication if CM is not one of the
// values defined in this specification (only the value 8 is permitted in
// this version)"; 2.2: "Values of CINFO above 7 are not allowed".
#[test]
fn other_methods_and_windows_are_rejected() {
    for cm in (0..16u8).filter(|&cm| cm != 8) {
        assert_eq!(
            zlib::decompress(&stream(header(cm, 7, false, 2), b"x"), 10).unwrap_err(),
            Error::ZlibMethod(cm)
        );
    }
    for cinfo in 8..16u8 {
        assert_eq!(
            zlib::decompress(&stream(header(8, cinfo, false, 2), b"x"), 10).unwrap_err(),
            Error::ZlibWindow(cinfo)
        );
    }
}

// spec: RFC1950:2.3:8 RFC1950:2.3:11 RFC1950:2.2:2 RFC1950:2.2:13 RFC1950:2.2:16 RFC1950:2.3:2 RFC1950:2.3:10
// RFC 1950, 2.3: "must give an error indication if FDICT is set and
// DICTID is not the identifier of a known preset dictionary". We know
// none, so FDICT is always an error, before the DICTID is even read. The
// stream is the real zlib's with a dictionary (Python:
// compressobj(zdict=b"hello")).
#[test]
fn preset_dictionary_is_rejected() {
    let mut s = header(8, 7, true, 2).to_vec();
    s.extend(adler32(b"hello").to_be_bytes());
    s.extend(deflate(b"x", Level::DEFAULT));
    s.extend(adler32(b"x").to_be_bytes());
    assert_eq!(s[..2], [0x78, 0xbb], "what zlib writes with a dictionary");
    assert_eq!(
        zlib::decompress(&s, 10).unwrap_err(),
        Error::ZlibPresetDictionary
    );
    // Known after two bytes.
    let mut decoder = ZlibDecoder::new();
    assert_eq!(
        decoder.read(&s[..2], &mut Vec::new(), 10).unwrap_err(),
        Error::ZlibPresetDictionary
    );
}

// spec: RFC1950:2.3:5 RFC1950:5:1 RFC1950:2.2:28
// RFC 1950, 2.3 and 5: the ADLER32 value is checked; a stream whose data
// or checksum was changed is an error although its DEFLATE part is valid.
#[test]
fn wrong_adler32_is_rejected() {
    let good = zlib::compress(b"checksum", Level::DEFAULT);
    for byte in 1..=4 {
        let mut bad = good.clone();
        let at = bad.len() - byte;
        bad[at] ^= 0x01;
        assert!(matches!(
            zlib::decompress(&bad, 100).unwrap_err(),
            Error::Adler32Mismatch { computed, .. } if computed == adler32(b"checksum")
        ));
    }
    // Other data under the same checksum.
    let mut s = header(8, 7, false, 2).to_vec();
    s.extend(deflate(b"chexksum", Level::DEFAULT));
    s.extend(adler32(b"checksum").to_be_bytes());
    assert_eq!(
        zlib::decompress(&s, 100).unwrap_err(),
        Error::Adler32Mismatch {
            stored: adler32(b"checksum"),
            computed: adler32(b"chexksum")
        }
    );
}

// spec: RFC1950:2.2:3
// RFC 1950, 2.2: "Any data which may appear after ADLER32 are not part of
// the zlib stream": they are left with the caller.
#[test]
fn data_after_the_trailer_is_not_consumed() {
    let mut s = zlib::compress(b"first", Level::DEFAULT);
    let len = s.len();
    s.extend_from_slice(b"not zlib");
    assert_eq!(zlib::decompress(&s, 100).unwrap(), (b"first".to_vec(), len));

    let mut decoder = ZlibDecoder::new();
    let mut out = Vec::new();
    assert_eq!(
        decoder.read(&s, &mut out, 100).unwrap(),
        (len, Status::Done)
    );
    assert!(decoder.is_done());
    assert_eq!(
        decoder.read(b"more", &mut out, 100).unwrap(),
        (0, Status::Done)
    );
    assert_eq!(out, b"first");
}

// spec: none
// Truncation is not a case RFC 1950 names: every proper prefix of a
// stream (inside the header, the data and the trailer) needs more input.
#[test]
fn every_truncation_is_detected() {
    let data = sample(1, 3000, 4);
    let s = zlib::compress(&data, Level::DEFAULT);
    for cut in 0..s.len() {
        assert_eq!(
            zlib::decompress(&s[..cut], usize::MAX).unwrap_err(),
            Error::UnexpectedEof,
            "cut at {cut}"
        );
    }
}

// spec: RFC1950:1.1:1
// RFC 1950, 1.1: bounded intermediate storage: the limit on the output
// applies to the container as to the raw stream.
#[test]
fn output_limit_is_exact() {
    let data = vec![0u8; 100_000];
    let s = zlib::compress(&data, Level::DEFAULT);
    assert!(s.len() < 200, "a bomb: {} bytes", s.len());
    assert!(zlib::decompress(&s, 100_000).unwrap().0 == data);
    assert_eq!(
        zlib::decompress(&s, 99_999).unwrap_err(),
        Error::OutputLimit { limit: 99_999 }
    );
}

fn data() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        (0u8..5, 0usize..100_000, any::<u64>()).prop_map(|(k, n, s)| sample(k, n, s)),
        proptest::collection::vec(any::<u8>(), 0..300),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: common::cases(32), ..ProptestConfig::default() })]

    // spec: RFC1950:1.4:1 RFC1950:2.3:5
    // RFC 1950, 1.4: we read what a compliant compressor (flate2) writes
    // at every level, in pieces of any size.
    #[test]
    fn reads_what_flate2_writes(input in data(), level in 0u32..=9, piece in 1usize..3000) {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(level));
        e.write_all(&input).unwrap();
        let s = e.finish().unwrap();
        let mut decoder = ZlibDecoder::new();
        let mut out = Vec::new();
        let mut last = Status::NeedInput;
        for chunk in s.chunks(piece) {
            let (used, status) = decoder.read(chunk, &mut out, usize::MAX).unwrap();
            prop_assert_eq!(used, chunk.len());
            last = status;
        }
        prop_assert_eq!(last, Status::Done);
        prop_assert!(out == input);
    }

    // spec: RFC1950:1.4:2 RFC1950:2.3:1
    // RFC 1950, 1.4 and 2.3: what we write is read by a compliant
    // decompressor, which checks CMF, FLG and ADLER32.
    #[test]
    fn flate2_reads_what_we_write(input in data(), level in 1u8..=9, piece in 1usize..50_000) {
        let mut encoder = ZlibEncoder::new(Level::new(level).unwrap());
        let mut s = Vec::new();
        for chunk in input.chunks(piece) {
            encoder.write(chunk, &mut s, Flush::None).unwrap();
        }
        encoder.write(&[], &mut s, Flush::Finish).unwrap();
        let mut out = Vec::new();
        flate2::read::ZlibDecoder::new(&s[..]).read_to_end(&mut out).unwrap();
        prop_assert!(out == input);
        prop_assert_eq!(&s[s.len() - 4..], &adler32(&input).to_be_bytes()[..]);
        // The DEFLATE part is the same as without the container.
        prop_assert!(common::flate2_inflate(&s[2..s.len() - 4]).unwrap() == input);
    }
}

// spec: none
// Sanity of the helper used above against flate2's raw encoder.
#[test]
fn helper_stream_is_valid_for_flate2() {
    let s = stream(header(8, 7, false, 2), b"helper");
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(&s[..])
        .read_to_end(&mut out)
        .unwrap();
    assert_eq!(out, b"helper");
    assert!(!flate2_deflate(b"helper", 6).is_empty());
}
