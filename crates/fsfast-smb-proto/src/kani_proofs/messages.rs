//! Every SMB2 message body decoder (`Message::decode_body`), the ERROR
//! response with its error contexts, the symbolic-link error response and
//! the share-redirect error context.
//!
//! Each `decode_body` harness feeds a symbolic message of symbolic length
//! `0..=64 + BODY` (the 64-byte header region is symbolic too, because
//! buffer offsets in a body are relative to the start of the header and may
//! point into it).

use super::{any_bytes, any_slice, grown_cap_bound};
use crate::header::HEADER_LEN;
use crate::msg::*;

macro_rules! decode_body {
    ($(#[$doc:meta])* $name:ident, $ty:ty, body = $body:expr, unwind = $unwind:expr) => {
        $(#[$doc])*
        #[kani::proof]
        #[kani::unwind($unwind)]
        #[kani::stub(crate::wire::decode_utf16le, crate::kani_proofs::decode_utf16le_model)]
        fn $name() {
            let msg = any_bytes::<{ HEADER_LEN + $body }>();
            let r = <$ty as Message>::decode_body(&msg);
            kani::cover!(r.is_ok());
        }
    };
}

// --- Responses the client decodes -----------------------------------------

decode_body!(
    session_setup_response,
    SessionSetupResponse,
    body = 16,
    unwind = 3
);
decode_body!(logoff_response, LogoffResponse, body = 6, unwind = 3);
decode_body!(
    tree_connect_response,
    TreeConnectResponse,
    body = 18,
    unwind = 3
);
decode_body!(
    tree_disconnect_response,
    TreeDisconnectResponse,
    body = 6,
    unwind = 3
);
decode_body!(close_response, CloseResponse, body = 62, unwind = 3);
decode_body!(flush_response, FlushResponse, body = 6, unwind = 3);
decode_body!(read_response, ReadResponse, body = 24, unwind = 3);
decode_body!(write_response, WriteResponse, body = 18, unwind = 3);
decode_body!(lock_response, LockResponse, body = 6, unwind = 3);
decode_body!(echo_response, EchoResponse, body = 6, unwind = 3);
decode_body!(
    query_directory_response,
    QueryDirectoryResponse,
    body = 16,
    unwind = 3
);
decode_body!(
    change_notify_response,
    ChangeNotifyResponse,
    body = 16,
    unwind = 3
);
decode_body!(
    query_info_response,
    QueryInfoResponse,
    body = 16,
    unwind = 3
);
decode_body!(set_info_response, SetInfoResponse, body = 4, unwind = 3);
decode_body!(
    oplock_break_notification,
    OplockBreakNotification,
    body = 24,
    unwind = 3
);
decode_body!(
    oplock_break_response,
    OplockBreakResponse,
    body = 24,
    unwind = 3
);
decode_body!(
    lease_break_notification,
    LeaseBreakNotification,
    body = 44,
    unwind = 3
);
decode_body!(
    lease_break_response,
    LeaseBreakResponse,
    body = 36,
    unwind = 3
);

// --- Requests (decoded by the mock/test servers; untrusted there too) ------

decode_body!(
    session_setup_request,
    SessionSetupRequest,
    body = 32,
    unwind = 3
);
decode_body!(logoff_request, LogoffRequest, body = 6, unwind = 3);
decode_body!(
    tree_connect_request,
    TreeConnectRequest,
    body = 20,
    unwind = 8
);
decode_body!(
    tree_disconnect_request,
    TreeDisconnectRequest,
    body = 6,
    unwind = 3
);
decode_body!(close_request, CloseRequest, body = 26, unwind = 3);
decode_body!(flush_request, FlushRequest, body = 26, unwind = 3);
decode_body!(read_request, ReadRequest, body = 56, unwind = 3);
decode_body!(echo_request, EchoRequest, body = 6, unwind = 3);
decode_body!(cancel_request, CancelRequest, body = 6, unwind = 3);
decode_body!(
    query_directory_request,
    QueryDirectoryRequest,
    body = 40,
    unwind = 6
);
decode_body!(
    change_notify_request,
    ChangeNotifyRequest,
    body = 32,
    unwind = 3
);
decode_body!(query_info_request, QueryInfoRequest, body = 48, unwind = 3);
decode_body!(set_info_request, SetInfoRequest, body = 40, unwind = 3);
decode_body!(oplock_break_ack, OplockBreakAck, body = 24, unwind = 3);
decode_body!(lease_break_ack, LeaseBreakAck, body = 36, unwind = 3);

/// LOCK request: the element count is a wire `u16`; the pre-allocation is
/// clamped to 64 and every element consumes 24 bytes, so the vector stays
/// O(input). `Vec::with_capacity` goes through `vec_with_capacity_model`,
/// which asserts the request is at most 255 on **every** path, including
/// the error paths after the allocation (a truncated element list). The
/// count is a wire `u16`, so an unclamped allocation fails the proof.
/// (Review: an assertion on `capacity()` in the `Ok` branch alone did not
/// catch removing the clamp, because on `Ok` all counted elements were read
/// and the count is already input-bounded.)
#[kani::proof]
#[kani::unwind(4)]
#[kani::stub(
    std::vec::Vec::with_capacity,
    crate::kani_proofs::vec_with_capacity_model
)]
fn lock_request() {
    let msg = any_bytes::<{ HEADER_LEN + 24 + 2 * 24 }>();
    if let Ok(l) = LockRequest::decode_body(&msg) {
        assert!(l.locks.len() * 24 <= msg.len());
        assert!(l.locks.capacity() <= grown_cap_bound(0, l.locks.len()));
        kani::cover!(l.locks.len() == 2);
    }
}

