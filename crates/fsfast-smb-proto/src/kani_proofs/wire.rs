//! The shared UTF-16LE helpers every name-carrying decoder uses (verified
//! here once, then stubbed in the composite harnesses; see
//! `decode_utf16le_model`).

use super::any_slice;
use crate::wire::{decode_utf16le_lossy, decode_utf16z};

// `decode_utf16le` has no harness of its own: every input that decodes
// to a non-empty `String` (even one 2-byte code unit) passed 6.5 GB within
// 30 seconds, as did every round trip that builds a `String` from a
// symbolic `char` (see V-KANI-SMB-007). The function is a thin wrapper
// over `char::decode_utf16` and `collect`, covered by the unit test
// `wire::tests::utf16_round_trip`; composite harnesses use
// `decode_utf16le_model`. `decode_utf16le_lossy` (the same transcoding,
// infallible) is proven below on 3 bytes.

/// `decode_utf16le_lossy` never panics (odd trailing byte ignored).
/// Bound: 3 bytes (one code unit plus a trailing odd byte; 5 bytes passed
/// 6.5 GB).
#[kani::proof]
#[kani::unwind(5)]
fn utf16_decode_lossy() {
    let b = any_slice::<3>();
    let s = decode_utf16le_lossy(b);
    assert!(s.encode_utf16().count() <= b.len() / 2);
    kani::cover!(!s.is_empty());
}

/// `decode_utf16z` (NUL-terminated, used by DFS referrals) never panics
/// for any offset; on success the terminator lies inside the buffer.
/// Bound: 6 bytes, any `usize` offset. The final `decode_utf16le` call goes
/// through `decode_utf16le_model` (any error, or an empty string), so this
/// proves the terminator search and the offset handling; 4 bytes with the
/// real decoder passed 6.5 GB.
#[kani::proof]
#[kani::unwind(5)]
#[kani::stub(crate::wire::decode_utf16le, crate::kani_proofs::decode_utf16le_model)]
fn utf16z_decode() {
    let b = any_slice::<6>();
    let off: usize = kani::any();
    if let Ok(s) = decode_utf16z(b, off, "t") {
        assert!(off + s.encode_utf16().count() * 2 + 2 <= b.len());
        kani::cover!(off > 0);
    }
}
