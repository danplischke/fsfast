//! The SSH packet compression (RFC 4253, 6.2) against the real zlib's
//! partial flush (what OpenSSH sends; bytes made with Python's `zlib`
//! module) and against flate2 in both directions (what russh uses).
// Helpers outside `#[test]` functions panic on purpose too (clippy.toml
// exempts only the test functions themselves).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use common::sample;
use fsfast_deflate::ssh::{SshCompressor, SshDecompressor};
use fsfast_deflate::{Error, Level, zlib};
use proptest::prelude::*;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// Packets with repeats inside and between them, of the sizes SSH has.
fn packets(seed: u64, count: usize) -> Vec<Vec<u8>> {
    let mut rng = common::Rng(seed | 1);
    (0..count)
        .map(|i| {
            let n = match rng.below(6) {
                0 => 0,
                1 => 1 + rng.below(20),
                2 => 32_768 + rng.below(100),
                _ => rng.below(3000),
            };
            sample((i % 5) as u8, n, seed.wrapping_add((i / 3) as u64))
        })
        .collect()
}

// spec: RFC4253:6.2:10 RFC4253:6.2:12 RFC4253:6.2:13 RFC4253:6.2:14
// RFC 4253, 6.2: one zlib stream (RFC 1950 header, RFC 1951 blocks) with
// "only a partial flush being performed at the end of each packet". The
// packets are those of zlib 1.3 with Z_PARTIAL_FLUSH, as OpenSSH's
// compress_buffer() makes them (Python: c = zlib.compressobj(6); then per
// packet c.compress(p) + c.flush(zlib.Z_PARTIAL_FLUSH)). A partial flush
// ends with an empty fixed-code block, not on a byte boundary: the third
// packet, which is empty, is the single byte 02, and the last bits of a
// packet's blocks can arrive with the next packet. Each packet decodes
// when it arrives.
#[test]
fn reads_zlibs_partial_flush_packets() {
    let packets: [(&[u8], &str); 4] = [
        (
            b"SSH-packet-one: hello hello hello hello",
            "789c0a0ef6d02d484cce4e2dd1cdcf4bb552c848cdc9c9c7240102",
        ),
        (
            b"SSH-packet-two: hello hello hello hello",
            "2818a1aca43c1fa7328000",
        ),
        (b"", "02"),
        (b"x", "a80220"),
    ];
    let mut decompressor = SshDecompressor::new();
    for (payload, compressed) in packets {
        let mut out = Vec::new();
        decompressor
            .decompress(&hex(compressed), &mut out, 35_000)
            .unwrap();
        assert_eq!(out, payload);
    }
}

// spec: RFC4253:6.2:13 RFC4253:6.2:14
// RFC 4253, 6.2: the same stream with zlib's Z_SYNC_FLUSH, where the
// empty block is a stored one (Python: c.flush(zlib.Z_SYNC_FLUSH)).
#[test]
fn reads_zlibs_sync_flush_packets() {
    let mut decompressor = SshDecompressor::new();
    for (payload, compressed) in [
        (
            &b"SSH-packet-one: hello hello hello hello"[..],
            "789c0a0ef6d02d484cce4e2dd1cdcf4bb552c848cdc9c9c72401000000ffff",
        ),
        (
            b"SSH-packet-two: hello hello hello hello",
            "0a46282b29cfc7a90c000000ffff",
        ),
    ] {
        let mut out = Vec::new();
        decompressor
            .decompress(&hex(compressed), &mut out, 35_000)
            .unwrap();
        assert_eq!(out, payload);
    }
}

