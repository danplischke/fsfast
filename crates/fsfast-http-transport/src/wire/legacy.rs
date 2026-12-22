//! Conversions between our HTTP types and those of the `http` crate, which
//! reqwest speaks. What our types hold, the `http` crate's hold too, except
//! that its map has a limit on the number of names: more are an error.
//!
//! The other way there is one difference: the `http` crate takes a `"` in a
//! name that came over HTTP/2, where HTTP/2 itself asks only for the minimal
//! check of RFC 9113, 8.2.1. It is no token (RFC 9110, 5.1) and our types
//! refuse it. The server has acted on the request by then, so such a field
//! is left out of the response and the request does not fail.
//!
//! They run once or twice per request, so they are built not to allocate per
//! field: values cross to reqwest without a copy, and the header fields of a
//! response are copied into one buffer.

use bytes::Bytes;
use fsfast_core::{Error, Result};
use fsfast_http_proto::header::{HeaderMap, HeaderName, HeaderValue};
use fsfast_http_proto::{Method, StatusCode, Version};
use reqwest::header as theirs;

/// The method as reqwest takes it.
pub(crate) fn method(m: &Method) -> Result<reqwest::Method> {
    Ok(match *m {
        Method::GET => reqwest::Method::GET,
        Method::HEAD => reqwest::Method::HEAD,
        Method::POST => reqwest::Method::POST,
        Method::PUT => reqwest::Method::PUT,
        Method::DELETE => reqwest::Method::DELETE,
        _ => reqwest::Method::from_bytes(m.as_str().as_bytes())
            .map_err(|e| Error::invalid_input(e.to_string()))?,
    })
}

/// An empty map with room for `names` names and a Content-Length, which the
/// caller may add.
fn room(names: usize) -> Result<theirs::HeaderMap> {
    theirs::HeaderMap::try_with_capacity(names.saturating_add(1)).map_err(too_many)
}

fn too_many(_: theirs::MaxSizeReached) -> Error {
    Error::invalid_input("too many header fields")
}

/// The header fields as reqwest takes them, in the same order and with
/// secrets marked as such.
pub(crate) fn headers(map: &HeaderMap) -> Result<theirs::HeaderMap> {
    let mut out = room(map.keys_len())?;
    for (name, value) in map {
        // Of a constant (almost every name) nothing is copied. It cannot
        // panic: our constants were held to the same rule or a stricter one.
        let name = match name.as_static() {
            Some(text) => theirs::HeaderName::from_static(text),
            None => theirs::HeaderName::from_bytes(name.as_bytes())
                .map_err(|e| Error::invalid_input(e.to_string()))?,
        };
        let mut v = theirs::HeaderValue::from_maybe_shared(value.to_shared())
            .map_err(|e| Error::invalid_input(e.to_string()))?;
        v.set_sensitive(value.is_sensitive());
        out.try_append(name, v).map_err(too_many)?;
    }
    Ok(out)
}

/// What stands before the body of a response.
#[derive(Debug)]
pub(crate) struct Head {
    pub(crate) status: StatusCode,
    pub(crate) version: Version,
    pub(crate) headers: HeaderMap,
}

/// The head of a response in our types.
pub(crate) fn head(resp: &reqwest::Response) -> Result<Head> {
    Ok(Head {
        status: StatusCode::from_u16(resp.status().as_u16())
            .map_err(|e| Error::protocol(e.to_string()))?,
        version: version(resp.version())?,
        headers: received(resp.headers()),
    })
}

fn version(v: reqwest::Version) -> Result<Version> {
    Ok(match v {
        reqwest::Version::HTTP_09 => Version::HTTP_09,
        reqwest::Version::HTTP_10 => Version::HTTP_10,
        reqwest::Version::HTTP_11 => Version::HTTP_11,
        reqwest::Version::HTTP_2 => Version::HTTP_2,
        reqwest::Version::HTTP_3 => Version::HTTP_3,
        other => return Err(Error::protocol(format!("unknown version {other:?}"))),
    })
}

/// The fields of a response, without those our types refuse.
fn received(map: &theirs::HeaderMap) -> HeaderMap {
    let len = |(n, v): (&theirs::HeaderName, &theirs::HeaderValue)| n.as_str().len() + v.len();
    let mut buf = Vec::with_capacity(map.iter().map(len).sum());
    for (n, v) in map {
        buf.extend_from_slice(n.as_str().as_bytes());
        buf.extend_from_slice(v.as_bytes());
    }
    let mut buf = Bytes::from(buf);
    let mut out = HeaderMap::with_capacity(map.keys_len());
    for (n, v) in map {
        // Both are taken out of the buffer before either is judged: the next
        // field starts after them.
        let (name, value) = (buf.split_to(n.as_str().len()), buf.split_to(v.len()));
        let (Ok(name), Ok(mut value)) = (
            HeaderName::from_shared(name),
            HeaderValue::from_shared(value),
        ) else {
            tracing::debug!(name = n.as_str(), "invalid response header field left out");
            continue;
        };
        value.set_sensitive(v.is_sensitive());
        out.append(name, value);
    }
    out
}

