//! SMB 3.x TRANSFORM_HEADER (encryption) and COMPRESSION_TRANSFORM_HEADER
//! (unchained and chained) parsing, plus Pattern_V1 / NONE decompression.

use super::{any_slice, grown_cap_bound};
use crate::crypto::compression::{COMPRESSION_FLAG_CHAINED, CompressionTransform};
use crate::crypto::transform::{TRANSFORM_HEADER_LEN, TransformHeader, check_transform_header};
use crate::framing::MAX_TRANSPORT_FRAME_LEN;
use crate::header::COMPRESSION_PROTOCOL_ID;
use crate::msg::CompressionAlgorithm;

/// `TransformHeader::decode` never panics on any input up to 56 bytes.
#[kani::proof]
fn transform_header_decode() {
    let buf = any_slice::<{ TRANSFORM_HEADER_LEN + 4 }>();
    let r = TransformHeader::decode(&buf);
    if r.is_ok() {
        assert!(buf.len() >= TRANSFORM_HEADER_LEN);
    }
    kani::cover!(r.is_ok());
}

/// The validation every decrypt path runs first
/// (`SmbCipher::check_header`): never panics, and on success the
/// ciphertext length (`frame.len() - 52`) equals `OriginalMessageSize`, so
/// the later `split_at_mut(52)` / `&frame[52..]` are in bounds.
#[kani::proof]
fn transform_check_header() {
    let frame = any_slice::<{ TRANSFORM_HEADER_LEN + 8 }>();
    if let Ok(h) = check_transform_header(&frame) {
        assert!(frame.len() >= TRANSFORM_HEADER_LEN);
        assert_eq!(
            h.original_message_size as usize,
            frame.len() - TRANSFORM_HEADER_LEN
        );
        kani::cover!(h.original_message_size > 0);
    }
}

/// Transform header round trips: `decode(to_bytes(h)) == h` for every
/// header, and `to_bytes(decode(b)) == b` whenever the two reserved bytes
/// are zero (the only non-canonical field).
#[kani::proof]
fn transform_header_roundtrip() {
    let h = TransformHeader {
        signature: kani::any(),
        nonce: kani::any(),
        original_message_size: kani::any(),
        flags: kani::any(),
        session_id: kani::any(),
    };
    assert_eq!(TransformHeader::decode(&h.to_bytes()), Ok(h));
    let b: [u8; TRANSFORM_HEADER_LEN] = kani::any();
    if let Ok(d) = TransformHeader::decode(&b) {
        assert_eq!(d.to_bytes() == b, b[40] == 0 && b[41] == 0);
        kani::cover!(d.to_bytes() == b);
    }
}

/// A symbolic compression frame of up to `N` bytes whose Flags field
/// (bytes 10..12, when present) has the CHAINED bit set or clear as asked.
///
/// The frame borrows the leaked array behind `any_slice`: copying it to the
/// heap again (`static_bytes`) passed 6.5 GB here.
fn compression_frame<const N: usize>(chained: bool) -> bytes::Bytes {
    let f = any_slice::<N>();
    if f.len() >= 12 {
        let flags = u16::from_le_bytes([f[10], f[11]]);
        kani::assume((flags & COMPRESSION_FLAG_CHAINED != 0) == chained);
    }
    bytes::Bytes::from_static(f)
}

/// Unchained COMPRESSION_TRANSFORM_HEADER parsing never panics, and the
/// uncompressed prefix and the compressed blob lie inside the frame.
/// Bound: 24 bytes (the 16-byte header plus 8 data bytes). Frames shorter
/// than 12 bytes (no Flags field) are included in both parse harnesses.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
fn compression_parse_unchained() {
    let frame = compression_frame::<24>(false);
    match CompressionTransform::parse(&frame) {
        Ok(CompressionTransform::Unchained {
            uncompressed,
            compressed,
            ..
        }) => {
            assert!(uncompressed.len() + compressed.len() + 16 <= frame.len());
            kani::cover!(!uncompressed.is_empty() && !compressed.is_empty());
        }
        Ok(CompressionTransform::Chained { .. }) => unreachable!("flags say unchained"),
        Err(_) => {}
    }
}