/// READ response: the data slice never overlaps the header and always lies
/// inside the message.
#[kani::proof]
#[kani::unwind(3)]
fn read_response_data_in_bounds() {
    let msg = any_bytes::<{ HEADER_LEN + 24 }>();
    if let Ok(r) = ReadResponse::decode_body(&msg) {
        assert!(r.data.len() <= msg.len().saturating_sub(HEADER_LEN + 16));
        kani::cover!(!r.data.is_empty());
    }
}

// IOCTL request/response: `decode_zeroed` forces one of the two buffers
// empty. Decoding both non-empty buffers at once passed 6.5 GB: two
// symbolic `Bytes` slices plus the drop of the first on the second's
// error path. The four harnesses together cover each buffer's slicing,
// and each harness takes the other buffer's `len == 0` path.

/// IOCTL response, input buffer (OutputCount forced to 0).
#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
fn ioctl_response_input() {
    let r = super::decode_zeroed::<IoctlResponse, { HEADER_LEN + 56 }>(36);
    kani::cover!(r.is_ok_and(|m| !m.input.is_empty()));
}

/// IOCTL response, output buffer (InputCount forced to 0).
#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
fn ioctl_response_output() {
    let r = super::decode_zeroed::<IoctlResponse, { HEADER_LEN + 56 }>(28);
    kani::cover!(r.is_ok_and(|m| !m.output.is_empty()));
}

/// IOCTL request, input buffer (OutputCount forced to 0).
#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
fn ioctl_request_input() {
    let r = super::decode_zeroed::<IoctlRequest, { HEADER_LEN + 64 }>(40);
    kani::cover!(r.is_ok_and(|m| !m.input.is_empty()));
}

/// IOCTL request, output buffer (InputCount forced to 0).
#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
fn ioctl_request_output() {
    let r = super::decode_zeroed::<IoctlRequest, { HEADER_LEN + 64 }>(28);
    kani::cover!(r.is_ok_and(|m| !m.output.is_empty()));
}

/// WRITE request (decoded by the mock/test servers), data buffer: the
/// channel-info offset and length are forced to 0 (body offset 40).
#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
fn write_request_data() {
    let r = super::decode_zeroed::<WriteRequest, { HEADER_LEN + 56 }>(40);
    kani::cover!(r.is_ok_and(|m| !m.data.is_empty()));
}

/// WRITE request, channel-info buffer: the data length is forced to 0 (body
/// offset 4). Same split as the IOCTL harnesses.
#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
fn write_request_channel_info() {
    let r = super::decode_zeroed::<WriteRequest, { HEADER_LEN + 56 }>(4);
    kani::cover!(r.is_ok_and(|m| !m.write_channel_info.is_empty()));
}

/// NEGOTIATE response, fixed part and security buffer:
/// NegotiateContextCount is forced to 0 (4 zero bytes at body offset 6). The
/// context list walk is proven by
/// `msg::negotiate::kani_proofs::negotiate_context_list` and the context
/// bodies by `ctx_body_*`.
#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
#[kani::stub(
    crate::msg::negotiate::decode_contexts,
    crate::kani_proofs::decode_contexts_unreachable_model
)]
fn negotiate_response_fixed() {
    let r = super::decode_zeroed::<NegotiateResponse, { HEADER_LEN + 72 }>(6);
    kani::cover!(r.is_ok_and(|m| !m.security_buffer.is_empty()));
}

