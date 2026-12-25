//! The HTTP value types of `fsfast-http-proto`: names, values, methods,
//! status codes and the header map, against the `http` crate; the list-based
//! framing fields, against a second reading of them; and the HTTP/1.1
//! request head encoder, which what it writes must give back.

use ::http as theirs;
use bytes::Bytes;
use bytes::BytesMut;
use fsfast_http_proto::h1::{
    BodyKind, DecodeError, RequestBody, RequestHead, ResponseParser, Target, encode_request_head,
    has_option,
};
use fsfast_http_proto::header::{HeaderMap, HeaderName, HeaderValue};
use fsfast_http_proto::{Method, StatusCode};

use crate::alloc::{Budget, check};

/// `s` as a name: both crates accept it, with the same text, or neither.
fn name(s: &[u8]) -> Option<(HeaderName, theirs::HeaderName)> {
    let (ours, oracle) = (
        HeaderName::from_bytes(s).ok(),
        theirs::HeaderName::from_bytes(s).ok(),
    );
    assert_eq!(
        ours.as_ref().map(HeaderName::as_str),
        oracle.as_ref().map(theirs::HeaderName::as_str),
        "name {s:x?}"
    );
    let shared = HeaderName::from_shared(Bytes::copy_from_slice(s)).ok();
    assert_eq!(shared, ours, "shared name {s:x?}");
    ours.zip(oracle)
}

/// `s` as a value: both crates accept it, with the same octets, or neither.
fn value(s: &[u8]) -> Option<(HeaderValue, theirs::HeaderValue)> {
    let (ours, oracle) = (
        HeaderValue::from_bytes(s).ok(),
        theirs::HeaderValue::from_bytes(s).ok(),
    );
    assert_eq!(
        ours.as_ref().map(HeaderValue::as_bytes),
        oracle.as_ref().map(theirs::HeaderValue::as_bytes),
        "value {s:x?}"
    );
    let (ours, oracle) = ours.zip(oracle)?;
    assert_eq!(ours.as_bytes(), s);
    assert!(
        !s.iter().any(|b| matches!(b, b'\r' | b'\n' | 0)),
        "a line end in a value: {s:x?}"
    );
    assert_eq!(ours.to_str().ok(), oracle.to_str().ok(), "text of {s:x?}");
    Some((ours, oracle))
}

fn method(s: &[u8]) {
    let ours = Method::from_bytes(s).ok();
    let oracle = theirs::Method::from_bytes(s).ok();
    assert_eq!(
        ours.as_ref().map(Method::as_str),
        oracle.as_ref().map(theirs::Method::as_str),
        "method {s:x?}"
    );
}

fn same_fields(ours: &HeaderMap, oracle: &theirs::HeaderMap) {
    assert_eq!(ours.len(), oracle.len());
    let a = ours.iter().map(|(n, v)| (n.as_str(), v.as_bytes()));
    let b = oracle.iter().map(|(n, v)| (n.as_str(), v.as_bytes()));
    assert!(a.eq(b), "{ours:?} is not {oracle:?}");
}

/// The elements of all lines of `name`, read a second way: joined, then
/// split at commas.
fn elements(fields: &HeaderMap, name: &str) -> Vec<Vec<u8>> {
    let lines: Vec<&[u8]> = fields.get_all(name).iter().map(|v| v.as_bytes()).collect();
    lines
        .join(&b","[..])
        .split(|b| *b == b',')
        .map(|e| {
            let ows = |b: &u8| matches!(b, b' ' | b'\t');
            let start = e.iter().position(|b| !ows(b)).unwrap_or(e.len());
            let end = e.iter().rposition(|b| !ows(b)).map_or(start, |i| i + 1);
            e[start..end].to_vec()
        })
        .collect()
}

