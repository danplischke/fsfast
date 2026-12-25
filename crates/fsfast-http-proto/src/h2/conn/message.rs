//! The request's field block and the checks of a response's (RFC 9113, 8).

use bytes::BytesMut;

use super::types::{Request, SendError, Violation};
use crate::header::{CONTENT_LENGTH, COOKIE, HeaderMap, HeaderName, HeaderValue};
use crate::hpack::{Encoder, Field, FieldRef, Indexing};
use crate::validate::{is_field_value, is_tchar};
use crate::{Method, StatusCode};

/// Fields that belong to an HTTP/1.1 connection (RFC 9113, 8.2.2). `te` is
/// handled apart.
const CONNECTION_SPECIFIC: [&str; 5] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "transfer-encoding",
    "upgrade",
];

const REQUEST_PSEUDO: [&[u8]; 4] = [b":method", b":scheme", b":authority", b":path"];

/// Without SP and HTAB at the ends (RFC 9113, 8.2.1).
fn trim(value: &[u8]) -> &[u8] {
    let mut s = value;
    while let [b' ' | b'\t', rest @ ..] = s {
        s = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = s {
        s = rest;
    }
    s
}

fn authority_ok(authority: &[u8]) -> bool {
    !authority.is_empty()
        && is_field_value(authority)
        && !authority
            .iter()
            .any(|b| matches!(b, b' ' | b'\t' | b'@' | b'/' | b'?' | b'#'))
}

/// `1*DIGIT` that fits into a `u64`.
fn decimal(digits: &[u8]) -> Option<u64> {
    if digits.is_empty() {
        return None;
    }
    digits.iter().try_fold(0_u64, |n, b| {
        let digit = b.checked_sub(b'0').filter(|d| *d <= 9)?;
        n.checked_mul(10)?.checked_add(u64::from(digit))
    })
}

/// The one length all `content-length` fields state.
fn content_length(headers: &HeaderMap) -> Result<Option<u64>, ()> {
    let mut length = None;
    for line in headers.get_all(CONTENT_LENGTH).iter() {
        for element in line.as_bytes().split(|b| *b == b',') {
            let n = decimal(trim(element)).ok_or(())?;
            if length.is_some_and(|l| l != n) {
                return Err(());
            }
            length = Some(n);
        }
    }
    Ok(length)
}

/// Check `request` and return the length its content must have, if it says.
pub(super) fn check_request(request: &Request<'_>) -> Result<Option<u64>, SendError> {
    let invalid = |what| Err(SendError::Invalid(what));
    if *request.method == Method::CONNECT {
        return invalid("CONNECT over HTTP/2 is not supported");
    }
    if !matches!(request.scheme, "http" | "https") {
        return invalid("scheme");
    }
    let path = request.path.as_bytes();
    let path_ok =
        path.first() == Some(&b'/') || (path == b"*" && *request.method == Method::OPTIONS);
    if !path_ok || path.iter().any(|b| matches!(b, 0..=b' ' | 0x7f | b'#')) {
        return invalid("path");
    }
    let mut hosts = request.headers.get_all("host").iter();
    let host = hosts.next();
    if hosts.next().is_some() {
        return invalid("two Host fields");
    }
    let authority = host.map_or(request.authority.as_bytes(), |h| trim(h.as_bytes()));
    if !authority_ok(authority) {
        return invalid("authority");
    }
    let Ok(length) = content_length(request.headers) else {
        return invalid("content-length");
    };
    if request.end_stream && length.is_some_and(|l| l != 0) {
        return invalid("content-length without content");
    }
    Ok(length)
}

/// Append the field block of a request that [`check_request`] passed: the
/// pseudo-header fields first and once, then the fields.
pub(super) fn encode_request(encoder: &mut Encoder, request: &Request<'_>, out: &mut BytesMut) {
    let authority = request
        .headers
        .get("host")
        .map_or(request.authority.as_bytes(), |h| trim(h.as_bytes()));
    let pseudo = [
        FieldRef::new(b":method", request.method.as_str().as_bytes()),
        FieldRef::new(b":scheme", request.scheme.as_bytes()),
        FieldRef::new(b":authority", authority),
        FieldRef::new(b":path", request.path.as_bytes()),
    ];
    // What the `Connection` field names goes with it.
    let named: Vec<&[u8]> = request
        .headers
        .get_all("connection")
        .iter()
        .flat_map(|v| v.as_bytes().split(|b| *b == b','))
        .map(trim)
        .collect();
    let fields = request.headers.iter().filter_map(|(name, value)| {
        let name = name.as_str();
        let value_bytes = trim(value.as_bytes());
        let dropped = name == "host"
            || CONNECTION_SPECIFIC.contains(&name)
            || (name == "te" && !value_bytes.eq_ignore_ascii_case(b"trailers"))
            || named
                .iter()
                .any(|n| n.eq_ignore_ascii_case(name.as_bytes()));
        (!dropped).then_some(FieldRef {
            name: name.as_bytes(),
            value: value_bytes,
            indexing: if value.is_sensitive() || name == COOKIE.as_str() {
                Indexing::Never
            } else {
                Indexing::Auto
            },
        })
    });
    encoder.encode(pseudo.into_iter().chain(fields), out);
}

/// The fields of one received block, checked as they come out of HPACK.
#[derive(Debug, Default)]
pub(super) struct Received {
    status: Option<StatusCode>,
    /// The request pseudo-header fields seen, one bit each.
    request_pseudo: u8,
    pub(super) headers: HeaderMap,
    regular: bool,
    /// The first rule that was broken; the rest of the block is still
    /// decoded, for the table's sake.
    broken: Option<&'static str>,
}

impl Received {
    pub(super) fn field(&mut self, field: Field) {
        if self.broken.is_none() {
            self.broken = self.add(field).err();
        }
    }

    fn add(&mut self, field: Field) -> Result<(), &'static str> {
        let Field { name, value } = field;
        if value.iter().any(|b| matches!(b, 0 | b'\r' | b'\n')) {
            return Err("NUL, CR or LF in a field value");
        }
        if name.first() == Some(&b':') {
            if self.regular {
                return Err("pseudo-header field after a field");
            }
            if name.as_ref() != b":status" {
                // A request's pseudo-header field in a response is ignored,
                // as today's client does (plan, O16 line 12).
                let bit = REQUEST_PSEUDO.iter().position(|p| *p == name.as_ref());
                let bit = 1 << bit.ok_or("unknown pseudo-header field")?;
                if self.request_pseudo & bit != 0 {
                    return Err("pseudo-header field twice");
                }
                self.request_pseudo |= bit;
                return Ok(());
            }
            if self.status.is_some() {
                return Err("two :status fields");
            }
            let code = decimal(&value)
                .filter(|_| value.len() == 3)
                .and_then(|n| u16::try_from(n).ok())
                .and_then(|n| StatusCode::from_u16(n).ok())
                .ok_or("invalid :status")?;
            self.status = Some(code);
            return Ok(());
        }
        self.regular = true;
        // RFC 9113, 8.2.1 allows '"' and the value types do not: such a field
        // is left out (plan, O16 line 14).
        let token = !name.is_empty()
            && name
                .iter()
                .all(|b| (is_tchar(*b) && !b.is_ascii_uppercase()) || *b == b'"');
        if !token {
            return Err("invalid field name");
        }
        let text: &[u8] = &name;
        if CONNECTION_SPECIFIC.iter().any(|n| n.as_bytes() == text)
            || (text == b"te" && value.as_ref() != b"trailers")
        {
            return Err("connection-specific field");
        }
        let value = HeaderValue::from_shared(value).map_err(|_| "control character in a value")?;
        if let Ok(name) = HeaderName::from_shared(name) {
            self.headers.append(name, value);
        }
        Ok(())
    }

    /// The head of a response.
    pub(super) fn head(&mut self) -> Result<StatusCode, Violation> {
        if let Some(what) = self.broken {
            return Err(Violation::Malformed(what));
        }
        self.status.ok_or(Violation::Malformed("no :status"))
    }

    /// A trailer section. Pseudo-header fields in one are not refused, as
    /// today's client does not (plan, O16 line 12).
    pub(super) fn trailers(&self) -> Result<(), Violation> {
        match self.broken {
            Some(what) => Err(Violation::Malformed(what)),
            None => Ok(()),
        }
    }

    /// The length the content of a final response must have. A response to
    /// `HEAD` has none whatever it states; for a 204 and a 304 nothing is
    /// demanded, as today (plan, O16 line 12).
    pub(super) fn expected(
        &self,
        status: StatusCode,
        head_request: bool,
    ) -> Result<Option<u64>, Violation> {
        let mut length = None;
        for line in self.headers.get_all(CONTENT_LENGTH).iter() {
            let n = decimal(line.as_bytes())
                .filter(|n| length.is_none_or(|l| l == *n))
                .ok_or(Violation::Malformed("invalid content-length"))?;
            length = Some(n);
        }
        Ok(if head_request {
            Some(0)
        } else if matches!(status.as_u16(), 204 | 304) {
            None
        } else {
            length
        })
    }
}
