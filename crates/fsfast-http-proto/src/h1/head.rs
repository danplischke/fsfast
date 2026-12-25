//! The response head.

use std::ops::Range;

use bytes::BytesMut;

use super::fields::{
    TRANSFER_ENCODING, chunked_is_final, content_length, field_line, has_option, trim_ows,
};
use super::limits::{MAX_FIELD_LINES, MAX_HEAD, MAX_INTERIM};
use super::{DecodeError, Limit};
use crate::header::{CONTENT_LENGTH, HeaderMap, HeaderName, HeaderValue};
use crate::validate::is_field_value;
use crate::{Method, StatusCode, Version};

/// How the body of a response is delimited (RFC 9112, 6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyKind {
    /// There is none.
    Empty,
    /// As many octets as `Content-Length` says.
    Length(u64),
    /// The chunked coding.
    Chunked,
    /// Everything up to the end of the connection.
    UntilClose,
    /// A 2xx to CONNECT: what follows belongs to the tunnel.
    Tunnel,
}

/// The head of a final response.
#[derive(Debug, Clone)]
pub struct ResponseHead {
    /// HTTP/1.0 or HTTP/1.1.
    pub version: Version,
    /// The status code.
    pub status: StatusCode,
    /// The fields as received, their values sharing the read buffer. A
    /// `Content-Length` next to a `Transfer-Encoding`, which overrides it,
    /// is left out.
    pub headers: HeaderMap,
    /// How the body that follows is delimited.
    pub body: BodyKind,
    /// Whether the message leaves the connection usable for another request,
    /// once the body was read to its end. An HTTP/1.0 response does so only
    /// with `Connection: keep-alive`.
    pub persistent: bool,
}

/// Where a field stands in the buffer.
#[derive(Debug)]
struct Field {
    name: Range<usize>,
    value: Value,
}

#[derive(Debug)]
enum Value {
    Slice(Range<usize>),
    /// A folded value, put together (RFC 9112, 5.2).
    Folded(Vec<u8>),
}

/// Reads the response to one request. After the final head, or an error, it
/// reads nothing more: what follows the response is never another one.
#[derive(Debug)]
pub struct ResponseParser {
    head_request: bool,
    connect_request: bool,
    /// Octets of the buffer already searched for a line end.
    scanned: usize,
    /// Where the line that is not complete yet begins.
    line_start: usize,
    status: Option<(Version, StatusCode)>,
    fields: Vec<Field>,
    interims: usize,
    /// `Connection: close` on an interim response.
    close: bool,
    done: bool,
    failed: Option<DecodeError>,
    /// Octets that were searched for a line end, all calls together.
    #[cfg(test)]
    searched: usize,
}

impl ResponseParser {
    /// The parser for the response to a request with `method`.
    #[must_use]
    pub fn new(method: &Method) -> Self {
        ResponseParser {
            head_request: *method == Method::HEAD,
            connect_request: *method == Method::CONNECT,
            scanned: 0,
            line_start: 0,
            status: None,
            fields: Vec::new(),
            interims: 0,
            close: false,
            done: false,
            failed: None,
            #[cfg(test)]
            searched: 0,
        }
    }

    /// Read on in `buf`, which holds what arrived and is not taken yet.
    /// Between calls the caller only appends to it.
    ///
    /// `Ok(None)` means the head is not complete. With the head, its octets
    /// (and those of interim responses before it) are taken from `buf`, and
    /// the parser is done: asked again it says
    /// [`DecodeError::HeadAlreadyRead`].
    pub fn parse(&mut self, buf: &mut BytesMut) -> Result<Option<ResponseHead>, DecodeError> {
        if let Some(e) = self.failed {
            return Err(e);
        }
        if self.done {
            return Err(DecodeError::HeadAlreadyRead);
        }
        self.lines(buf).inspect_err(|e| self.failed = Some(*e))
    }

    /// The connection ended before the head was complete.
    pub fn eof(&mut self) -> DecodeError {
        if self.done {
            return DecodeError::HeadAlreadyRead;
        }
        *self.failed.get_or_insert(DecodeError::Incomplete)
    }