#[cfg(test)]
mod tests {
    use fsfast_core::ErrorKind;

    use super::*;

    fn fields() -> HeaderMap {
        let mut m = HeaderMap::new();
        m.append("Range", HeaderValue::from_static("bytes=0-9"));
        m.append("x-many", HeaderValue::from_static("1"));
        m.append("x-empty", HeaderValue::from_static(""));
        m.append("x-many", HeaderValue::from_bytes(b"\xff\t").unwrap());
        let mut secret = HeaderValue::from_static("hunter2");
        secret.set_sensitive(true);
        m.append("authorization", secret);
        m
    }

    // plan: B7
    // spec: none
    // Nothing is lost on the way to reqwest or back: the order of the
    // fields, repeated and empty ones, octets above 0x7F, and the mark of a
    // secret (which HTTP/2 needs to keep it out of its tables).
    #[test]
    fn b7_fields_cross_the_boundary_unchanged() {
        let ours = fields();
        let theirs = headers(&ours).unwrap();
        let list = |m: &HeaderMap| -> Vec<(String, Vec<u8>, bool)> {
            m.iter()
                .map(|(n, v)| (n.to_string(), v.as_bytes().to_vec(), v.is_sensitive()))
                .collect()
        };
        let crossed: Vec<_> = theirs
            .iter()
            .map(|(n, v)| (n.to_string(), v.as_bytes().to_vec(), v.is_sensitive()))
            .collect();
        assert_eq!(crossed, list(&ours));
        assert_eq!(crossed[1].0, "x-many");
        assert_eq!(crossed[2].0, "x-many", "values of a name stay together");
        assert_eq!(list(&received(&theirs)), crossed);
        for text in [format!("{theirs:?}"), format!("{:?}", received(&theirs))] {
            assert!(!text.contains("hunter2"), "{text}");
        }
    }

    // plan: B7
    // spec: none
    // Too many fields are an error of the request, not a panic: the `http`
    // crate's map holds 24,576 names at most (`HeaderMap::with_capacity`
    // panics beyond).
    #[test]
    fn b7_more_fields_than_the_stack_holds_are_an_error() {
        assert!(room(24_575).is_ok());
        for names in [24_576, 1 << 20, usize::MAX] {
            let e = room(names).unwrap_err();
            assert_eq!(e.kind(), ErrorKind::InvalidInput, "{names}");
        }
    }

    // plan: B7
    // spec: none
    // The `http` crate takes a double quote in a name that came over
    // HTTP/2. That field is left out; those around it keep their values.
    #[test]
    fn b7_a_name_that_is_no_token_costs_only_its_field() {
        let mut map = theirs::HeaderMap::new();
        for (n, v) in [("a", "1"), ("x\"y", "2"), ("b", "3")] {
            let n = theirs::HeaderName::from_lowercase(n.as_bytes()).unwrap();
            map.append(n, theirs::HeaderValue::from_static(v));
        }
        let got = received(&map);
        assert_eq!(format!("{got:?}"), r#"{"a": "1", "b": "3"}"#);
    }

    // plan: B7
    // spec: none
    #[test]
    fn b7_methods_and_versions_cross_the_boundary() {
        for m in [
            Method::GET,
            Method::HEAD,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::CONNECT,
            Method::OPTIONS,
            Method::TRACE,
            Method::PATCH,
            Method::from_bytes(b"PROPFIND").unwrap(),
            Method::from_bytes(b"get").unwrap(),
        ] {
            assert_eq!(method(&m).unwrap().as_str(), m.as_str());
        }
        for (theirs, ours) in [
            (reqwest::Version::HTTP_09, Version::HTTP_09),
            (reqwest::Version::HTTP_10, Version::HTTP_10),
            (reqwest::Version::HTTP_11, Version::HTTP_11),
            (reqwest::Version::HTTP_2, Version::HTTP_2),
            (reqwest::Version::HTTP_3, Version::HTTP_3),
        ] {
            assert_eq!(version(theirs).unwrap(), ours);
        }
    }
}
