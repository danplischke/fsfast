//! Kani proof harnesses for the decoders that consume untrusted bytes.
//!
//! Compiled only under `cargo kani` (`cfg(kani)`); see
//! `docs/verification/kani.md` (section "SMB2") for the list of harnesses,
//! their input bounds and what each one proves. Every harness:
//!
//! * feeds a decoder a symbolic byte string of symbolic length up to a
//!   documented bound, so truncated inputs are covered too;
//! * relies on Kani's default checks (no panic, no arithmetic overflow, no
//!   out-of-bounds access, no `unwrap` on `None`/`Err`), plus explicit
//!   assertions for allocation bounds and round trips;
//! * ends with `kani::cover!` on the success path, so a harness that can
//!   never reach `Ok` (a vacuous proof) shows up as an unsatisfied cover.
//!
//! Some decoders also have in-module harnesses next to private helpers
//! (`msg::negotiate`, `msg::create`).

mod auth;
mod crypto;
mod fscc;
mod header;
mod ioctl;
mod messages;
mod roundtrip;
mod wire;

use bytes::Bytes;

use crate::error::{ProtoError, Result};
use crate::header::HEADER_LEN;
use crate::msg::Message;

/// A byte slice of symbolic length `0..=N` with symbolic contents.
///
/// The backing array is leaked so the slice is `'static`: harnesses then
/// build [`Bytes`] with `Bytes::from_static`, which keeps the `bytes`
/// crate's reference-counting machinery (atomics, pointer tagging of the
/// promotable vtable) out of the model. Those internals blew CBMC up to
/// more than 10 GB on an 88-byte READ response, against 0.5 GB with a
/// static buffer. The decoders only use the `Bytes` slicing API, whose
/// behaviour does not depend on which vtable backs the buffer.
pub(crate) fn any_slice<const N: usize>() -> &'static [u8] {
    let buf: &'static [u8; N] = Box::leak(Box::new(kani::any()));
    let len: usize = kani::any_where(|l: &usize| *l <= N);
    &buf[..len]
}

/// [`Bytes`] of symbolic length `0..=N` with symbolic contents (see
/// [`any_slice`]).
pub(crate) fn any_bytes<const N: usize>() -> Bytes {
    Bytes::from_static(any_slice::<N>())
}

/// A static copy of `b`, as [`Bytes`] (see [`any_slice`] for why).
pub(crate) fn static_bytes(b: &[u8]) -> Bytes {
    Bytes::from_static(Box::leak(b.to_vec().into_boxed_slice()))
}

/// A `Vec<u8>` of symbolic length `0..=N`, for owned fields of symbolic
/// structures in round-trip proofs.
pub(crate) fn any_vec<const N: usize>() -> Vec<u8> {
    any_slice::<N>().to_vec()
}

/// Upper bound on a `Vec`'s capacity after `len` pushes starting from
/// `with_capacity(initial)`: amortised doubling never exceeds
/// `max(initial, 4, 2 * len)` (4 is std's minimum non-zero capacity for
/// small elements).
pub(crate) fn grown_cap_bound(initial: usize, len: usize) -> usize {
    initial.max(4).max(2 * len)
}

/// Stub for [`crate::wire::decode_utf16le`] used by composite decoder
/// harnesses (`#[kani::stub]`, needs `-Z stubbing`).
///
/// Decoding UTF-16 into a `String` (per-char `push` with reallocation) is by
/// far the most expensive code in the model, so every harness whose subject
/// is the *framing* around a name replaces it with this over-approximation:
/// odd lengths fail exactly like the real function, even lengths may fail
/// or succeed (with an empty string). The callers never index by the decoded
/// string, so panic-freedom proven against the stub carries over. The real
/// function is verified on its own by `wire::utf16_decode`, and the
/// round-trip proofs use it unstubbed.
pub(crate) fn decode_utf16le_model(b: &[u8], what: &'static str) -> Result<String> {
    if !b.len().is_multiple_of(2) || kani::any() {
        return Err(ProtoError::InvalidUtf16 { what });
    }
    Ok(String::new())
}

/// Stub model for `wire::decode_utf16le_lossy` (infallible): any string is
/// a sound result for callers that only store it. The real function is
/// verified by `wire::utf16_decode_lossy`.
pub(crate) fn decode_utf16le_lossy_model(_b: &[u8]) -> String {
    String::new()
}