    fn lines(&mut self, buf: &mut BytesMut) -> Result<Option<ResponseHead>, DecodeError> {
        loop {
            if self.status.is_none() {
                check_start(buf.get(self.line_start..buf.len().min(MAX_HEAD)))?;
            }
            let unscanned = buf.get(self.scanned..).unwrap_or_default();
            let found = find_lf(unscanned);
            #[cfg(test)]
            {
                self.searched += found.map_or(unscanned.len(), |lf| lf + 1);
            }
            let Some(lf) = found else {
                self.scanned = buf.len();
                if buf.len() > MAX_HEAD {
                    return Err(DecodeError::Limit(Limit::HeadSize));
                }
                return Ok(None);
            };
            let end = self.scanned + lf + 1;
            if end > MAX_HEAD {
                return Err(DecodeError::Limit(Limit::HeadSize));
            }
            let start = self.line_start;
            (self.scanned, self.line_start) = (end, end);
            let mut line = buf.get(start..end - 1).unwrap_or_default();
            if let [rest @ .., b'\r'] = line {
                line = rest;
            }
            if line.contains(&b'\r') {
                return Err(DecodeError::BareCr);
            }
            match self.status {
                // Empty lines before the status line are skipped.
                None if line.is_empty() => {}
                None => self.status = Some(status_line(line)?),
                Some(status) if line.is_empty() => {
                    if let Some(head) = self.head(buf, status)? {
                        return Ok(Some(head));
                    }
                }
                Some(_) => self.field(buf, start, start + line.len())?,
            }
        }
    }

    /// Note the field line at `start..end` of `buf`.
    fn field(&mut self, buf: &[u8], start: usize, end: usize) -> Result<(), DecodeError> {
        let line = buf.get(start..end).unwrap_or_default();
        if let [b' ' | b'\t', ..] = line {
            let field = self
                .fields
                .last_mut()
                .ok_or(DecodeError::LeadingWhitespace)?;
            let more = trim_ows(line);
            if !is_field_value(more) {
                return Err(DecodeError::FieldValue);
            }
            if let Value::Slice(range) = &field.value {
                let first = buf.get(range.clone()).unwrap_or_default();
                field.value = Value::Folded(first.to_vec());
            }
            if let Value::Folded(value) = &mut field.value
                && !more.is_empty()
            {
                if !value.is_empty() {
                    value.push(b' ');
                }
                value.extend_from_slice(more);
            }
            return Ok(());
        }
        if self.fields.len() == MAX_FIELD_LINES {
            return Err(DecodeError::Limit(Limit::FieldLines));
        }
        let (name, value) = field_line(line)?;
        // Both are parts of the line: find where.
        let at = |part: &[u8]| {
            let from = start + (part.as_ptr() as usize - line.as_ptr() as usize);
            from..from + part.len()
        };
        if self.fields.is_empty() {
            // Few responses have more; growing from one costs more.
            self.fields.reserve(24);
        }
        self.fields.push(Field {
            name: at(name),
            value: Value::Slice(at(value)),
        });
        Ok(())
    }

    /// The empty line was read: `None` for an interim response.
    fn head(
        &mut self,
        buf: &mut BytesMut,
        (version, status): (Version, StatusCode),
    ) -> Result<Option<ResponseHead>, DecodeError> {
        // Names are put into lower case where they stand, so that none of
        // them needs a copy.
        for field in &self.fields {
            if let Some(name) = buf.get_mut(field.name.clone()) {
                name.make_ascii_lowercase();
            }
        }
        let octets = buf.split_to(self.scanned).freeze();
        (self.scanned, self.line_start, self.status) = (0, 0, None);
        let mut headers = HeaderMap::with_capacity(self.fields.len());
        for field in self.fields.drain(..) {
            // `field_line` checked it.
            let name = HeaderName::from_checked(octets.slice(field.name));
            let value = match field.value {
                Value::Slice(range) => HeaderValue::from_shared(octets.slice(range)),
                Value::Folded(value) => HeaderValue::from_shared(value.into()),
            };
            headers.append(name, value.map_err(|_| DecodeError::FieldValue)?);
        }
        self.close |= has_option(&headers, "close");
        // 101 is final: nothing of HTTP follows it.
        if status.is_informational() && status != StatusCode::SWITCHING_PROTOCOLS {
            if self.interims == MAX_INTERIM {
                return Err(DecodeError::Limit(Limit::InterimResponses));
            }
            self.interims += 1;
            return Ok(None);
        }
        let keeps =
            !self.close && (version == Version::HTTP_11 || has_option(&headers, "keep-alive"));
        let (body, persistent) = self.framing(version, status, &headers, keeps)?;
        // Transfer-Encoding overrides Content-Length, and as today's client
        // we do not pass on the field that was overridden.
        if headers.contains_key(TRANSFER_ENCODING) {
            headers.remove(CONTENT_LENGTH);
        }
        self.done = true;
        Ok(Some(ResponseHead {
            version,
            status,
            headers,
            body,
            persistent,
        }))
    }

