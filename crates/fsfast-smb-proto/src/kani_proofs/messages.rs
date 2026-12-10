//! Every SMB2 message body decoder (`Message::decode_body`), the ERROR
//! response with its error contexts, the symbolic-link error response and
//! the share-redirect error context.
//!
//! Each `decode_body` harness feeds a symbolic message of symbolic length
//! `0..=64 + BODY` (the 64-byte header region is symbolic too, because
//! buffer offsets in a body are relative to the start of the header and may
//! point into it).

use super::{any_bytes, any_slice};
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
/// O(input).
#[kani::proof]
#[kani::unwind(4)]
fn lock_request() {
    let msg = any_bytes::<{ HEADER_LEN + 24 + 2 * 24 }>();
    if let Ok(l) = LockRequest::decode_body(&msg) {
        assert!(l.locks.len() * 24 <= msg.len());
        assert!(l.locks.capacity() <= 64);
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
fn ioctl_response_input() {
    let r = super::decode_zeroed::<IoctlResponse, { HEADER_LEN + 56 }>(36);
    kani::cover!(r.is_ok_and(|m| !m.input.is_empty()));
}

/// IOCTL response, output buffer (InputCount forced to 0).
#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
fn ioctl_response_output() {
    let r = super::decode_zeroed::<IoctlResponse, { HEADER_LEN + 56 }>(28);
    kani::cover!(r.is_ok_and(|m| !m.output.is_empty()));
}

/// IOCTL request, input buffer (OutputCount forced to 0).
#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
fn ioctl_request_input() {
    let r = super::decode_zeroed::<IoctlRequest, { HEADER_LEN + 64 }>(40);
    kani::cover!(r.is_ok_and(|m| !m.input.is_empty()));
}

/// IOCTL request, output buffer (InputCount forced to 0).
#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
fn ioctl_request_output() {
    let r = super::decode_zeroed::<IoctlRequest, { HEADER_LEN + 64 }>(28);
    kani::cover!(r.is_ok_and(|m| !m.output.is_empty()));
}

/// WRITE request (decoded by the mock/test servers), data buffer: the
/// channel-info offset and length are forced to 0 (body offset 40).
#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
fn write_request_data() {
    let r = super::decode_zeroed::<WriteRequest, { HEADER_LEN + 56 }>(40);
    kani::cover!(r.is_ok_and(|m| !m.data.is_empty()));
}

/// WRITE request, channel-info buffer: the data length is forced to 0 (body
/// offset 4). Same split as the IOCTL harnesses.
#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
fn write_request_channel_info() {
    let r = super::decode_zeroed::<WriteRequest, { HEADER_LEN + 56 }>(4);
    kani::cover!(r.is_ok_and(|m| !m.write_channel_info.is_empty()));
}

/// NEGOTIATE response, fixed part and security buffer:
/// NegotiateContextCount is forced to 0 (4 zero bytes at body offset 6). The
/// context list is proven by
/// `msg::negotiate::kani_proofs::negotiate_response_with_contexts`, which
/// forces the security buffer empty instead.
#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(
    crate::msg::negotiate::decode_contexts,
    crate::kani_proofs::decode_contexts_unreachable_model
)]
fn negotiate_response_fixed() {
    let r = super::decode_zeroed::<NegotiateResponse, { HEADER_LEN + 72 }>(6);
    kani::cover!(r.is_ok_and(|m| !m.security_buffer.is_empty()));
}

/// NEGOTIATE request (decoded by the mock/test servers): the dialect list
/// is read element by element, each element bounds-checked, so the loop
/// ends within `len / 2` iterations, and `collect` pre-allocates from the
/// iterator's lower bound (0), not from the wire count. NegotiateContextCount
/// is forced to 0 here (a 4-byte zero write at body offset 32, which also
/// zeroes the reserved field). The context list is proven by
/// `msg::negotiate::kani_proofs::negotiate_context_list` and
/// `negotiate_response_with_contexts`. With both in one harness, CBMC
/// passed 6.5 GB. Bound: room for 2 dialects (4 dialects passed 6.5 GB:
/// the `collect::<Result<Vec<_>>>` adapter and `Vec` growth per element).
#[kani::proof]
#[kani::unwind(4)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(
    crate::msg::negotiate::decode_contexts,
    crate::kani_proofs::decode_contexts_unreachable_model
)]
fn negotiate_request() {
    let r = super::decode_zeroed::<NegotiateRequest, { HEADER_LEN + 36 + 4 }>(32);
    kani::cover!(r.is_ok_and(|m| m.dialects.len() == 2));
}

/// ERROR response with error contexts ([MS-SMB2] §2.2.2.1). The context
/// count is a wire `u8`, so the pre-allocation is bounded by the constant
/// 255; each decoded context consumes at least 8 bytes. The selectors used
/// on the result (`default_data`, `required_buffer_size`, the
/// share-redirect lookup) never panic.
///
/// Bound: 64 + 8 + 12 bytes (one context with up to 4 data bytes, or plain
/// ErrorData). At 64 + 8 + 20 bytes (two contexts, each holding a `Bytes`
/// in a `Vec`), CBMC passed 6.5 GB. Unwind 3: within 12 data bytes the
/// context loop runs at most twice (the second context header never fits).
#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
fn error_response() {
    let msg = any_bytes::<{ HEADER_LEN + 8 + 12 }>();
    if let Ok(e) = ErrorResponse::decode_body(&msg) {
        assert!(e.error_contexts.capacity() <= 255);
        assert!(e.error_contexts.len() * 8 <= msg.len());
        let _ = e.default_data();
        let _ = e.required_buffer_size();
        kani::cover!(e.error_contexts.len() == 1);
        kani::cover!(e.error_contexts.is_empty() && !e.error_data.is_empty());
    }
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
/// is checked against the remaining bytes before allocating, so capacity is
/// at most `len / 24`.
#[kani::proof]
#[kani::unwind(4)]
#[kani::stub(crate::wire::decode_utf16le, crate::kani_proofs::decode_utf16le_model)]
fn share_redirect() {
    let buf = any_slice::<{ 24 + 2 * 24 + 4 }>();
    if let Ok(s) = ShareRedirect::decode(buf) {
        assert!(s.ip_addresses.capacity() <= buf.len() / 24);
        kani::cover!(s.ip_addresses.len() == 2);
    }
}
