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
    /// `kani_proofs::decode_utf16le_model`; the real decoder has no harness
    /// of its own, see V-KANI-SMB-007).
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
/// bytes before `Vec::with_capacity` (so the request is at most `len / 24`,
/// by inspection). `Vec::with_capacity` goes through
/// `vec_with_capacity_model`, which asserts the request is at most 255 on
/// every path, not only when decoding succeeds (the count is a wire `u32`,
/// so dropping the check fails the proof).
#[kani::proof]
#[kani::unwind(4)]
#[kani::stub(
    std::vec::Vec::with_capacity,
    crate::kani_proofs::vec_with_capacity_model
)]
fn copychunk_copy() {
    let buf = any_slice::<{ 32 + 2 * 24 + 4 }>();
    if let Ok(c) = SrvCopyChunkCopy::decode(&buf) {
        assert!(c.chunks.len() * 24 <= buf.len());
        kani::cover!(c.chunks.len() == 2);
    }
}

// RESP_GET_DFS_REFERRAL (`DfsReferralResponse::decode`) has no harness:
// every formulation tried (24 bytes split per entry version, one entry,
// concrete count, version and flags bytes, models for `decode_utf16z`,
// `decode_utf16le`, `Bytes::drop` and `Vec::with_capacity`) passed 6.5 GB
// within three minutes. Its helpers are proven on their own
// (`wire::utf16z_decode` for every offset); the gap is recorded in
// docs/verification/findings.md (V-KANI-SMB-005).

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