/// Chained COMPRESSION_TRANSFORM_HEADER parsing never panics; the chained
/// loop advances by at least the 8-byte payload header per payload, so it
/// terminates with at most `(len - 8) / 8 + 1` payloads, the payload
/// `Vec` grows only with pushes, and every payload slice lies inside the
/// frame.
///
/// Bound: 24 bytes, which holds the 8-byte header and two chained payload
/// headers (at most three loop iterations; unwind 6 for the 4-byte
/// protocol-id comparison). With both forms in one
/// harness, 24 bytes exceeded 6.5 GB (the `Vec` of payloads, each holding
/// a `Bytes`), so the forms are split.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
fn compression_parse_chained() {
    let frame = compression_frame::<24>(true);
    match CompressionTransform::parse(&frame) {
        Ok(CompressionTransform::Chained { payloads, .. }) => {
            assert!(payloads.len() <= frame.len().saturating_sub(8) / 8 + 1);
            assert!(payloads.capacity() <= grown_cap_bound(0, payloads.len()));
            let total: usize = payloads.iter().map(|p| p.data.len()).sum();
            assert!(total <= frame.len());
            kani::cover!(payloads.len() == 2);
        }
        Ok(CompressionTransform::Unchained { .. }) => unreachable!("flags say chained"),
        Err(_) => {}
    }
}

/// Decompression of a parsed frame: the output allocation is sized from the
/// wire `OriginalCompressedSegmentSize` only after it is checked against the
/// 16 MiB frame limit (a documented constant), Pattern_V1 repetitions are
/// checked against the remaining space before `put_bytes`, and the output
/// is exactly `OriginalCompressedSegmentSize` bytes on success.
///
/// Bound: the transform is built directly (parsing is proven by
/// `compression_parse_*`): segment size at most 8, unchained with an
/// uncompressed prefix of up to 4 bytes and a compressed blob of up to 8
/// bytes, or chained with two payloads of up to 8 bytes each (enough for
/// a Pattern_V1 payload, which is 8 bytes). Decompressing parsed 24-byte
/// frames passed 6.5 GB. The size guard itself is proven by
/// `compression_size_guard`.
fn compression_decompress_with(chained: bool) {
    let size: u32 = kani::any_where(|s: &u32| *s <= 8);
    let alg = || CompressionAlgorithm(kani::any());
    let t = if chained {
        let payload = || crate::crypto::compression::CompressedPayload {
            algorithm: alg(),
            flags: kani::any(),
            original_payload_size: None,
            data: super::any_bytes::<8>(),
        };
        CompressionTransform::Chained {
            original_compressed_segment_size: size,
            payloads: vec![payload(), payload()],
        }
    } else {
        CompressionTransform::Unchained {
            original_compressed_segment_size: size,
            algorithm: alg(),
            uncompressed: super::any_bytes::<4>(),
            compressed: super::any_bytes::<8>(),
        }
    };
    if let Ok(out) = t.decompress() {
        assert_eq!(out.len(), size as usize);
        kani::cover!(match &t {
            CompressionTransform::Chained { payloads, .. } => payloads
                .iter()
                .all(|p| p.algorithm == CompressionAlgorithm::PATTERN_V1),
            CompressionTransform::Unchained { compressed, .. } => !compressed.is_empty(),
        });
    }
}

/// `compression_decompress_with` for unchained transforms.
#[kani::proof]
#[kani::unwind(10)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
#[kani::stub(
    <bytes::BytesMut as std::ops::Drop>::drop,
    crate::kani_proofs::bytes_mut_drop_model
)]
fn compression_decompress_unchained() {
    compression_decompress_with(false);
}

