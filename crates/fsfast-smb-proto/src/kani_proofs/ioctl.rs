//! FSCTL payload decoders carried in IOCTL responses: validate-negotiate,
//! copychunk (resume key, copy, response), DFS referrals and network
//! interface lists.

use super::{any_slice, grown_cap_bound};
use crate::msg::*;

macro_rules! fsctl {
    ($(#[$doc:meta])* $name:ident, $ty:ty, len = $len:expr, unwind = $unwind:expr) => {
        $(#[$doc])*
        #[kani::proof]
        #[kani::unwind($unwind)]
        fn $name() {
            let buf = any_slice::<{ $len }>();
            let r = <$ty as FsctlData>::decode(&buf);
            kani::cover!(r.is_ok());
        }
    };
}

fsctl!(
    validate_negotiate_response,
    ValidateNegotiateInfoResponse,
    len = 26,
    unwind = 2
);
fsctl!(
    validate_negotiate_request,
    ValidateNegotiateInfoRequest,
    len = 24 + 6,
    unwind = 5
);
fsctl!(
    copychunk_response,
    SrvCopyChunkResponse,
    len = 14,
    unwind = 2
);
fsctl!(
    dfs_referral_request,
    DfsReferralRequest,
    len = 2 + 12,
    unwind = 8
);
fsctl!(
    /// Strings are decoded with the `decode_utf16le` model (see
    /// `kani_proofs::decode_utf16le_model`); the real decoder is proven in
    /// `wire::utf16_decode`.
    #[kani::stub(crate::wire::decode_utf16le, crate::kani_proofs::decode_utf16le_model)]
    dfs_referral_request_ex,
    DfsReferralRequestEx,
    len = 10 + 12,
    unwind = 8
);

/// SRV_REQUEST_RESUME_KEY response: the context copy is sized by a wire
/// `u32` but only after `Reader::bytes` has checked it against the input.
/// `Bytes::copy_from_slice` is replaced by an equivalent static-buffer
/// model; the promotable heap representation passed 6.5 GB.
#[kani::proof]
#[kani::unwind(2)]
#[kani::stub(
    bytes::Bytes::copy_from_slice,
    crate::kani_proofs::bytes_copy_from_slice_model
)]
fn resume_key_response() {
    let buf = any_slice::<{ 28 + 8 }>();
    if let Ok(r) = SrvRequestResumeKeyResponse::decode(&buf) {
        assert!(r.context.len() + 28 <= buf.len());
        kani::cover!(!r.context.is_empty());
    }
}

/// SRV_COPYCHUNK_COPY: the chunk count is validated against the remaining
/// bytes before `Vec::with_capacity`, so capacity is at most `len / 24`.
#[kani::proof]
#[kani::unwind(4)]
fn copychunk_copy() {
    let buf = any_slice::<{ 32 + 2 * 24 + 4 }>();
    if let Ok(c) = SrvCopyChunkCopy::decode(&buf) {
        assert!(c.chunks.capacity() <= buf.len() / 24);
        kani::cover!(c.chunks.len() == 2);
    }
}

/// RESP_GET_DFS_REFERRAL: entry sizes are at least 8 so the entry loop
/// always advances; string offsets are bounds-checked by `decode_utf16z`;
/// name-list expansion advances by at least 2 bytes per name. Allocations
/// are clamped to 64 elements.
///
/// Bound: 24 bytes (the 8-byte header plus 16 bytes of entries), so the
/// NUL scan in `decode_utf16z` runs at most 8 steps. The string contents go
/// through the `decode_utf16le` model. The name-list walk advances `off`
/// by the decoded name's UTF-16 length, so with the model it only takes
/// steps of 2. `decode_utf16z` is proven panic-free for every offset
/// (`wire::utf16z_decode`), so every offset the real decoder can reach is
/// covered. With 38 bytes and the real UTF-16 decoder, CBMC passed 6.5 GB.
#[kani::proof]
#[kani::unwind(10)]
#[kani::stub(crate::wire::decode_utf16le, crate::kani_proofs::decode_utf16le_model)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
fn dfs_referral_response() {
    let buf = any_slice::<{ 8 + 16 }>();
    if let Ok(r) = DfsReferralResponse::decode(&buf) {
        assert!(r.referrals.len() * 8 + 8 <= buf.len());
        assert!(r.referrals.capacity() <= 64);
        kani::cover!(!r.referrals.is_empty());
    }
}

/// NETWORK_INTERFACE_INFO chain (multichannel): `Next` must be at least
/// the 152-byte entry size, so the loop advances and terminates.
#[kani::proof]
#[kani::unwind(4)]
fn network_interfaces() {
    let buf = any_slice::<{ 152 + 8 }>();
    if let Ok(v) = decode_network_interfaces(&buf) {
        assert!(v.len() <= buf.len() / 152 + 1);
        assert!(v.capacity() <= grown_cap_bound(0, v.len()));
        kani::cover!(v.len() == 1 && v[0].address.is_some());
    }
}
