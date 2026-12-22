//! Conversions between our HTTP types and those of the `http` crate, which
//! reqwest speaks. Both hold their values to the same rules, so none of these
//! fails in practice; if one did, the request would fail with an error.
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

/// The header fields as reqwest takes them, in the same order and with
/// secrets marked as such.
pub(crate) fn headers(map: &HeaderMap) -> Result<theirs::HeaderMap> {
    // One more: the caller may add a Content-Length.
    let mut out = theirs::HeaderMap::with_capacity(map.keys_len() + 1);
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
        out.append(name, v);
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
        headers: received(resp.headers())?,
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

fn received(map: &theirs::HeaderMap) -> Result<HeaderMap> {
    let len = |(n, v): (&theirs::HeaderName, &theirs::HeaderValue)| n.as_str().len() + v.len();
    let mut buf = Vec::with_capacity(map.iter().map(len).sum());
    for (n, v) in map {
        buf.extend_from_slice(n.as_str().as_bytes());
        buf.extend_from_slice(v.as_bytes());
    }
    let mut buf = Bytes::from(buf);
    let mut out = HeaderMap::with_capacity(map.keys_len());
    for (n, v) in map {
        let name = HeaderName::from_shared(buf.split_to(n.as_str().len()))
            .map_err(|e| Error::protocol(e.to_string()))?;
        let mut value = HeaderValue::from_shared(buf.split_to(v.len()))
            .map_err(|e| Error::protocol(e.to_string()))?;
        value.set_sensitive(v.is_sensitive());
        out.append(name, value);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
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
        assert_eq!(list(&received(&theirs).unwrap()), crossed);
        for text in [format!("{theirs:?}"), format!("{:?}", received(&theirs))] {
            assert!(!text.contains("hunter2"), "{text}");
        }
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