// spec: RFC4253:6.2:10 RFC4253:6.2:12 RFC4253:6.2:13 RFC4253:6.2:14 RFC1950:2.3:4
// RFC 4253, 6.2: what the compressor writes: the zlib header before the
// first packet only, every packet ended by a flush (the empty stored
// block, so each ends with 00 00 FF FF on a byte boundary), never a final
// block or an ADLER32.
#[test]
fn compressor_writes_one_flushed_stream() {
    let mut compressor = SshCompressor::new(Level::DEFAULT);
    let mut first = Vec::new();
    compressor.compress(b"first packet", &mut first).unwrap();
    assert_eq!(first[..2], [0x78, 0x9c]);
    assert!(first.ends_with(&[0x00, 0x00, 0xff, 0xff]));
    let mut second = Vec::new();
    compressor.compress(b"second packet", &mut second).unwrap();
    assert_ne!(second[..2], [0x78, 0x9c]);
    assert!(second.ends_with(&[0x00, 0x00, 0xff, 0xff]));
    let mut empty = Vec::new();
    compressor.compress(b"", &mut empty).unwrap();
    assert_eq!(empty, [0x00, 0x00, 0x00, 0xff, 0xff]);

    // The stream is not finished: as a zlib stream it is truncated, with
    // all the data delivered.
    let stream = [first, second, empty].concat();
    assert_eq!(
        zlib::decompress(&stream, 1000).unwrap_err(),
        Error::UnexpectedEof
    );
    let mut theirs = flate2::Decompress::new(true);
    let mut out = Vec::with_capacity(100);
    let status = theirs
        .decompress_vec(&stream, &mut out, flate2::FlushDecompress::Sync)
        .unwrap();
    assert_eq!(out, b"first packetsecond packet");
    assert_ne!(status, flate2::Status::StreamEnd);
}

// spec: RFC4253:6.2:4 RFC4253:6.2:12
// RFC 4253, 6.2: compression is stateful: the context "is passed from one
// packet to the next". A packet that repeats the one before is a small
// fraction of its size, and cannot be decoded without the one before.
#[test]
fn the_context_carries_over_between_packets() {
    let payload = sample(1, 20_000, 3);
    let mut compressor = SshCompressor::new(Level::DEFAULT);
    let mut first = Vec::new();
    compressor.compress(&payload, &mut first).unwrap();
    let mut second = Vec::new();
    compressor.compress(&payload, &mut second).unwrap();
    assert!(
        second.len() * 20 < first.len(),
        "{} then {}",
        first.len(),
        second.len()
    );

    let mut decompressor = SshDecompressor::new();
    let mut out = Vec::new();
    decompressor.decompress(&first, &mut out, 20_000).unwrap();
    let mut out2 = Vec::new();
    decompressor.decompress(&second, &mut out2, 20_000).unwrap();
    assert!(out == payload && out2 == payload);

    // The second packet alone refers to data a new context does not have.
    let mut fresh = SshDecompressor::new();
    let mut alone = vec![0x78, 0x9c];
    alone.extend_from_slice(&second);
    assert!(matches!(
        fresh
            .decompress(&alone, &mut Vec::new(), 20_000)
            .unwrap_err(),
        Error::DistanceTooFar { .. }
    ));
}

// spec: RFC4253:6.2:5
// RFC 4253, 6.2: "Compression MUST be independent for each direction":
// two pairs of objects, used alternately with different data, each decode
// only their own direction's stream.
#[test]
fn the_two_directions_are_independent() {
    let mut to_server = (SshCompressor::new(Level::DEFAULT), SshDecompressor::new());
    let mut to_client = (SshCompressor::new(Level::FAST), SshDecompressor::new());
    let up = packets(11, 30);
    let down = packets(12, 30);
    for (a, b) in up.iter().zip(&down) {
        let (mut ca, mut cb) = (Vec::new(), Vec::new());
        to_server.0.compress(a, &mut ca).unwrap();
        to_client.0.compress(b, &mut cb).unwrap();
        let (mut da, mut db) = (Vec::new(), Vec::new());
        to_client.1.decompress(&cb, &mut db, 40_000).unwrap();
        to_server.1.decompress(&ca, &mut da, 40_000).unwrap();
        assert!(da == *a && db == *b);
    }
}

// spec: RFC1950:1.1:1
// The limit on what one packet may expand to (the transport passes its
// maximum payload): a packet that decodes to exactly the limit is
// delivered, one byte more is OutputLimit, and the stream is unusable
// afterwards as the connection would be.
#[test]
fn packet_output_limit_is_exact() {
    let limit = 32_768;
    for (n, good) in [(limit, true), (limit + 1, false), (10 * limit, false)] {
        let mut compressor = SshCompressor::new(Level::DEFAULT);
        let mut packet = Vec::new();
        compressor.compress(&vec![b'A'; n], &mut packet).unwrap();
        assert!(packet.len() < 1000, "{} bytes", packet.len());
        let mut decompressor = SshDecompressor::new();
        let mut out = Vec::new();
        let result = decompressor.decompress(&packet, &mut out, limit);
        if good {
            result.unwrap();
            assert_eq!(out.len(), n);
            // And the next packet is read.
            let mut next = Vec::new();
            compressor.compress(b"next", &mut next).unwrap();
            let mut out = Vec::new();
            decompressor.decompress(&next, &mut out, limit).unwrap();
            assert_eq!(out, b"next");
        } else {
            assert_eq!(result.unwrap_err(), Error::OutputLimit { limit });
            assert!(out.len() <= limit);
            assert_eq!(
                decompressor.decompress(&[], &mut out, limit).unwrap_err(),
                Error::OutputLimit { limit }
            );
        }
    }
}

