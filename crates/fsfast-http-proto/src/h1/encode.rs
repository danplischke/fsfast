//! The request head and the chunked request body.

use std::fmt;

use crate::Method;
use crate::header::{
    AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, COOKIE, HeaderMap, HeaderName, HeaderValue,
};
use crate::validate::is_token;

const HOST: HeaderName = HeaderName::from_static("host");
const PROXY_AUTHORIZATION: HeaderName = HeaderName::from_static("proxy-authorization");
const TE: HeaderName = HeaderName::from_static("te");
const TRANSFER_ENCODING: HeaderName = HeaderName::from_static("transfer-encoding");

/// The request target in one of the forms of RFC 9112, 3.2, already
/// percent-encoded. It is written as given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target<'a> {
    /// `/path?query`: to an origin, directly or through a tunnel.
    Origin(&'a str),
    /// `http://host/path?query`: to a proxy.
    Absolute(&'a str),
    /// `host:port`: CONNECT and nothing else.
    Authority(&'a str),
    /// `*`: OPTIONS and nothing else.
    Asterisk,
}

/// The body that follows a request head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestBody {
    /// No content. PUT, POST and PATCH then say `content-length: 0`.
    Empty,
    /// Content of this length.
    Length(u64),
    /// Content of unknown length, sent through a [`ChunkedEncoder`]. Only to
    /// a server that is known to speak HTTP/1.1, which the caller checks.
    Chunked,
}

/// What a request head is made of.
#[derive(Debug, Clone, Copy)]
pub struct RequestHead<'a> {
    /// The method.
    pub method: &'a Method,
    /// The target.
    pub target: Target<'a>,
    /// The value of `Host`, unless `headers` has one: the authority of the
    /// target URI, without user information.
    pub host: &'a str,
    /// The caller's fields.
    pub headers: &'a HeaderMap,
    /// The body.
    pub body: RequestBody,
}

/// Why nothing was written. The input is not repeated: it may hold a
/// credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodeError {
    /// The target holds an octet that may not stand in it, or does not have
    /// the shape of its form, or its form does not go with the method.
    Target,
    /// The host is no authority, or there are two `Host` fields.
    Host,
    /// A `Transfer-Encoding` or `TE` field, which only the client sets, or a
    /// `Content-Length` that does not state the body's length.
    FramingField,
    /// Content on a TRACE request, or on an OPTIONS request without a valid
    /// `Content-Type`.
    Content,
    /// A credential on a TRACE request, which the response would repeat.
    Credential,
    /// A chunk after the last one.
    ChunkAfterEnd,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            EncodeError::Target => "invalid request target",
            EncodeError::Host => "invalid Host",
            EncodeError::FramingField => "a framing field that contradicts the request body",
            EncodeError::Content => "content that the method does not allow",
            EncodeError::Credential => "a credential on a TRACE request",
            EncodeError::ChunkAfterEnd => "a chunk after the last chunk",
        })
    }
}

impl std::error::Error for EncodeError {}

/// Visible ASCII: no space, no control, no octet above 0x7E.
fn visible(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, 0x21..=0x7e))
}

fn is_authority_host(host: &str) -> bool {
    !host.is_empty() && visible(host) && !host.contains(['@', '/', '?', '#'])
}

/// `uri-host ":" port` with an explicit decimal port.
fn is_authority_form(s: &str) -> bool {
    s.rsplit_once(':').is_some_and(|(host, port)| {
        is_authority_host(host)
            && (!host.contains(':') || (host.starts_with('[') && host.ends_with(']')))
            && port.bytes().all(|b| b.is_ascii_digit())
            && port.parse::<u16>().is_ok()
    })
}

fn target_text<'a>(method: &Method, target: Target<'a>) -> Option<&'a str> {
    let connect = *method == Method::CONNECT;
    if connect != matches!(target, Target::Authority(_)) {
        return None;
    }
    let (text, ok) = match target {
        Target::Origin(t) => (t, t.starts_with('/')),
        Target::Absolute(t) => {
            let rest = t
                .strip_prefix("http://")
                .or_else(|| t.strip_prefix("https://"));
            let authority = rest.and_then(|r| r.split(['/', '?']).next());
            (t, authority.is_some_and(is_authority_host))
        }
        Target::Authority(t) => (t, is_authority_form(t)),
        Target::Asterisk => ("*", *method == Method::OPTIONS),
    };
    // A fragment is never sent.
    (ok && visible(text) && !text.contains('#')).then_some(text)
}

/// Whether the caller's `Content-Length`, if any, is the one line that states
/// the length of `body`; true also if it has one.
fn caller_length(head: &RequestHead<'_>) -> Result<bool, EncodeError> {
    let mut lines = head.headers.get_all(CONTENT_LENGTH).iter();
    let Some(line) = lines.next() else {
        return Ok(false);
    };
    let length = match head.body {
        RequestBody::Empty => Some(0),
        RequestBody::Length(n) => Some(n),
        RequestBody::Chunked => None,
    };
    let agrees = length.is_some_and(|n| line.as_bytes() == n.to_string().as_bytes());
    if !agrees || lines.next().is_some() || *head.method == Method::CONNECT {
        return Err(EncodeError::FramingField);
    }
    Ok(true)
}

/// `type "/" subtype`, with or without parameters.
fn is_media_type(value: &HeaderValue) -> bool {
    let essence = value.as_bytes().split(|&b| b == b';').next();
    let mut parts = essence
        .unwrap_or_default()
        .trim_ascii()
        .splitn(2, |&b| b == b'/');
    parts.next().is_some_and(is_token) && parts.next().is_some_and(is_token)
}