/// The list-based fields, read by `has_option` and, for the two that frame a
/// message, by the response parser: `fields` in an HTTP/1.1 response.
fn lists(fields: &HeaderMap) {
    let options = elements(fields, "connection");
    assert_eq!(
        has_option(fields, "close"),
        options.iter().any(|e| e.eq_ignore_ascii_case(b"close"))
    );
    let mut wire = b"HTTP/1.1 200 OK\r\n".to_vec();
    let mut lines = 0;
    for (name, value) in fields {
        if ["connection", "transfer-encoding", "content-length"].contains(&name.as_str()) {
            lines += 1;
            for part in [name.as_bytes(), b": ", value.as_bytes(), b"\r\n"] {
                wire.extend_from_slice(part);
            }
        }
    }
    wire.extend_from_slice(b"\r\n");
    if lines > 100 {
        return;
    }
    let got = ResponseParser::new(&Method::GET).parse(&mut BytesMut::from(&wire[..]));
    let close = options.iter().any(|e| e.eq_ignore_ascii_case(b"close"));
    let coding = fields.contains_key("transfer-encoding").then(|| {
        elements(fields, "transfer-encoding")
            .iter()
            .rfind(|e| !e.is_empty())
            .is_some_and(|e| e.eq_ignore_ascii_case(b"chunked"))
    });
    let lengths: Option<Vec<Option<u64>>> = fields.contains_key("content-length").then(|| {
        elements(fields, "content-length")
            .iter()
            .map(|e| {
                let digits = !e.is_empty() && e.iter().all(u8::is_ascii_digit);
                let text = std::str::from_utf8(e).ok().filter(|_| digits);
                text.and_then(|t| t.parse().ok())
            })
            .collect()
    });
    let want = match (coding, lengths) {
        (Some(true), length) => Ok((BodyKind::Chunked, !close && length.is_none())),
        (Some(false), _) => Ok((BodyKind::UntilClose, false)),
        (None, None) => Ok((BodyKind::UntilClose, false)),
        (None, Some(all)) => match all[0] {
            Some(n) if all.iter().all(|m| *m == Some(n)) => Ok((BodyKind::Length(n), !close)),
            _ => Err(DecodeError::ContentLength),
        },
    };
    // A head that the values make longer than the limit says nothing.
    if wire.len() <= 400_000 {
        let got = got.map(|head| head.map(|h| (h.body, h.persistent)));
        assert_eq!(got, want.map(Some));
    }
}

/// What the encoder writes holds CR LF only as line ends, and reads back as
/// the fields it was given.
fn request(fields: &HeaderMap, text: &str) {
    for (target, host) in [("/", "h"), (text, "h"), ("/", text)] {
        let head = RequestHead {
            method: &Method::GET,
            target: Target::Origin(target),
            host,
            headers: fields,
            body: RequestBody::Empty,
        };
        let mut out = Vec::new();
        if encode_request_head(&head, &mut out).is_err() {
            assert!(out.is_empty(), "written before the refusal");
            continue;
        }
        let mut lines = Vec::new();
        let mut rest = &out[..];
        while let Some(end) = rest.windows(2).position(|w| w == b"\r\n") {
            lines.push(&rest[..end]);
            rest = &rest[end + 2..];
        }
        assert!(rest.is_empty());
        assert!(
            !lines
                .iter()
                .any(|l| l.contains(&b'\r') || l.contains(&b'\n')),
            "a bare line end"
        );
        assert_eq!(lines.pop(), Some(&b""[..]));
        assert!(!lines.contains(&&b""[..]), "the head ends early");
        assert_eq!(lines[0], format!("GET {target} HTTP/1.1").as_bytes());
        let host = fields.get("host").map_or(host.as_bytes(), |v| v.as_bytes());
        let mut want = vec![[b"host: ", host].concat()];
        for (name, value) in fields {
            if *name != "host" {
                want.push([name.as_bytes(), b": ", value.as_bytes()].concat());
            }
        }
        assert_eq!(lines[1..], want);
    }
}

