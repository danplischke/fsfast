//! Three witnesses, none of them the code under test: the examples of
//! RFC 7143, a division written from its text, and the `crc32c` crate this
//! module replaced (plan decision D4). The table path and the hardware path
//! are called by name, not only through the detection.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use proptest::prelude::*;

use super::*;

/// `append` by one path.
type Append = fn(u32, &[u8]) -> u32;

/// Every path this CPU can run. The hardware path is missing only on a CPU
/// without the instructions, and that is said on standard error.
fn paths() -> Vec<(&'static str, Append)> {
    let mut paths: Vec<(&'static str, Append)> = vec![
        ("detected", append),
        ("table", |crc, data| !table_update(!crc, data)),
    ];
    if hw::update(0, &[]).is_some() {
        paths.push(("hardware", |crc, data| {
            !hw::update(!crc, data).expect("detected above")
        }));
    } else {
        eprintln!("SKIPPED: the hardware path, this CPU has no CRC-32C instructions");
    }
    paths
}

/// Bytes without a period that a block length could hide behind.
fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8
        })
        .collect()
}

/// The generator as RFC 7143, 13.1 prints it, x^32 down to x^0.
const G: u64 = 0x1_1edc_6f41;

/// The coefficients of a message, highest power first: the lowest numbered
/// byte first, and in it bit 7, which in the RFC's numbering is worth 1.
fn coefficients(message: &[u8]) -> Vec<bool> {
    message
        .iter()
        .flat_map(|byte| (0..8).map(move |i| byte >> i & 1 == 1))
        .collect()
}

/// The remainder of a polynomial, highest power first, divided by G(x).
fn remainder(dividend: &[bool]) -> u32 {
    let mut r = 0u64;
    for &coefficient in dividend {
        r = r << 1 | u64::from(coefficient);
        if r >> 32 & 1 == 1 {
            r ^= G;
        }
    }
    u32::try_from(r).expect("the degree is below 32")
}

/// The digest of RFC 7143, 13.1, by the steps of its text and in its byte
/// order. For messages of 4 bytes and more: shorter ones have no "most
/// significant 32 bits".
fn digest_by_the_text(message: &[u8]) -> [u8; 4] {
    let mut m = coefficients(message);
    for bit in &mut m[..32] {
        *bit = !*bit;
    }
    // Multiplied by x^32.
    m.extend([false; 32]);
    let sequence = !remainder(&m);
    // x^31 goes to bit 7 (worth 1) of the first byte, x^24 to its bit 0
    // (worth 128), and so on to x^0.
    let mut digest = [0u8; 4];
    for power in (0..32usize).rev() {
        let position = 31 - power;
        digest[position / 8] |= ((sequence >> power & 1) as u8) << (position % 8);
    }
    digest
}

// spec: RFC7143:A.4:1 RFC7143:A.4:2 RFC7143:A.4:3 RFC7143:A.4:4 RFC7143:A.4:5 RFC7143:A.4:6
// spec: RFC7143:13.1:11 RFC7143:13.1:12
// RFC 7143, A.4 "CRC Examples": five messages and their digests, as the
// bytes on the wire (the first byte holds x^31 to x^24), whole and cut in
// two at every position.
#[test]
fn the_examples_of_the_rfc() {
    let mut read_10 = [0u8; 48];
    for (at, byte) in [
        (0, 0x01),
        (1, 0xc0),
        (16, 0x14),
        (22, 0x04),
        (27, 0x14),
        (31, 0x18),
        (32, 0x28),
        (40, 0x02),
    ] {
        read_10[at] = byte;
    }
    let examples: [(Vec<u8>, [u8; 4]); 5] = [
        (vec![0x00; 32], [0xaa, 0x36, 0x91, 0x8a]),
        (vec![0xff; 32], [0x43, 0xab, 0xa8, 0x62]),
        ((0x00..=0x1f).collect(), [0x4e, 0x79, 0xdd, 0x46]),
        ((0x00..=0x1f).rev().collect(), [0x5c, 0xdb, 0x3f, 0x11]),
        (read_10.to_vec(), [0x56, 0x3a, 0x96, 0xd9]),
    ];
    for (message, digest) in &examples {
        assert_eq!(&digest_by_the_text(message), digest, "the test's division");
        assert_eq!(&checksum(message).to_le_bytes(), digest);
        for (path, append) in paths() {
            for cut in 0..=message.len() {
                let (a, b) = message.split_at(cut);
                assert_eq!(
                    &append(append(0, a), b).to_le_bytes(),
                    digest,
                    "{path} {cut}"
                );
                let joined = combine(append(0, a), append(0, b), b.len() as u64);
                assert_eq!(&joined.to_le_bytes(), digest, "{path} {cut}");
            }
        }
    }
}

// spec: RFC7143:13.1:1 RFC7143:13.1:2 RFC7143:13.1:4 RFC7143:13.1:5 RFC7143:13.1:6
// spec: RFC7143:13.1:7 RFC7143:13.1:8 RFC7143:13.1:9 RFC7143:13.1:10
// RFC 7143, 13.1: every path gives the result of the process the text
// describes, which `digest_by_the_text` follows step by step. The lengths go
// past one block of short lanes; one is past a block of long lanes.
#[test]
fn every_path_gives_the_result_of_the_process_in_the_text() {
    let data = noise(30_000);
    for len in (4..1_000).chain([24_575, 24_576, 24_577, 30_000]) {
        let expected = digest_by_the_text(&data[..len]);
        for (path, append) in paths() {
            assert_eq!(
                append(0, &data[..len]).to_le_bytes(),
                expected,
                "{path} {len}"
            );
        }
    }
}

