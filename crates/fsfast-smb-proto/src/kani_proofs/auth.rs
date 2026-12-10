//! NTLM message decoders and AV_PAIR lists, the DER reader and SPNEGO
//! NegotiationToken parsing: the authentication tokens a server returns in
//! SESSION_SETUP responses.

use super::{any_slice, grown_cap_bound};
use crate::auth::der::{self, DerReader, Oid};
use crate::auth::ntlm::{AuthenticateMessage, AvPairs, ChallengeMessage, NegotiateMessage};
use crate::auth::spnego::NegotiationToken;

/// AV_PAIR list ([MS-NLMP] §2.2.2.1): each pair consumes at least its
/// 4-byte header, so the loop terminates and the list holds at most
/// `len / 4` pairs whose values are bounds-checked copies.
#[kani::proof]
#[kani::unwind(6)]
fn ntlm_av_pairs() {
    let buf = any_slice::<{ 3 * 4 }>();
    if let Ok(p) = AvPairs::decode(&buf) {
        assert!(p.0.len() <= buf.len() / 4);
        assert!(p.0.capacity() <= grown_cap_bound(0, p.0.len()));
        let total: usize = p.0.iter().map(|a| a.value.len() + 4).sum();
        assert!(total <= buf.len());
        let _ = p.timestamp();
        let _ = p.flags();
        kani::cover!(p.0.len() == 2);
    }
}

/// CHALLENGE_MESSAGE ([MS-NLMP] §2.2.1.2), the server-controlled NTLM
/// token: field offsets and lengths are bounds-checked, the short form
/// sent by old servers (no TargetInfo) is accepted, the Version is read
/// only when present, and the `TargetInfo` slice handed to the AV_PAIR
/// parser is in bounds.
///
/// The AV_PAIR list and the target-name text decoders are stub models: see
/// `kani_proofs/mod.rs` for the models, and `ntlm_av_pairs` and
/// `wire::utf16_decode_lossy` for the proofs of the real functions. Without
/// the stubs, CBMC passed 10 GB at this bound.
#[kani::proof]
#[kani::unwind(9)]
#[kani::stub(
    crate::auth::ntlm::AvPairs::decode,
    crate::kani_proofs::av_pairs_decode_model
)]
#[kani::stub(
    crate::wire::decode_utf16le_lossy,
    crate::kani_proofs::decode_utf16le_lossy_model
)]
#[kani::stub(
    std::string::String::from_utf8_lossy,
    crate::kani_proofs::from_utf8_lossy_model
)]
fn ntlm_challenge() {
    let msg = any_slice::<{ 56 + 12 }>();
    let r = ChallengeMessage::decode(msg);
    kani::cover!(r.as_ref().is_ok_and(|c| c.version.is_some()));
    kani::cover!(r.as_ref().is_ok_and(|c| c.version.is_none()));
}

/// NEGOTIATE_MESSAGE decoding (server side / test servers). OEM text goes
/// through the `from_utf8_lossy` model.
#[kani::proof]
#[kani::unwind(9)]
#[kani::stub(
    std::string::String::from_utf8_lossy,
    crate::kani_proofs::from_utf8_lossy_model
)]
fn ntlm_negotiate() {
    let msg = any_slice::<{ 40 + 8 }>();
    let r = NegotiateMessage::decode(msg);
    kani::cover!(r.as_ref().is_ok_and(|n| n.version.is_some()));
}

/// AUTHENTICATE_MESSAGE decoding is only used by test servers (the client
/// sends this message, it never decodes it). Its six offset/length fields
/// go through `read_field`, whose bounds check (`offset + len <=
/// msg.len()` for any wire `u16` length and `u32` offset) is proven by
/// `auth::ntlm::kani_proofs::read_field_in_bounds`. A whole-message
/// harness with a symbolic length up to 72 bytes, or exactly 72 bytes with
/// one 4-byte field, passed 6.5 GB (each field is copied with `to_vec` at a
/// symbolic size), so only the fixed 88-byte Version/MIC layout below is
/// proven end to end.
///
/// The AUTHENTICATE_MESSAGE Version/MIC branch: when the payload starts at
/// or after offset 88, the Version (if flagged) and the 16-byte MIC are read
/// with bounds-checked reads. The message is exactly 88 symbolic bytes (the
/// fixed part with Version and MIC), and the six field lengths are zero so
/// the branch is taken. A symbolic length up to 96 did not finish within 5
/// minutes.
#[kani::proof]
#[kani::unwind(9)]
#[kani::stub(crate::wire::decode_utf16le, crate::kani_proofs::decode_utf16le_model)]
#[kani::stub(
    std::string::String::from_utf8_lossy,
    crate::kani_proofs::from_utf8_lossy_model
)]
fn ntlm_authenticate_mic() {
    let mut msg: [u8; 88] = kani::any();
    // Concrete zero lengths (not assumptions), so the six copies are
    // statically empty.
    for at in [12, 20, 28, 36, 44, 52] {
        msg[at] = 0;
        msg[at + 1] = 0;
    }
    let r = AuthenticateMessage::decode(&msg);
    kani::cover!(r.as_ref().is_ok_and(|a| a.version.is_some()));
}

