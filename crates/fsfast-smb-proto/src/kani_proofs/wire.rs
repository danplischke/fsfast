//! The shared UTF-16LE helpers every name-carrying decoder uses (verified
//! here once, then stubbed in the composite harnesses; see
//! `decode_utf16le_model`).

use super::any_slice;
use crate::wire::{decode_utf16le, decode_utf16le_lossy, decode_utf16z};

/// `decode_utf16le` never panics on up to 6 bytes (3 code units, so a
/// surrogate pair at either position, a lone surrogate before or after a
/// pair, and odd lengths); success implies an even input length that
/// re-encodes to exactly the input length. Odd lengths fail.
///
/// Bound: 6 bytes. Building the `String` (UTF-16 to UTF-8 transcoding into
/// a growing `Vec`) is costly for CBMC: 12 bytes passed 6.5 GB.
#[kani::proof]
#[kani::unwind(5)]
fn utf16_decode() {
    let b = any_slice::<6>();
    match decode_utf16le(b, "t") {
        Ok(s) => {
            assert_eq!(b.len() % 2, 0);
            assert_eq!(s.encode_utf16().count() * 2, b.len());
            kani::cover!(s.chars().any(|c| c as u32 > 0xFFFF));
        }
        Err(_) => {
            kani::cover!(b.len() % 2 == 0);
        }
    }
}

/// `decode_utf16le_lossy` never panics (odd trailing byte ignored).
/// Bound: 5 bytes (see `utf16_decode`).
#[kani::proof]
#[kani::unwind(5)]
fn utf16_decode_lossy() {
    let b = any_slice::<5>();
    let s = decode_utf16le_lossy(b);
    assert!(s.encode_utf16().count() <= b.len() / 2);
    kani::cover!(!s.is_empty());
}

/// `decode_utf16z` (NUL-terminated, used by DFS referrals) never panics
/// for any offset; on success the terminator lies inside the buffer.
/// Bound: 6 bytes (see `utf16_decode`).
#[kani::proof]
#[kani::unwind(5)]
fn utf16z_decode() {
    let b = any_slice::<6>();
    let off: usize = kani::any();
    if let Ok(s) = decode_utf16z(b, off, "t") {
        assert!(off + s.encode_utf16().count() * 2 + 2 <= b.len());
        kani::cover!(!s.is_empty());
    }
}
