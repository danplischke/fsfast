//! The HTTP value types of `fsfast-http-proto`: names, values, methods,
//! status codes and the header map, against the `http` crate.

use ::http as theirs;
use bytes::Bytes;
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
        &long,
    ]
    .into_iter()
    .map(|s| [&ok[..], s].concat())
    .chain([600_u16, 99, 1000, 404].map(|n| n.to_be_bytes().to_vec()))
    .map(|s| ("http_fields", s))
    .collect()
}