    /// RFC 9112, 6.3, in its order: the body and whether the connection stays.
    fn framing(
        &self,
        version: Version,
        status: StatusCode,
        headers: &HeaderMap,
        keeps: bool,
    ) -> Result<(BodyKind, bool), DecodeError> {
        if status == StatusCode::SWITCHING_PROTOCOLS {
            return Ok((BodyKind::Empty, false));
        }
        if self.connect_request && status.is_success() {
            return Ok((BodyKind::Tunnel, false));
        }
        let coded = chunked_is_final(headers);
        // An HTTP/1.0 peer may not have understood the coding it passes on.
        let faulty = version == Version::HTTP_10 && coded.is_some();
        if self.head_request
            || status == StatusCode::NO_CONTENT
            || status == StatusCode::NOT_MODIFIED
        {
            return Ok((BodyKind::Empty, keeps && !faulty));
        }
        if faulty {
            return Err(DecodeError::TransferEncodingInHttp10);
        }
        Ok(match coded {
            // With both fields, one of the two ends may be wrong: not again.
            Some(true) => (
                BodyKind::Chunked,
                keeps && !headers.contains_key(CONTENT_LENGTH),
            ),
            Some(false) => (BodyKind::UntilClose, false),
            None => match content_length(headers)? {
                Some(n) => (BodyKind::Length(n), keeps),
                None => (BodyKind::UntilClose, false),
            },
        })
    }
}

/// Where the first LF is: sixteen octets at a time, which the compiler turns
/// into vector instructions, then one by one within the sixteen.
fn find_lf(s: &[u8]) -> Option<usize> {
    let without = s
        .as_chunks::<16>()
        .0
        .iter()
        .take_while(|c| !c.iter().fold(false, |lf, b| lf | (*b == b'\n')))
        .count()
        * 16;
    let rest = s.get(without..)?;
    Some(without + rest.iter().position(|b| *b == b'\n')?)
}

/// Refuse what cannot become a status line before its line end comes: a
/// server that sends a body without a head is not waited for.
fn check_start(line: Option<&[u8]>) -> Result<(), DecodeError> {
    match line {
        None | Some([] | [b'\r' | b'\n', ..]) => Ok(()),
        Some(line) if line.iter().zip(b"HTTP/").all(|(a, b)| a == b) => Ok(()),
        Some(_) => Err(DecodeError::StatusLine),
    }
}

/// `HTTP-version SP status-code SP [ reason-phrase ]`; the last SP may be
/// missing with the phrase. The phrase is checked and dropped.
fn status_line(line: &[u8]) -> Result<(Version, StatusCode), DecodeError> {
    let Some([major, b'.', minor, b' ', rest @ ..]) = line.strip_prefix(b"HTTP/") else {
        return Err(DecodeError::StatusLine);
    };
    if !major.is_ascii_digit() || !minor.is_ascii_digit() {
        return Err(DecodeError::StatusLine);
    }
    let version = match (major, minor) {
        (b'1', b'0') => Version::HTTP_10,
        (b'1', b'1') => Version::HTTP_11,
        _ => return Err(DecodeError::Version),
    };
    let (code, reason) = match rest {
        [a, b, c] => ([*a, *b, *c], &[][..]),
        [a, b, c, b' ', reason @ ..] => ([*a, *b, *c], reason),
        _ => return Err(DecodeError::StatusCode),
    };
    if !code.iter().all(u8::is_ascii_digit) {
        return Err(DecodeError::StatusCode);
    }
    let code = code.iter().fold(0_u16, |n, d| n * 10 + u16::from(d - b'0'));
    let status = StatusCode::from_u16(code).map_err(|_| DecodeError::StatusCode)?;
    if !is_field_value(reason) {
        return Err(DecodeError::StatusLine);
    }
    Ok((version, status))
}

#[cfg(test)]
mod tests {
    use super::*;

    // plan: C5
    // spec: none
    // A head that arrives octet by octet is searched for line ends once: a
    // count, not a time.
    #[test]
    fn every_octet_of_a_head_is_searched_once() {
        let wire = format!(
            "HTTP/1.1 200 OK\r\nx: {}\r\ny: 1\r\n 2\r\n\r\n",
            "v".repeat(5000)
        );
        let mut parser = ResponseParser::new(&Method::GET);
        let mut buf = BytesMut::new();
        let mut done = false;
        for octet in wire.bytes() {
            buf.extend_from_slice(&[octet]);
            done |= matches!(parser.parse(&mut buf), Ok(Some(_)));
        }
        assert!(done);
        assert_eq!(parser.searched, wire.len());
    }
}
