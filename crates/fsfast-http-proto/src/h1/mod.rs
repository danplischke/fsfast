//! The HTTP/1.1 client codec (RFC 9112): octets in, octets out, no I/O.
//!
//! * [`encode_request_head`] and [`ChunkedEncoder`] write a request. Both
//!   check before they write, so nothing a caller passes can end a line early.
//! * [`ResponseParser`] reads the head of the response to one request out of
//!   the read buffer and says how the body is delimited ([`BodyKind`]).
//! * [`BodyDecoder`] takes the body out of the same buffer, as slices of it.
//!
//! Reading is push style: append what arrived to a `BytesMut` and call again.
//! The result does not depend on how the octets were cut into pieces.
//! Everything the peer controls has a limit ([`limits`]).

mod body;
mod encode;
mod fields;
mod head;

use std::fmt;

pub use body::{BodyDecoder, Decoded};
pub use encode::{
    CHUNK_END, ChunkHead, ChunkedEncoder, EncodeError, RequestBody, RequestHead, Target,
    encode_request_head,
};
pub use fields::has_option;
pub use head::{BodyKind, ResponseHead, ResponseParser};

/// What a server may send at most (plan, 7.8). The values are those of
/// today's client where it has one.
pub mod limits {
    /// Octets of a response head, from the first octet to the empty line.
    pub const MAX_HEAD: usize = 417_792;
    /// Field lines of a response head; continuation lines do not count.
    pub const MAX_FIELD_LINES: usize = 100;
    /// Interim (1xx) responses before the final one: what today's client is
    /// recorded to skip (plan 7.8, O16 line 11).
    pub const MAX_INTERIM: usize = 1000;
    /// Hex digits of a chunk size: what a `u64` holds.
    pub const MAX_CHUNK_SIZE_DIGITS: u8 = 16;
    /// Octets of chunk extensions per body: those after the first ";" of a
    /// chunk size line, up to its CR, as today's client counts them.
    pub const MAX_CHUNK_EXTENSIONS: usize = 16 * 1024 - 1;
    /// SP and HTAB between a chunk size and ";" or CR, per size line. They
    /// are not kept; the limit only ends a line that does not.
    pub const MAX_CHUNK_PADDING: usize = 16 * 1024;
    /// Octets of a trailer section, its final empty line included.
    pub const MAX_TRAILERS: usize = 16 * 1024 - 1;
    /// Field lines of a trailer section.
    pub const MAX_TRAILER_LINES: usize = 100;
}

/// The limit of [`limits`] that a server exceeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    /// [`limits::MAX_HEAD`]
    HeadSize,
    /// [`limits::MAX_FIELD_LINES`]
    FieldLines,
    /// [`limits::MAX_INTERIM`]
    InterimResponses,
    /// [`limits::MAX_CHUNK_SIZE_DIGITS`]
    ChunkSizeDigits,
    /// [`limits::MAX_CHUNK_EXTENSIONS`]
    ChunkExtensions,
    /// [`limits::MAX_CHUNK_PADDING`]
    ChunkPadding,
    /// [`limits::MAX_TRAILERS`]
    TrailerSize,
    /// [`limits::MAX_TRAILER_LINES`]
    TrailerLines,
}

impl fmt::Display for Limit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use limits::*;
        match self {
            Limit::HeadSize => write!(f, "response head above {MAX_HEAD} octets"),
            Limit::FieldLines => write!(
                f,
                "more than {MAX_FIELD_LINES} field lines in a response head"
            ),
            Limit::InterimResponses => {
                write!(f, "more than {MAX_INTERIM} interim (1xx) responses")
            }
            Limit::ChunkSizeDigits => write!(
                f,
                "chunk size of more than {MAX_CHUNK_SIZE_DIGITS} hex digits"
            ),
            Limit::ChunkExtensions => write!(
                f,
                "more than {MAX_CHUNK_EXTENSIONS} octets of chunk extensions"
            ),
            Limit::ChunkPadding => write!(
                f,
                "more than {MAX_CHUNK_PADDING} octets of padding after a chunk size"
            ),
            Limit::TrailerSize => write!(f, "trailer section above {MAX_TRAILERS} octets"),
            Limit::TrailerLines => write!(f, "more than {MAX_TRAILER_LINES} trailer lines"),
        }?;
        f.write_str(" (limit)")
    }
}

/// Why a response was refused. The connection it came on is not usable
/// afterwards. The octets are not repeated: they may hold a credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    /// A limit of [`limits`] was exceeded.
    Limit(Limit),
    /// The first line is not `HTTP/d.d SP 3DIGIT [SP reason]`.
    StatusLine,
    /// A version other than HTTP/1.0 and HTTP/1.1.
    Version,
    /// A status code that is not three digits of 100 or more.
    StatusCode,
    /// A CR that no LF follows.
    BareCr,
    /// Whitespace before the first field line.
    LeadingWhitespace,
    /// A field line without a colon.
    FieldLine,
    /// Whitespace between a field name and its colon.
    WhitespaceBeforeColon,
    /// A field name that is not a token.
    FieldName,
    /// A control character in a field value.
    FieldValue,
    /// A `Content-Length` that is not one number.
    ContentLength,
    /// `Transfer-Encoding` in an HTTP/1.0 response with a body.
    TransferEncodingInHttp10,
    /// A chunk size that is not hex digits.
    ChunkSize,
    /// A line of the chunked coding that does not end in CRLF, or octets
    /// where the CRLF after a chunk belongs.
    ChunkFraming,
    /// The connection ended before the message did.
    Incomplete,
    /// Not a fault of the server: the parser was asked for a second head
    /// after it returned the final one.
    HeadAlreadyRead,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            DecodeError::Limit(limit) => return limit.fmt(f),
            DecodeError::StatusLine => "invalid status line",
            DecodeError::Version => "unsupported HTTP version",
            DecodeError::StatusCode => "invalid status code",
            DecodeError::BareCr => "bare CR in a response",
            DecodeError::LeadingWhitespace => "whitespace before the first field line",
            DecodeError::FieldLine => "field line without a colon",
            DecodeError::WhitespaceBeforeColon => "whitespace before the colon of a field line",
            DecodeError::FieldName => "invalid field name",
            DecodeError::FieldValue => "invalid field value",
            DecodeError::ContentLength => "invalid Content-Length",
            DecodeError::TransferEncodingInHttp10 => "Transfer-Encoding in an HTTP/1.0 response",
            DecodeError::ChunkSize => "invalid chunk size",
            DecodeError::ChunkFraming => "invalid chunked framing",
            DecodeError::Incomplete => "incomplete message",
            DecodeError::HeadAlreadyRead => "the response head was already read",
        };
        f.write_str(text)
    }
}

impl std::error::Error for DecodeError {}