/// Input: the first two octets are a status code; the rest is, as a whole, a
/// name, a value and a method, and, split at LF, field lines `name:value`
/// that build a map. A line that starts with `=` replaces the values of its
/// name, one that starts with `!` removes them, others are added.
pub fn http_fields(data: &[u8]) {
    check("http_fields", data.len(), Budget::DEFAULT, || {
        let (code, rest) = data.split_at(data.len().min(2));
        if let &[hi, lo] = code {
            let n = u16::from_be_bytes([hi, lo]);
            let ours = StatusCode::from_u16(n).ok().map(|s| s.to_string());
            let oracle = theirs::StatusCode::from_u16(n).ok().map(|s| s.to_string());
            assert_eq!(ours, oracle, "status {n}");
        }
        name(rest);
        value(rest);
        method(rest);

        let mut ours = HeaderMap::new();
        let mut oracle = theirs::HeaderMap::new();
        for line in rest.split(|b| *b == b'\n') {
            let (op, line) = match line {
                [op @ (b'=' | b'!'), line @ ..] => (*op, line),
                line => (b'+', line),
            };
            let colon = line.iter().position(|b| *b == b':').unwrap_or(line.len());
            let Some((n, tn)) = name(&line[..colon]) else {
                continue;
            };
            let Some((v, tv)) = value(line.get(colon + 1..).unwrap_or_default()) else {
                continue;
            };
            match op {
                b'=' => {
                    ours.insert(n, v);
                    oracle.insert(tn, tv);
                }
                b'!' => {
                    let gone = ours.remove(&n).map(|v| v.as_bytes().to_vec());
                    assert_eq!(gone, oracle.remove(&tn).map(|v| v.as_bytes().to_vec()));
                }
                _ => assert_eq!(ours.append(n, v), oracle.append(tn, tv)),
            }
        }
        same_fields(&ours, &oracle);
        lists(&ours);
        request(&ours, std::str::from_utf8(rest).unwrap_or_default());
        for n in ours.keys() {
            let all: Vec<_> = ours.get_all(n).iter().map(HeaderValue::as_bytes).collect();
            let combined = ours.get_combined(n);
            let list = (*n != "set-cookie").then(|| all.join(&b", "[..]));
            assert_eq!(
                combined.as_ref().map(HeaderValue::as_bytes),
                list.as_deref(),
                "{n} combined"
            );
        }
        0
    });
}

/// Seed inputs for `http_fields`.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    let ok = 200_u16.to_be_bytes();
    let mut long = b"x-".to_vec();
    long.extend(std::iter::repeat_n(b'a', 100));
    long.extend_from_slice(b": v");
    [
        &b""[..],
        b"GET",
        b"PROPFIND",
        b"X-Amz-Meta-Name",
        b"text/plain; charset=utf-8",
        b"Host: example.com\nRange: bytes=0-99\nAuthorization: Basic dTpw\n",
        b"Set-Cookie: a=1\nETag: \"abc\"\nset-cookie: b=2\nContent-Length: 5",
        b"a:1\nb:2\nc:3\n!a:\nd:4\n=B:5\nb:6\n!c:\na:7",
        b"x: caf\xc3\xa9\ny: \xff\x80\nz:\tq ",
        b"bad name: 1\nx:\r\ny: \0\n: 2\nz\x7f: 3",
        b"Content-Length: 5, 5\nContent-Length: 05\nConnection: a, Close",
        b"Transfer-Encoding: gzip\nTransfer-Encoding: chunked, ,\nContent-Length: 1,2",
        b"/a?b",
        b"/a b\r\nx: y",
        &long,
    ]
    .into_iter()
    .map(|s| [&ok[..], s].concat())
    .chain([600_u16, 99, 1000, 404].map(|n| n.to_be_bytes().to_vec()))
    .map(|s| ("http_fields", s))
    .collect()
}