/// What RFC 9110 asks of a client that sends TRACE (9.3.8) or OPTIONS (9.3.7).
fn check_method(head: &RequestHead<'_>) -> Result<(), EncodeError> {
    if *head.method == Method::TRACE {
        if head.body != RequestBody::Empty {
            return Err(EncodeError::Content);
        }
        let secret = [AUTHORIZATION, PROXY_AUTHORIZATION, COOKIE];
        if (head.headers.iter()).any(|(n, v)| v.is_sensitive() || secret.contains(n)) {
            return Err(EncodeError::Credential);
        }
    }
    let content = !matches!(head.body, RequestBody::Empty | RequestBody::Length(0));
    if *head.method == Method::OPTIONS
        && content
        && !head.headers.get(CONTENT_TYPE).is_some_and(is_media_type)
    {
        return Err(EncodeError::Content);
    }
    Ok(())
}

fn field(out: &mut Vec<u8>, name: &[u8], value: &[u8]) {
    for part in [name, b": ", value, b"\r\n"] {
        out.extend_from_slice(part);
    }
}

/// Append the head of an HTTP/1.1 request to `out`: the request line, `host`,
/// the framing field, the caller's fields and the empty line. On an error
/// nothing is appended.
pub fn encode_request_head(head: &RequestHead<'_>, out: &mut Vec<u8>) -> Result<(), EncodeError> {
    // Everything is checked before the first octet is written.
    let target = target_text(head.method, head.target).ok_or(EncodeError::Target)?;
    let mut hosts = head.headers.get_all(HOST).iter();
    let host = match (hosts.next(), hosts.next()) {
        (Some(value), None) => match value.to_str() {
            Ok(host) if is_authority_host(host) => host.as_bytes(),
            _ => return Err(EncodeError::Host),
        },
        (None, _) if is_authority_host(head.host) => head.host.as_bytes(),
        _ => return Err(EncodeError::Host),
    };
    if head.headers.contains_key(TRANSFER_ENCODING) || head.headers.contains_key(TE) {
        return Err(EncodeError::FramingField);
    }
    if *head.method == Method::CONNECT && head.body != RequestBody::Empty {
        return Err(EncodeError::FramingField);
    }
    check_method(head)?;
    let has_length = caller_length(head)?;

    let fields: usize = head
        .headers
        .iter()
        .map(|(n, v)| n.as_bytes().len() + v.len() + 4)
        .sum();
    // The request line, `host`, a framing line and the empty line.
    out.reserve(head.method.as_str().len() + target.len() + host.len() + fields + 64);
    for part in [
        head.method.as_str().as_bytes(),
        b" ",
        target.as_bytes(),
        b" HTTP/1.1\r\n",
    ] {
        out.extend_from_slice(part);
    }
    field(out, b"host", host);
    let empty_content = matches!(*head.method, Method::PUT | Method::POST | Method::PATCH);
    match head.body {
        RequestBody::Chunked => field(out, b"transfer-encoding", b"chunked"),
        RequestBody::Length(n) if !has_length => {
            field(out, b"content-length", n.to_string().as_bytes());
        }
        RequestBody::Empty if !has_length && empty_content => field(out, b"content-length", b"0"),
        RequestBody::Length(_) | RequestBody::Empty => {}
    }
    for (name, value) in head.headers {
        if *name != HOST {
            field(out, name.as_bytes(), value.as_bytes());
        }
    }
    out.extend_from_slice(b"\r\n");
    Ok(())
}

/// What follows the data of a chunk.
pub const CHUNK_END: &[u8] = b"\r\n";

/// The line before the data of a chunk: its size in hex and CRLF.
#[derive(Debug, Clone, Copy)]
pub struct ChunkHead {
    /// The line, at the end of the array.
    line: [u8; 18],
    start: usize,
}

impl ChunkHead {
    fn new(mut size: usize) -> Self {
        let mut line = *b"0000000000000000\r\n";
        let mut start = 16;
        for digit in line.iter_mut().take(16).rev() {
            *digit = b"0123456789abcdef".get(size % 16).copied().unwrap_or(b'0');
            size /= 16;
            start -= 1;
            if size == 0 {
                break;
            }
        }
        ChunkHead { line, start }
    }

    /// The octets to write.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.line.get(self.start..).unwrap_or_default()
    }
}

/// Frames a body of unknown length. For each piece: [`ChunkHead`], the piece
/// itself, [`CHUNK_END`]; after the last one, [`ChunkedEncoder::finish`].
#[derive(Debug, Default)]
pub struct ChunkedEncoder {
    finished: bool,
}

impl ChunkedEncoder {
    /// An encoder of one body.
    #[must_use]
    pub const fn new() -> Self {
        ChunkedEncoder { finished: false }
    }

    /// The line before a piece of `len` octets. `None` for an empty piece,
    /// which is not to be written: a chunk of size zero ends the body.
    pub fn chunk(&mut self, len: usize) -> Result<Option<ChunkHead>, EncodeError> {
        if self.finished {
            return Err(EncodeError::ChunkAfterEnd);
        }
        Ok((len > 0).then(|| ChunkHead::new(len)))
    }

    /// The last chunk and the empty line, once.
    pub fn finish(&mut self) -> Result<&'static [u8], EncodeError> {
        if std::mem::replace(&mut self.finished, true) {
            return Err(EncodeError::ChunkAfterEnd);
        }
        Ok(b"0\r\n\r\n")
    }
}