// spec: RFC7143:13.1:13 RFC7143:13.1:14
// RFC 7143, 13.1: a receiver that divides an intact message with its digest
// always gets the remainder 0x1c2d19ed (x^31 in the highest bit).
#[test]
fn a_message_with_its_digest_leaves_the_constant_remainder() {
    for len in [0, 1, 5, 32, 777, 25_000] {
        let mut message = noise(len);
        message.extend(checksum(&message).to_le_bytes());
        for (path, append) in paths() {
            // Without the final complement, in the document's bit order.
            let remainder = (!append(0, &message)).reverse_bits();
            assert_eq!(remainder, 0x1c2d_19ed, "{path} {len}");
        }
    }
}

// spec: none
// The replaced crate is the oracle (plan decision D4): every length up to a
// few blocks of short lanes, at every alignment, from a checksum that is not
// zero.
#[test]
fn every_length_and_alignment_like_the_replaced_crate() {
    let data = noise(2_600 + 16);
    for offset in 0..16 {
        for len in 0..=2_600 {
            let piece = &data[offset..offset + len];
            let expected = ::crc32c::crc32c_append(0x1234_5678, piece);
            for (path, append) in paths() {
                assert_eq!(
                    append(0x1234_5678, piece),
                    expected,
                    "{path} {offset} {len}"
                );
            }
        }
    }
}

// spec: none
// The replaced crate is the oracle: lengths around the ends of the blocks of
// long lanes, where a block of short lanes and the last words begin.
#[test]
fn lengths_around_the_long_blocks_like_the_replaced_crate() {
    let data = noise(3 * 24_576 + 2_000);
    for blocks in 1..=3 {
        for extra in (0..20).chain(760..780).chain(1_530..1_545) {
            for offset in [0, 1, 7] {
                for len in [blocks * 24_576 + extra, blocks * 24_576 - extra] {
                    let piece = &data[offset..offset + len];
                    let expected = ::crc32c::crc32c(piece);
                    for (path, append) in paths() {
                        assert_eq!(append(0, piece), expected, "{path} {offset} {len}");
                    }
                }
            }
        }
    }
}

// spec: none
// The replaced crate is the oracle, and the pieces are the second one:
// appending and combining give the checksum of the whole.
#[test]
fn pieces_give_the_checksum_of_the_whole() {
    let data = noise(60_000);
    let whole = ::crc32c::crc32c(&data);
    for (path, append) in paths() {
        for cut in (0..1_600).chain((1_600..=60_000).step_by(397)) {
            let (a, b) = data.split_at(cut);
            let first = append(0, a);
            assert_eq!(append(first, b), whole, "{path} {cut}");
            assert_eq!(
                combine(first, append(0, b), b.len() as u64),
                whole,
                "{path} {cut}"
            );
        }
    }
}

// spec: none
// The replaced crate is the oracle for lengths no test can hash. Its length
// is a `usize`, so the lengths above 4 GiB need a 64-bit system.
#[test]
fn combine_like_the_replaced_crate() {
    let (a, b) = (0xdead_beef_u32, 0x0bad_cafe);
    let powers = (1..usize::BITS).map(|k| 1usize << k);
    // The checksum of no data is 0. The replaced crate ignored any other
    // value next to the length 0, which no data has.
    assert_eq!(combine(a, 0, 0), a);
    assert_eq!(::crc32c::crc32c_combine(a, 0, 0), a);
    let lengths = (1..5_000)
        .chain(powers.flat_map(|p| [p - 1, p, p + 1, p | p >> 1 | p >> 5]))
        .chain([5 << 30, 0x1_2345_6789_u64 as usize, usize::MAX]);
    for len in lengths {
        assert_eq!(
            combine(a, b, len as u64),
            ::crc32c::crc32c_combine(a, b, len),
            "{len}"
        );
    }
}

// spec: none
// Our own arithmetic, for a length above 4 GiB on every system: combining
// with 5 GiB of zeros in one step and in 5,120 steps of 1 MiB that were
// really hashed.
#[test]
fn combine_over_more_than_4_gib() {
    let mib = checksum(&vec![0; 1 << 20]);
    let (mut zeros, mut hashed) = (0, checksum(b"prefix"));
    for _ in 0..5 << 10 {
        zeros = combine(zeros, mib, 1 << 20);
        hashed = combine(hashed, mib, 1 << 20);
    }
    assert_eq!(combine(checksum(b"prefix"), zeros, 5 << 30), hashed);
}

proptest! {
    // spec: none
    // The replaced crate is the oracle: any bytes, any start value, cut into
    // any two pieces.
    #[test]
    fn any_input_like_the_replaced_crate(
        data in proptest::collection::vec(any::<u8>(), 0..5_000),
        start: u32,
        cut: prop::sample::Index,
    ) {
        let expected = ::crc32c::crc32c_append(start, &data);
        let (a, b) = data.split_at(cut.index(data.len() + 1));
        for (path, append) in paths() {
            prop_assert_eq!(append(start, &data), expected, "{}", path);
            prop_assert_eq!(append(append(start, a), b), expected, "{}", path);
        }
    }
}
