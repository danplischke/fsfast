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

/// AUTHENTICATE_MESSAGE decoding (server side / test servers): six
/// independent offset/length fields, each bounds-checked against the
/// message, with Unicode or OEM text (both through stub models).
///
/// Bound: a symbolic length up to 72 bytes (the 64-byte fixed part plus 8
/// payload bytes), so truncation at every offset is covered. The length
/// fields of LM, domain, user, workstation and session key are concrete
/// zeros and the NtChallengeResponse length is at most 8: all six fields go
/// through the same `field` closure and `to_vec`, and six symbolic copies
/// exceeded 6.5 GB even at 68 bytes with lengths up to 4.
/// `ntlm_authenticate_fields` makes all six symbolic at a concrete length.
/// The Version/MIC branch needs at least 88 bytes, so
/// `ntlm_authenticate_mic` proves it.
#[kani::proof]
#[kani::unwind(9)]
#[kani::stub(crate::wire::decode_utf16le, crate::kani_proofs::decode_utf16le_model)]
#[kani::stub(
    std::string::String::from_utf8_lossy,
    crate::kani_proofs::from_utf8_lossy_model
)]
fn ntlm_authenticate() {
    let buf: &'static mut [u8; 72] = Box::leak(Box::new(kani::any()));
    for at in [12, 28, 36, 44, 52] {
        buf[at] = 0;
        buf[at + 1] = 0;
    }
    kani::assume(buf[20] <= 8 && buf[21] == 0);
    let len: usize = kani::any_where(|l: &usize| *l <= 72);
    let r = AuthenticateMessage::decode(&buf[..len]);
    kani::cover!(r.as_ref().is_ok_and(|a| !a.nt_response.is_empty()));
}

/// The AUTHENTICATE_MESSAGE field copies at a larger payload: exactly 72
/// bytes (a concrete length), every field length at most 8 and every offset
/// symbolic, so the fields may overlap, run past the end or start inside the
/// fixed part.
#[kani::proof]
#[kani::unwind(9)]
#[kani::stub(crate::wire::decode_utf16le, crate::kani_proofs::decode_utf16le_model)]
#[kani::stub(
    std::string::String::from_utf8_lossy,
    crate::kani_proofs::from_utf8_lossy_model
)]
fn ntlm_authenticate_fields() {
    let msg: [u8; 72] = kani::any();
    for f in 0..6 {
        let at = 12 + 8 * f;
        kani::assume(msg[at] <= 8 && msg[at + 1] == 0);
    }
    let r = AuthenticateMessage::decode(&msg);
    kani::cover!(r.as_ref().is_ok_and(|a| !a.nt_response.is_empty()));
}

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

/// `spnego_token_*`: SPNEGO NegotiationToken ([RFC 4178]), bare form (no GSS-API
/// wrapper): NegTokenInit (including NegTokenInit2 hints) and NegTokenResp
/// parse without panics on arbitrary input, and nested readers are always
/// bounded by their parent TLV.
///
/// The first byte is assumed not to be the APPLICATION 0 tag, because the
/// wrapped form is proven by `spnego_gss_token`. Without that assumption,
/// the error path for a non-SPNEGO mechanism (a `format!` of the OID) put
/// CBMC past 7 GB. That path's arithmetic (`Oid::arcs`) is
/// proven by `der_small_uint_and_oid`.
///
/// Bound: 14 bytes, split by the first byte into three harnesses
/// (`spnego_token_init`, `spnego_token_resp`, `spnego_token_other`) that
/// together cover every first byte except APPLICATION 0. Every
/// `NegTokenInit`/`NegTokenResp` field is copied into its own `Vec`; with
/// both choices in one harness, 14 symbolic bytes exceeded 6.5 GB.
fn spnego_token_with_first(first: impl Fn(u8) -> bool) {
    let buf = any_slice::<14>();
    kani::assume(buf.first().is_some_and(|&b| first(b)));
    let r = NegotiationToken::decode(buf);
    kani::cover!(r.is_ok());
}

/// `spnego_token` for a `negTokenInit` choice (first byte `0xA0`).
#[kani::proof]
#[kani::unwind(8)]
fn spnego_token_init() {
    spnego_token_with_first(|b| b == 0xA0);
}

/// `spnego_token` for a `negTokenResp` choice (first byte `0xA1`).
#[kani::proof]
#[kani::unwind(8)]
fn spnego_token_resp() {
    spnego_token_with_first(|b| b == 0xA1);
}

/// `spnego_token` for every other first byte (never a valid token; the
/// empty input is covered too).
#[kani::proof]
#[kani::unwind(8)]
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
/// Bound: a fixed 14-byte array sliced at a symbolic length; the inner
/// NegotiationToken is proved by `spnego_token_*`. The OID-mismatch error
/// path formats the OID; `format!` is replaced by
/// [`super::fmt_format_model`] (without it, 6.5 GB).
#[kani::proof]
#[kani::unwind(8)]
#[kani::stub(std::fmt::format, crate::kani_proofs::fmt_format_model)]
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