// spec: none
// OpenSSH's uncompress_buffer() treats zlib's Z_STREAM_END as an error
// (packet.c, the default branch of the switch): the stream of a
// connection has no end. So do we: a peer that sends a final block gets
// an error, as does a bad zlib header.
#[test]
fn a_finished_stream_and_a_bad_header_are_errors() {
    let finished = zlib::compress(b"the end", Level::DEFAULT);
    let mut decompressor = SshDecompressor::new();
    assert_eq!(
        decompressor
            .decompress(&finished, &mut Vec::new(), 100)
            .unwrap_err(),
        Error::Finished
    );

    let mut decompressor = SshDecompressor::new();
    assert_eq!(
        decompressor
            .decompress(&[0x78, 0x9d, 0x00], &mut Vec::new(), 100)
            .unwrap_err(),
        Error::ZlibHeaderCheck
    );
    // The header may be split over two packets.
    let mut compressor = SshCompressor::new(Level::DEFAULT);
    let mut packet = Vec::new();
    compressor.compress(b"split", &mut packet).unwrap();
    let mut decompressor = SshDecompressor::new();
    let mut out = Vec::new();
    decompressor
        .decompress(&packet[..1], &mut out, 100)
        .unwrap();
    decompressor
        .decompress(&packet[1..], &mut out, 100)
        .unwrap();
    assert_eq!(out, b"split");
}

proptest! {
    #![proptest_config(ProptestConfig { cases: common::cases(24), ..ProptestConfig::default() })]

    // spec: RFC4253:6.2:4 RFC4253:6.2:10 RFC4253:6.2:12 RFC4253:6.2:13
    // RFC 4253, 6.2: a sequence of packets through our compressor is read
    // packet by packet by flate2's zlib decompressor (russh's side) and by
    // our own.
    #[test]
    fn flate2_reads_our_packets(seed in any::<u64>(), count in 1usize..25, level in 1u8..=9) {
        let mut compressor = SshCompressor::new(Level::new(level).unwrap());
        let mut theirs = flate2::Decompress::new(true);
        let mut ours = SshDecompressor::new();
        for payload in packets(seed, count) {
            let mut packet = Vec::new();
            compressor.compress(&payload, &mut packet).unwrap();

            let mut out = Vec::with_capacity(payload.len() + 64);
            theirs
                .decompress_vec(&packet, &mut out, flate2::FlushDecompress::Sync)
                .unwrap();
            prop_assert!(out == payload);

            let mut out = Vec::new();
            ours.decompress(&packet, &mut out, payload.len()).unwrap();
            prop_assert!(out == payload);
        }
    }

    // spec: RFC4253:6.2:4 RFC4253:6.2:10 RFC4253:6.2:12 RFC4253:6.2:13 RFC4253:6.2:14
    // RFC 4253, 6.2: packets from flate2's compressor with a partial
    // flush (what russh sends) and with a sync flush are read packet by
    // packet, each within a limit of exactly its size.
    #[test]
    fn we_read_flate2s_packets(
        seed in any::<u64>(),
        count in 1usize..25,
        level in 0u32..=9,
        partial in any::<bool>(),
    ) {
        let flush = if partial {
            flate2::FlushCompress::Partial
        } else {
            flate2::FlushCompress::Sync
        };
        let mut theirs = flate2::Compress::new(flate2::Compression::new(level), true);
        let mut ours = SshDecompressor::new();
        for payload in packets(seed, count) {
            let mut packet = Vec::with_capacity(payload.len() + payload.len() / 2 + 1024);
            let before = theirs.total_in();
            theirs.compress_vec(&payload, &mut packet, flush).unwrap();
            prop_assert_eq!((theirs.total_in() - before) as usize, payload.len());

            let mut out = Vec::new();
            ours.decompress(&packet, &mut out, payload.len()).unwrap();
            prop_assert!(out == payload);
        }
    }
}