/// ERROR response ([MS-SMB2] §2.2.2.1) with a concrete ErrorContextCount
/// (body offset 2) and everything else symbolic. The count is a wire
/// `u8`, so the pre-allocation is bounded by the constant 255; each
/// decoded context consumes at least 8 bytes. The selectors used on the
/// result (`default_data`, `required_buffer_size`) never panic.
///
/// Split by the count: 0 (plain ErrorData, `error_response_data`), 1
/// (`error_response_one_context`) and 2 (`error_response_two_contexts`,
/// where the second header never fits and the loop must fail). A symbolic
/// count made CBMC model a `Vec` allocation of symbolic size holding
/// `Bytes`, which passed 6.5 GB in 40 seconds. Even with a concrete count
/// byte, CBMC does not propagate it through the `Reader`, so
/// `Vec::with_capacity` is replaced by `vec_with_capacity_model`, which
/// asserts the request (`n`, a wire `u8`) is at most 255 and returns an
/// empty `Vec`; the decoded contexts are still checked against the input
/// length.
///
/// Bound: 64 + 8 + 12 bytes (one context with up to 4 data bytes).
fn error_response_with_count(count: u8) -> (usize, crate::Result<ErrorResponse>) {
    const N: usize = HEADER_LEN + 8 + 12;
    let b: &'static mut [u8; N] = Box::leak(Box::new(kani::any()));
    b[HEADER_LEN + 2] = count;
    let len: usize = kani::any_where(|l: &usize| *l <= N);
    let msg = bytes::Bytes::from_static(&b[..len]);
    let r = ErrorResponse::decode_body(&msg);
    if let Ok(e) = &r {
        assert!(e.error_contexts.len() * 8 <= msg.len());
        assert_eq!(e.error_contexts.len(), usize::from(count));
        let _ = e.default_data();
        let _ = e.required_buffer_size();
    }
    (len, r)
}

/// `error_response_with_count(0)`.
#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
#[kani::stub(
    std::vec::Vec::with_capacity,
    crate::kani_proofs::vec_with_capacity_model
)]
fn error_response_data() {
    let (_, r) = error_response_with_count(0);
    kani::cover!(r.is_ok_and(|e| !e.error_data.is_empty()));
}

/// `error_response_with_count(1)`.
#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
#[kani::stub(
    std::vec::Vec::with_capacity,
    crate::kani_proofs::vec_with_capacity_model
)]
fn error_response_one_context() {
    let (_, r) = error_response_with_count(1);
    kani::cover!(r.is_ok_and(|e| !e.error_contexts[0].data.is_empty()));
}

/// `error_response_with_count(2)`: never succeeds within the bound (the
/// second context header does not fit after the first), so the cover is
/// on a full-length message reaching that error.
#[kani::proof]
#[kani::unwind(4)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
#[kani::stub(
    std::vec::Vec::with_capacity,
    crate::kani_proofs::vec_with_capacity_model
)]
fn error_response_two_contexts() {
    let (len, r) = error_response_with_count(2);
    kani::cover!(r.is_err() && len == HEADER_LEN + 8 + 12);
}

/// Symbolic-link error response ([MS-SMB2] §2.2.2.2.1): name offsets and
/// lengths from the wire never index outside the path buffer.
#[kani::proof]
#[kani::unwind(5)]
#[kani::stub(crate::wire::decode_utf16le, crate::kani_proofs::decode_utf16le_model)]
fn symlink_error_response() {
    let buf = any_slice::<{ 28 + 12 }>();
    let r = SymlinkErrorResponse::decode(buf);
    kani::cover!(r.is_ok());
}

/// Share-redirect error context ([MS-SMB2] §2.2.2.2.2): the address count
/// is checked against the remaining bytes before allocating (so the request
/// is at most `len / 24`, by inspection). `Vec::with_capacity` goes through
/// `vec_with_capacity_model`, which asserts the request is at most 255 on
/// every path (the count is a wire `u32`, so dropping the check fails the
/// proof); the address loop can still fail after the allocation.
#[kani::proof]
#[kani::unwind(4)]
#[kani::stub(crate::wire::decode_utf16le, crate::kani_proofs::decode_utf16le_model)]
#[kani::stub(
    std::vec::Vec::with_capacity,
    crate::kani_proofs::vec_with_capacity_model
)]
fn share_redirect() {
    let buf = any_slice::<{ 24 + 2 * 24 + 4 }>();
    if let Ok(s) = ShareRedirect::decode(buf) {
        assert!(s.ip_addresses.capacity() <= grown_cap_bound(0, s.ip_addresses.len()));
        kani::cover!(s.ip_addresses.len() == 2);
    }
}
