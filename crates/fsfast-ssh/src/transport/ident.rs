//! The identification string exchange (RFC 4253, section 4.2).

use std::ops::Range;

use super::error::{
    DisconnectReason, TransportError, TransportErrorKind, TransportResult, printable, protocol,
};

/// The longest identification string, in bytes, CR and LF included (RFC
/// 4253, section 4.2: "The maximum length of the string is 255
/// characters, including the Carriage Return and Line Feed"). Ours is cut
/// to it and a longer one from the server is refused.
pub const MAX_IDENTIFICATION_LEN: usize = 255;

/// The longest line a server may send before its identification string,
/// LF included. RFC 4253 gives no limit; OpenSSH reads lines of up to
/// 8192 bytes (`SSH_MAX_BANNER_LEN`).
pub const MAX_PRE_IDENTIFICATION_LINE_LEN: usize = 8 * 1024;

/// The most bytes a server may send before its identification string.
pub const MAX_PRE_IDENTIFICATION_BYTES: usize = 64 * 1024;

/// What precedes the software version in our identification string.
const PREFIX: &str = "SSH-2.0-";

/// Our identification string for `software_version`, without CR LF.
///
/// RFC 4253, section 4.2: the softwareversion "MUST consist of printable
/// US-ASCII characters, with the exception of whitespace characters and
/// the minus sign (-)". Every character outside `!`..=`~` and every minus
/// sign becomes one underscore (mapped, not dropped, so that `1.0.0-rc1`
/// and `1.0.0rc1` stay apart in a server's log), and the version is cut so
/// that the string with CR LF has at most [`MAX_IDENTIFICATION_LEN`]
/// bytes. No comments are sent. This is what `fsfast-sftp` did on russh.
pub fn identification(software_version: &str) -> String {
    let room = MAX_IDENTIFICATION_LEN - 2 - PREFIX.len();
    let mut id = String::with_capacity(PREFIX.len() + software_version.len().min(room));
    id.push_str(PREFIX);
    // One ASCII byte per character, so `take` counts bytes of the result.
    id.extend(software_version.chars().take(room).map(|c| match c {
        '-' => '_',
        '!'..='~' => c,
        _ => '_',
    }));
    id
}

/// What the front of the receive buffer holds while the server's
/// identification string has not been read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Line {
    /// No complete line yet.
    Incomplete,
    /// A line before the identification string: its text without CR LF,
    /// as a range of the bytes given, and the bytes it took with its LF.
    Other { text: Range<usize>, consumed: usize },
    /// The identification string, without CR LF, and the bytes it took.
    Identification { text: Range<usize>, consumed: usize },
}

/// Looks for the next line in `bytes`. `seen` is the number of bytes of
/// earlier lines.
///
/// The first line that begins with `SSH-` is the identification string;
/// every line before it is skipped by the caller (RFC 4253, section 4.2:
/// "Clients MUST be able to process such lines"). A line ends at LF; one
/// CR in front of it is taken off, and a bare LF is accepted.
pub(crate) fn next_line(bytes: &[u8], seen: usize) -> TransportResult<Line> {
    let is_identification = bytes.starts_with(b"SSH-");
    let limit = if is_identification {
        MAX_IDENTIFICATION_LEN
    } else {
        MAX_PRE_IDENTIFICATION_LINE_LEN
    };
    let end = bytes.iter().take(limit).position(|b| *b == b'\n');
    let Some(end) = end else {
        if bytes.len() >= limit {
            return Err(protocol(if is_identification {
                "the server's identification string is longer than 255 bytes"
            } else {
                "a line before the server's identification string is longer than 8 KiB"
            }));
        }
        return Ok(Line::Incomplete);
    };
    let consumed = end + 1;
    let text_end = match end.checked_sub(1).and_then(|i| bytes.get(i)) {
        Some(b'\r') => end - 1,
        _ => end,
    };
    let text = 0..text_end;
    if !is_identification {
        if seen + consumed > MAX_PRE_IDENTIFICATION_BYTES {
            return Err(protocol(
                "more than 64 KiB before the server's identification string",
            ));
        }
        return Ok(Line::Other { text, consumed });
    }
    let line = bytes.get(text.clone()).unwrap_or_default();
    if line.contains(&0) {
        return Err(protocol(
            "the server's identification string contains a null character",
        ));
    }
    // SSH-protoversion-softwareversion SP comments
    let version = line
        .get(4..)
        .and_then(|rest| rest.split(|b| *b == b'-').next())
        .unwrap_or_default();
    let has_software = line.len() > 4 + version.len() + 1;
    if version.is_empty() || !has_software {
        return Err(protocol(
            "the server's identification string is not SSH-protoversion-softwareversion",
        ));
    }
    // RFC 4253, 5.1: "1.99" identifies a server that also speaks 2.0.
    if version != b"2.0" && version != b"1.99" {
        return Err(TransportError::new(
            TransportErrorKind::VersionUnsupported,
            format!(
                "the server speaks SSH protocol version {}, not 2.0",
                printable(version)
            ),
        )
        .with_reason(DisconnectReason::PROTOCOL_VERSION_NOT_SUPPORTED));
    }
    Ok(Line::Identification { text, consumed })
}