/// Stub model for `AvPairs::decode` in the composite NTLM CHALLENGE
/// harness: it fails or succeeds nondeterministically. The real decoder,
/// with its termination and size bounds, is verified by
/// `auth::ntlm_av_pairs`, and the CHALLENGE harness then only has to prove
/// that the `TargetInfo` slice handed to it is in bounds.
pub(crate) fn av_pairs_decode_model(_buf: &[u8]) -> Result<crate::auth::ntlm::AvPairs> {
    if kani::any() {
        return Err(ProtoError::malformed("AV_PAIR", "model"));
    }
    Ok(crate::auth::ntlm::AvPairs(Vec::new()))
}

/// Stub model for `String::from_utf8_lossy` (std, infallible), used by the
/// composite NTLM harnesses for OEM text. CBMC handles the real lossy UTF-8
/// decoder badly: a 48-byte NEGOTIATE_MESSAGE with two OEM strings passed
/// 7 GB. Any string is a sound result for callers that only store it.
pub(crate) fn from_utf8_lossy_model(_v: &[u8]) -> std::borrow::Cow<'_, str> {
    std::borrow::Cow::Borrowed("")
}

/// Stub model for `Bytes::copy_from_slice`: the same contents, held in a
/// leaked static buffer instead of a heap `Vec`. The two are
/// observationally equal for decoders that only read the bytes. It avoids
/// modelling the promotable `Bytes` vtable (see [`any_slice`]).
pub(crate) fn bytes_copy_from_slice_model(data: &[u8]) -> Bytes {
    static_bytes(data)
}

/// Stub model for `<Bytes as Drop>::drop`: a no-op. Every `Bytes` in these
/// harnesses is backed by a leaked static buffer (`Bytes::from_static`,
/// `Bytes::new`, or slices of those), whose real `drop` is a no-op too, so
/// the model is exact for them. Without it, CBMC resolves the call through
/// the `bytes` vtable's function pointer to every vtable `drop` in the
/// crate (shared, promotable, `BytesMut`), and a message with two buffer
/// fields (dropped on each error path) passed 6.5 GB in 30 seconds.
pub(crate) fn bytes_drop_model(_b: &mut Bytes) {}

/// Stub model for `<BytesMut as Drop>::drop`: a no-op, so the buffer is
/// leaked instead of freed. Leaking cannot hide a panic, overflow or
/// out-of-bounds access in the code under proof; it only removes CBMC's
/// model of the `bytes` crate's shared/vec representation switch on drop.
pub(crate) fn bytes_mut_drop_model(_b: &mut bytes::BytesMut) {}

/// Stub model for `std::fmt::format` (what `format!` expands to), used
/// where a decoder formats an error message from wire data. Formatting
/// cannot fail or panic except inside the `Display` impls it calls; the
/// only such impl on these paths is `Oid`'s, whose arithmetic is proven by
/// `auth::der_small_uint_and_oid`. CBMC cannot prune the error path when
/// the comparison guarding it is over symbolic-length data, and the real
/// `core::fmt` machinery passed 6.5 GB on a 14-byte SPNEGO token.
pub(crate) fn fmt_format_model(_args: std::fmt::Arguments<'_>) -> String {
    String::new()
}

/// Stub for `msg::negotiate::decode_contexts` in harnesses that force the
/// context count to 0 (`decode_zeroed`): the real function is never called
/// there, and this model fails the proof if it ever is. CBMC does not
/// propagate the zeroed bytes through the `Bytes` reader as constants, so
/// without the stub it symbolically executes the (unreachable) context
/// loop, which passed 6.5 GB.
pub(crate) fn decode_contexts_unreachable_model(
    _msg: &Bytes,
    _offset: usize,
    _count: usize,
) -> Result<Vec<crate::msg::NegotiateContext>> {
    panic!("decode_contexts reached although the context count is zero")
}

/// Decode a symbolic message of up to `N` bytes whose 4 bytes at body
/// offset `zero_count_at` are zero: a count or length field forced to 0, so
/// that one optional part of a message is skipped. Composite messages with
/// two independently located parts (two buffers, or a buffer and a context
/// list) exceed CBMC's memory budget when both are symbolic, so each part
/// is proven by a harness that zeroes the other's count.
pub(crate) fn decode_zeroed<M: Message, const N: usize>(zero_count_at: usize) -> Result<M> {
    // Same construction as `any_slice`, with four bytes zeroed.
    let b: &'static mut [u8; N] = Box::leak(Box::new(kani::any()));
    b[HEADER_LEN + zero_count_at..HEADER_LEN + zero_count_at + 4].fill(0);
    let len: usize = kani::any_where(|l: &usize| *l <= N);
    let msg = Bytes::from_static(&b[..len]);
    M::decode_body(&msg)
}
