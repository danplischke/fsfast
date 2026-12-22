//! Differential tests against flate2 (miniz_oxide), the oracle of plan
//! decision D4: what it writes we must read, and what we write it must
//! read, for inputs of every kind of compressibility and any chunking.
// Helpers outside `#[test]` functions panic on purpose too (clippy.toml
// exempts only the test functions themselves).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use common::{flate2_deflate, flate2_inflate, sample};
use fsfast_deflate::{Deflater, Flush, Inflater, Level, Status, deflate, inflate};
use proptest::prelude::*;

/// Feeds `compressed` to a new inflater in pieces of the given sizes
/// (cycled), with the given maximum of output per call.
fn inflate_chunked(compressed: &[u8], chunks: &[usize], max_out: usize) -> Vec<u8> {
    let mut inflater = Inflater::new();
    let mut out = Vec::new();
    let mut rest = compressed;
    let mut sizes = chunks.iter().cycle();
    loop {
        let n = (*sizes.next().unwrap())
            .clamp(1, rest.len().max(1))
            .min(rest.len());
        let (mut piece, later) = rest.split_at(n);
        rest = later;
        loop {
            let (used, status) = inflater.inflate(piece, &mut out, max_out).unwrap();
            piece = &piece[used..];
            match status {
                Status::Done => {
                    assert!(piece.is_empty() && rest.is_empty(), "input after the end");
                    return out;
                }
                Status::NeedInput => {
                    assert!(piece.is_empty(), "NeedInput with input left");
                    break;
                }
                Status::OutputFull => {}
            }
        }
        assert!(!rest.is_empty(), "stream did not end");
    }
}

fn data() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        // Structured data of each kind and of sizes around the window and
        // block limits.
        (0u8..5, 0usize..200_000, any::<u64>()).prop_map(|(k, n, s)| sample(k, n, s)),
        (0u8..5, 0usize..2_000, any::<u64>()).prop_map(|(k, n, s)| sample(k, n, s)),
        proptest::collection::vec(any::<u8>(), 0..600),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: common::cases(48), ..ProptestConfig::default() })]

    // spec: RFC1951:1.4:1 RFC1951:3.3:3 RFC1951:3.3:4 RFC1951:3.2.3:6 RFC1951:3.2.3:7 RFC1951:3.2.3:8 RFC1951:3.2.3:4 RFC1951:3.2.3:10
    // RFC 1951, 1.4 and 3.3: a decompressor accepts every conforming data
    // set: all block types and sizes, here whatever miniz_oxide writes at
    // each of its levels (0 gives stored blocks, 1 mostly fixed-size
    // decisions, 6 to 9 dynamic codes), split at arbitrary input positions.
    #[test]
    fn reads_what_flate2_writes(
        input in data(),
        level in 0u32..=9,
        chunks in proptest::collection::vec(1usize..5000, 1..8),
        max_out in prop_oneof![Just(usize::MAX), 1usize..70_000],
    ) {
        let compressed = flate2_deflate(&input, level);
        let ours = inflate_chunked(&compressed, &chunks, max_out);
        prop_assert!(ours == input);
    }

    // spec: RFC1951:1.4:2 RFC1951:2:1 RFC1951:2:3 RFC1951:2:4 RFC1951:3.2.3:5
    // RFC 1951, 1.4: a compressor produces conforming data sets. The
    // independent decoder (miniz_oxide) reads back the input at every
    // level, with the input written in arbitrary pieces.
    #[test]
    fn flate2_reads_what_we_write(
        input in data(),
        level in 1u8..=9,
        chunks in proptest::collection::vec(1usize..70_000, 1..6),
    ) {
        let mut deflater = Deflater::new(Level::new(level).unwrap());
        let mut compressed = Vec::new();
        let mut rest = &input[..];
        let mut sizes = chunks.iter().cycle();
        while !rest.is_empty() {
            let n = (*sizes.next().unwrap()).min(rest.len());
            deflater.deflate(&rest[..n], &mut compressed, Flush::None).unwrap();
            rest = &rest[n..];
        }
        deflater.deflate(&[], &mut compressed, Flush::Finish).unwrap();
        let theirs = flate2_inflate(&compressed).unwrap();
        prop_assert!(theirs == input);
        // And our own decoder agrees.
        let (ours, used) = inflate(&compressed, usize::MAX).unwrap();
        prop_assert!(ours == input);
        prop_assert_eq!(used, compressed.len());
    }

    // spec: RFC4253:6.2:13
    // RFC 4253, 6.2: after a flush "all data will be output": whatever was
    // written before a sync flush can be decoded from the bytes written so
    // far, by flate2 and by us, and the stream continues afterwards.
    #[test]
    fn sync_flushes_make_all_input_decodable(
        pieces in proptest::collection::vec((0u8..5, 0usize..40_000, any::<u64>()), 1..6),
        level in 1u8..=9,
    ) {
        let mut deflater = Deflater::new(Level::new(level).unwrap());
        let mut theirs = flate2::Decompress::new(false);
        let mut ours = Inflater::new();
        for (kind, n, seed) in pieces {
            let piece = sample(kind, n, seed);
            let mut compressed = Vec::new();
            deflater.deflate(&piece, &mut compressed, Flush::Sync).unwrap();
            prop_assert!(compressed.ends_with(&[0x00, 0x00, 0xff, 0xff]));

            let mut out = Vec::with_capacity(piece.len() + 16);
            theirs
                .decompress_vec(&compressed, &mut out, flate2::FlushDecompress::Sync)
                .unwrap();
            prop_assert!(out == piece);

            let mut out = Vec::new();
            let (used, status) = ours.inflate(&compressed, &mut out, usize::MAX).unwrap();
            prop_assert_eq!((used, status), (compressed.len(), Status::NeedInput));
            prop_assert!(out == piece);
        }
    }
}

// spec: RFC1951:1.4:1 RFC1951:1.4:2
// RFC 1951, 1.4, on fixed inputs that proptest might not draw: empty
// input, one byte, exactly the window size, every byte value.
#[test]
fn edge_inputs_round_trip_through_both_implementations() {
    let all_bytes: Vec<u8> = (0..=255).collect();
    let inputs: Vec<Vec<u8>> = vec![
        vec![],
        vec![0],
        vec![b'a'; 3],
        all_bytes,
        sample(1, 32_768, 7),
        sample(0, 65_536, 8),
        sample(2, 300_000, 9),
        vec![0; 1_000_000],
    ];
    for input in &inputs {
        for level in 0..=9u32 {
            let theirs = flate2_deflate(input, level);
            assert!(inflate(&theirs, usize::MAX).unwrap().0 == *input);
            if let Some(level) = Level::new(level as u8) {
                let ours = deflate(input, level);
                assert!(flate2_inflate(&ours).unwrap() == *input);
            }
        }
    }
}