/// One DER TLV read: tag, short/long-form length (at most 4 length bytes),
/// overflow-checked end, and the content/raw slices lie inside the input.
#[kani::proof]
#[kani::unwind(8)]
fn der_read() {
    let buf = any_slice::<12>();
    let mut r = DerReader::new(&buf);
    if let Ok(t) = r.read() {
        assert!(t.raw.len() <= buf.len());
        assert!(t.content.len() < t.raw.len());
        assert_eq!(r.rest().len(), buf.len() - t.raw.len());
        // Long-form length reachable.
        kani::cover!(buf[1] & 0x80 != 0);
    }
}

/// `decode_small_uint` and `Oid::arcs` on arbitrary content: no overflow
/// (`checked_mul`/`checked_add` on the arc accumulator).
#[kani::proof]
#[kani::unwind(12)]
fn der_small_uint_and_oid() {
    let buf = any_slice::<10>();
    let _ = der::decode_small_uint(&buf, "t");
    let arcs = Oid(&buf).arcs();
    kani::cover!(arcs.is_some_and(|a| a.len() >= 3));
}

/// SPNEGO NegotiationToken ([RFC 4178]), bare form (no GSS-API wrapper):
/// the choice dispatch never panics, and every token that does not start
/// with a choice tag is rejected.
///
/// The first byte is assumed not to be the APPLICATION 0 tag, because the
/// wrapped form is proven by `spnego_gss_token`. Without that assumption,
/// the error path for a non-SPNEGO mechanism (a `format!` of the OID) put
/// CBMC past 7 GB. That path's arithmetic (`Oid::arcs`) is
/// proven by `der_small_uint_and_oid`.
///
/// Bound: up to 14 bytes, any first byte other than APPLICATION 0,
/// `[0]` (negTokenInit) and `[1]` (negTokenResp), with both choice
/// decoders replaced by the models in `kani_proofs` (unreachable for these
/// first bytes, but CBMC still unrolled them on infeasible paths), and
/// `format!` (the APPLICATION 0 mismatch error, likewise unreachable) by
/// `fmt_format_model`.
///
/// The two choices themselves (`NegTokenInit::decode_seq`,
/// `NegTokenResp::decode_seq`) have no harness: split by first byte, with
/// the other choice modelled and `to_vec` replaced by an empty `Vec`, even
/// 6 symbolic bytes passed 6.5 GB (14, 10 and 8 did too), and so did the
/// NegTokenResp round trip with fixed 1- and 2-byte fields. Their TLV
/// reads go through `DerReader`, proven by `der_read`; the gap is
/// V-KANI-SMB-006 in docs/verification/findings.md.
#[kani::proof]
#[kani::unwind(8)]
#[kani::stub(std::fmt::format, crate::kani_proofs::fmt_format_model)]
#[kani::stub(
    crate::auth::spnego::NegTokenInit::decode_seq,
    crate::kani_proofs::neg_token_init_model
)]
#[kani::stub(
    crate::auth::spnego::NegTokenResp::decode_seq,
    crate::kani_proofs::neg_token_resp_model
)]
fn spnego_token_other() {
    let buf = any_slice::<14>();
    kani::assume(
        buf.first()
            .is_none_or(|&b| b != 0x60 && b != 0xA0 && b != 0xA1),
    );
    let r = NegotiationToken::decode(buf);
    kani::cover!(r.is_err());
}

/// SPNEGO token in the GSS-API InitialContextToken wrapper
/// (`[APPLICATION 0] { OID 1.3.6.1.5.5.2, NegotiationToken }`): the outer
/// length is symbolic, and up to 4 symbolic bytes follow the SPNEGO OID.
///
/// Bound: a fixed 14-byte array sliced at a symbolic length (up to 4 bytes
/// after the OID). The OID-mismatch error path formats the OID; `format!`
/// is replaced by [`super::fmt_format_model`]. The inner `NegTokenInit` /
/// `NegTokenResp` SEQUENCE decoders are replaced by models (any error, or
/// an empty token; they have no harness of their own, V-KANI-SMB-006), and
/// CBMC otherwise unrolled their field loops
/// on infeasible paths (unwind 8 is needed for the OID `memcmp`) and
/// passed 6.5 GB even with 2 tail bytes.
#[kani::proof]
#[kani::unwind(8)]
#[kani::stub(std::fmt::format, crate::kani_proofs::fmt_format_model)]
#[kani::stub(
    crate::auth::spnego::NegTokenInit::decode_seq,
    crate::kani_proofs::neg_token_init_model
)]
#[kani::stub(
    crate::auth::spnego::NegTokenResp::decode_seq,
    crate::kani_proofs::neg_token_resp_model
)]
fn spnego_gss_token() {
    let mut buf: [u8; 14] = kani::any();
    buf[0] = 0x60;
    buf[2] = 0x06;
    buf[3] = 0x06;
    buf[4..10].copy_from_slice(crate::auth::spnego::SPNEGO_OID);
    let n: usize = kani::any();
    kani::assume(n <= 4);
    let r = NegotiationToken::decode(&buf[..10 + n]);
    kani::cover!(r.is_ok());
}