/// `compression_decompress_with` for chained transforms.
#[kani::proof]
#[kani::unwind(10)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
#[kani::stub(
    <bytes::BytesMut as std::ops::Drop>::drop,
    crate::kani_proofs::bytes_mut_drop_model
)]
fn compression_decompress_chained() {
    compression_decompress_with(true);
}

/// The 16 MiB guard in `decompress`: an `OriginalCompressedSegmentSize`
/// above `MAX_TRANSPORT_FRAME_LEN` is rejected before anything is
/// allocated, for both frame forms.
///
/// The size is concrete: the smallest rejected value (`MAX + 1`) and the
/// largest (`u32::MAX`). With a symbolic size, CBMC cannot prune the
/// infeasible path past the guard and symbolically executed the 16 MiB
/// allocation and the `put_bytes` loop (timeout at 7 minutes without an
/// unwind bound, 6.5 GB with one). The guard is a single `>` comparison,
/// so these two endpoints exercise both of its sides' boundary values;
/// the accepted side is covered by `compression_decompress_*`. Unwind 6:
/// the 4-byte protocol id `memcmp` needs 5.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
fn compression_size_guard() {
    let chained: bool = kani::any();
    for size in [MAX_TRANSPORT_FRAME_LEN as u32 + 1, u32::MAX] {
        let mut f = [0u8; 16];
        f[..4].copy_from_slice(&COMPRESSION_PROTOCOL_ID);
        f[4..8].copy_from_slice(&size.to_le_bytes());
        let flags = if chained { COMPRESSION_FLAG_CHAINED } else { 0 };
        f[10..12].copy_from_slice(&flags.to_le_bytes());
        let t = CompressionTransform::parse(&bytes::Bytes::from_static(Box::leak(Box::new(f))))
            .expect("parses");
        assert!(t.decompress().is_err());
    }
    kani::cover!(chained);
}

/// V-KANI-SMB-001: `decompress` reserves memory only when the sizes agree:
/// then it is the announced size, within the frame limit, and unless a
/// payload is Pattern_V1 (whose output is its repetition count) no more than
/// the bytes actually on the wire, for any `OriginalCompressedSegmentSize`
/// (fully symbolic: the size is checked without allocating).
#[kani::proof]
#[kani::unwind(4)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
fn compression_reservation_bounded() {
    let size: u32 = kani::any();
    let alg = || CompressionAlgorithm(kani::any());
    let chained: bool = kani::any();
    let t = if chained {
        let payload = || crate::crypto::compression::CompressedPayload {
            algorithm: alg(),
            flags: kani::any(),
            original_payload_size: None,
            data: super::any_bytes::<8>(),
        };
        CompressionTransform::Chained {
            original_compressed_segment_size: size,
            payloads: vec![payload(), payload()],
        }
    } else {
        CompressionTransform::Unchained {
            original_compressed_segment_size: size,
            algorithm: alg(),
            uncompressed: super::any_bytes::<4>(),
            compressed: super::any_bytes::<8>(),
        }
    };
    let checked = t.checked_size();
    kani::cover!(checked.is_err());
    kani::cover!(checked.is_ok());
    let Ok(cap) = checked else { return };
    assert!(cap == size as usize && cap <= MAX_TRANSPORT_FRAME_LEN);
    let (has_pattern, wire_len) = match &t {
        CompressionTransform::Chained { payloads, .. } => (
            payloads
                .iter()
                .any(|p| p.algorithm == CompressionAlgorithm::PATTERN_V1),
            payloads.iter().map(|p| p.data.len()).sum::<usize>(),
        ),
        CompressionTransform::Unchained {
            algorithm,
            uncompressed,
            compressed,
            ..
        } => (
            *algorithm == CompressionAlgorithm::PATTERN_V1,
            uncompressed.len() + compressed.len(),
        ),
    };
    if !has_pattern {
        assert!(cap <= wire_len);
    }
    kani::cover!(has_pattern && cap > wire_len);
}
