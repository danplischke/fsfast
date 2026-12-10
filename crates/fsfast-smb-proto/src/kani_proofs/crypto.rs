//! SMB 3.x TRANSFORM_HEADER (encryption) and COMPRESSION_TRANSFORM_HEADER
//! (unchained and chained) parsing, plus Pattern_V1 / NONE decompression.

use super::{any_slice, grown_cap_bound, static_bytes};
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
fn compression_frame<const N: usize>(chained: bool) -> bytes::Bytes {
    let f = any_slice::<N>();
    if f.len() >= 12 {
        let flags = u16::from_le_bytes([f[10], f[11]]);
        kani::assume((flags & COMPRESSION_FLAG_CHAINED != 0) == chained);
    }
    static_bytes(f)
}

/// Unchained COMPRESSION_TRANSFORM_HEADER parsing never panics, and the
/// uncompressed prefix and the compressed blob lie inside the frame.
/// Bound: 24 bytes (the 16-byte header plus 8 data bytes). Frames shorter
/// than 12 bytes (no Flags field) are included in both parse harnesses.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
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
/// headers (three loop iterations, unwind 4). With both forms in one
/// harness, 24 bytes exceeded 6.5 GB (the `Vec` of payloads, each holding
/// a `Bytes`), so the forms are split.
#[kani::proof]
#[kani::unwind(4)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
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
/// Bound: 24-byte frames, with the segment size at most 8, split into the
/// unchained and chained forms (a 28-byte frame with both forms exceeded
/// 6.5 GB). 24 bytes hold one chained Pattern_V1 payload (8-byte payload
/// header plus 8 pattern bytes). The size guard itself is proven by
/// `compression_size_guard`.
fn compression_decompress_with(chained: bool) {
    let frame = compression_frame::<24>(chained);
    if let Ok(t) = CompressionTransform::parse(&frame) {
        kani::assume(t.original_size() <= 8);
        if let Ok(out) = t.decompress() {
            assert_eq!(out.len(), t.original_size() as usize);
            kani::cover!(match &t {
                CompressionTransform::Chained { payloads, .. } => payloads
                    .iter()
                    .any(|p| p.algorithm == CompressionAlgorithm::PATTERN_V1),
                CompressionTransform::Unchained { compressed, .. } => !compressed.is_empty(),
            });
        }
    }
}

/// `compression_decompress_with` for unchained frames.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
fn compression_decompress_unchained() {
    compression_decompress_with(false);
}

/// `compression_decompress_with` for chained frames.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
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
/// the accepted side is covered by `compression_decompress_*`.
#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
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
