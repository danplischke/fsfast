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
///
/// The harness is split by the first entry's version (and, for v3/v4, its
/// NAME_LIST_REFERRAL flag), with NumberOfReferrals at most 1: one
/// harness with every version exceeded 6.5 GB. Entries are decoded
/// independently from `buf[pos..]`, and `pos` only grows by the entry's
/// 16-bit size, which cannot overflow because `buf[pos..]` must exist for
/// the next entry; so one entry at offset 8 covers the per-entry code for
/// every later position (translation invariance, as for the FSCC chains).
fn dfs_referral_response_with(version_ok: impl Fn(u16, u16) -> bool) {
    let buf = any_slice::<{ 8 + 16 }>();
    if buf.len() >= 4 {
        kani::assume(u16::from_le_bytes([buf[2], buf[3]]) <= 1);
    }
    if buf.len() >= 16 {
        let version = u16::from_le_bytes([buf[8], buf[9]]);
        let flags = u16::from_le_bytes([buf[14], buf[15]]);
        kani::assume(version_ok(version, flags));
    }
    if let Ok(r) = DfsReferralResponse::decode(buf) {
        assert!(r.referrals.len() * 8 + 8 <= buf.len());
        assert!(r.referrals.capacity() <= 64);
        kani::cover!(!r.referrals.is_empty());
    }
}

/// `dfs_referral_response_with` for a v1 entry (or an input too short to
/// hold an entry header).
#[kani::proof]
#[kani::unwind(10)]
#[kani::stub(crate::wire::decode_utf16le, crate::kani_proofs::decode_utf16le_model)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
fn dfs_referral_response_v1() {
    dfs_referral_response_with(|v, _| v == 1);
}

/// `dfs_referral_response_with` for a v2 entry.
#[kani::proof]
#[kani::unwind(10)]
#[kani::stub(crate::wire::decode_utf16le, crate::kani_proofs::decode_utf16le_model)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
fn dfs_referral_response_v2() {
    dfs_referral_response_with(|v, _| v == 2);
}

/// `dfs_referral_response_with` for a v3/v4 regular target entry.
#[kani::proof]
#[kani::unwind(10)]
#[kani::stub(crate::wire::decode_utf16le, crate::kani_proofs::decode_utf16le_model)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
fn dfs_referral_response_v34_target() {
    dfs_referral_response_with(|v, f| {
        (v == 3 || v == 4) && f & dfs_entry_flags::NAME_LIST_REFERRAL == 0
    });
}

/// `dfs_referral_response_with` for a v3/v4 name-list entry.
#[kani::proof]
#[kani::unwind(10)]
#[kani::stub(crate::wire::decode_utf16le, crate::kani_proofs::decode_utf16le_model)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
fn dfs_referral_response_v34_name_list() {
    dfs_referral_response_with(|v, f| {
        (v == 3 || v == 4) && f & dfs_entry_flags::NAME_LIST_REFERRAL != 0
    });
}

/// `dfs_referral_response_with` for every other version (rejected as
/// unsupported, after the entry header is read).
#[kani::proof]
#[kani::unwind(10)]
fn dfs_referral_response_other_version() {
    let buf = any_slice::<{ 8 + 16 }>();
    if buf.len() >= 10 {
        let version = u16::from_le_bytes([buf[8], buf[9]]);
        kani::assume(!(1..=4).contains(&version));
    }
    let r = DfsReferralResponse::decode(buf);
    kani::cover!(r.is_ok());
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
