//! Error replies as [`Error`]s (plan, 6.8).

use fsfast_core::{Detail, Error, ErrorKind};

use crate::proto::Reply;

/// The error for `reply` to `verb`. Known codes have their kind; any other
/// is classified by its first digit, never by the per-command lists of
/// RFC 959, 5.4, which servers do not keep to.
pub(crate) fn reply_error(verb: &str, reply: &Reply) -> Error {
    let code = reply.code();
    let (kind, retryable) = match code {
        425 | 426 => (ErrorKind::ConnectionFailed, true),
        452 | 552 => (ErrorKind::Io, false),
        // 332 outside login: the command needs an account.
        332 | 530 | 532 => (ErrorKind::PermissionDenied, false),
        // 334 and 336 ask for a security mechanism we do not have.
        334 | 336 | 502 | 504 | 555 => (ErrorKind::Unsupported, false),
        500 | 501 | 503 => (ErrorKind::Protocol, false),
        553 | 554 => (ErrorKind::InvalidInput, false),
        400..500 => (ErrorKind::Io, true),
        500..600 => (ErrorKind::Io, false),
        // A 1yz, 2yz or 3yz where it makes no sense.
        _ => (ErrorKind::Protocol, false),
    };
    let error = Error::new(kind, format!("{verb} was answered {reply}"))
        .with_detail(Detail::Code(code.to_string()))
        .with_retryable(retryable);
    match code {
        452 | 552 => error.with_detail(Detail::Errno(ENOSPC)),
        _ => error,
    }
}

/// `ENOSPC` is 28 on Linux, macOS and in the Windows C runtime.
const ENOSPC: i32 = 28;
