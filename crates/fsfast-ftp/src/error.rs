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
        // Refused for the protection level or by policy (RFC 2228, 5;
        // RFC 4217, 10.2).
        521 | 533 | 534 | 535 => (ErrorKind::PermissionDenied, false),
        // The server would not have our TLS on the data connection.
        522 => (ErrorKind::ConnectionFailed, false),
        // 334 and 336 ask for a security mechanism we do not have.
        334 | 336 | 502 | 504 | 536 | 537 | 555 => (ErrorKind::Unsupported, false),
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

/// The reply code an error carries, if it comes from a reply.
pub(crate) fn code(error: &Error) -> Option<u16> {
    error.details().iter().find_map(|detail| match detail {
        Detail::Code(code) => code.parse().ok(),
        _ => None,
    })
}

/// The server refused the operation for a reason its code does not tell:
/// 550 means that a file is missing as well as that access is denied. The
/// other codes are those seen in place of a 550: 521 to `MKD`, 450 to `LIST`
/// and `RMD`, 553 for a name.
pub(crate) fn is_refusal(error: &Error) -> bool {
    matches!(code(error), Some(450 | 521 | 550 | 553))
}

/// The reason at the end of the reply, where it is the text of a Unix error
/// (`550 /a/b: No such file or directory`), which saves asking.
pub(crate) fn stated_kind(error: &Error) -> Option<ErrorKind> {
    const TEXTS: [(&str, ErrorKind); 6] = [
        (": no such file or directory", ErrorKind::NotFound),
        (": file exists", ErrorKind::AlreadyExists),
        (": not a directory", ErrorKind::NotADirectory),
        (": is a directory", ErrorKind::IsADirectory),
        (": directory not empty", ErrorKind::DirectoryNotEmpty),
        (": permission denied", ErrorKind::PermissionDenied),
    ];
    if !is_refusal(error) {
        return None;
    }
    let message = error.message().to_ascii_lowercase();
    let text = TEXTS.iter().find(|(text, _)| message.ends_with(text))?;
    Some(text.1)
}

/// `error` with the reason found for it. Final: asking again will not change
/// it. `PermissionDenied` is what is left when nothing else explains the
/// refusal, so it does not replace what a 450 (busy, worth another try) or a
/// 553 (bad name) says.
pub(crate) fn resolved(error: Error, kind: ErrorKind, path: &str) -> Error {
    let says_more = matches!(code(&error), Some(450 | 553)) && stated_kind(&error).is_none();
    if kind == ErrorKind::PermissionDenied && says_more {
        return error.with_path(path);
    }
    error.with_kind(kind).with_retryable(false).with_path(path)
}

/// `ENOSPC` is 28 on Linux, macOS and in the Windows C runtime.
const ENOSPC: i32 = 28;
