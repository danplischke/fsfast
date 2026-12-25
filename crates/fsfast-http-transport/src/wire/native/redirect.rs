//! Redirects (plan 7.11, E5, E6, D4): the policy of today's client, decision
//! O7 included. A field left behind at another origin stays left behind for
//! the rest of the chain, a caller's `Host` does not follow to another
//! origin, and `Proxy-Authorization` is only ever sent to a proxy. The
//! fragment is inherited (RFC 9110, 10.2.2), which changes the final URL and not the wire.

use fsfast_core::{Error, ErrorKind};
use fsfast_http_proto::header::{HeaderMap, HeaderName, LOCATION};
use fsfast_http_proto::{Method, StatusCode};
use url::Url;

use crate::request::names_no_host;

/// The longest URL a redirect may lead to; beyond it the 3xx is returned, as
/// today's client does (`http::Uri` holds no more).
pub(super) const MAX_LOCATION: usize = 65_534;

pub(super) const PROXY_AUTHORIZATION: HeaderName = HeaderName::from_static("proxy-authorization");

/// The request that follows a response.
#[derive(Debug)]
pub(in crate::wire) struct Hop {
    pub(in crate::wire) method: Method,
    /// Without user information.
    pub(in crate::wire) url: Url,
    /// The content, and the fields about it, stay behind.
    pub(in crate::wire) drop_content: bool,
}

/// A redirect that is an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::wire) enum Refused {
    /// The limit is used up.
    Limit,
    /// The target is neither `http` nor `https`.
    Scheme,
}

impl Refused {
    pub(in crate::wire) fn into_error(self, path: &str) -> Error {
        match self {
            Refused::Limit => {
                Error::new(ErrorKind::Protocol, "redirect error").with_retryable(false)
            }
            Refused::Scheme => Error::new(ErrorKind::InvalidInput, "invalid request"),
        }
        .with_path(path)
    }
}

/// What follows the response `status`, `headers` to `method url`, after
/// `hops` redirects of at most `limit`. `resendable` says that the content is
/// still at hand. `None`: the response is the caller's.
pub(in crate::wire) fn follow(
    method: &Method,
    url: &Url,
    resendable: bool,
    status: StatusCode,
    headers: &HeaderMap,
    hops: usize,
    limit: usize,
) -> Result<Option<Hop>, Refused> {
    let (next, drop_content) = match status.as_u16() {
        301 | 302 if *method == Method::POST => (Method::GET, true),
        303 if *method == Method::HEAD => (Method::HEAD, true),
        303 => (Method::GET, true),
        301 | 302 | 307 | 308 => (method.clone(), false),
        _ => return Ok(None),
    };
    if !drop_content && !resendable {
        return Ok(None);
    }
    // The first line, as UTF-8; what a URL may not hold is percent-encoded by
    // the parser, and CR and LF cannot be in a field value.
    let Some(mut to) = headers
        .get(LOCATION)
        .and_then(|v| std::str::from_utf8(v.as_bytes()).ok())
        .and_then(|v| Some((v, url.join(v).ok()?)))
        // An http URI without a host is invalid (RFC 9110, 4.2.1, 4.2.2).
        .filter(|(v, to)| !(matches!(to.scheme(), "http" | "https") && names_no_host(v)))
        .map(|(_, to)| to)
        .filter(|to| to.as_str().len() <= MAX_LOCATION)
    else {
        return Ok(None);
    };
    if hops >= limit {
        return Err(Refused::Limit);
    }
    if !matches!(to.scheme(), "http" | "https") {
        // `mailto:` and the like have no authority: today's client cannot
        // even make a request of them and returns the response.
        return if to.has_host() {
            Err(Refused::Scheme)
        } else {
            Ok(None)
        };
    }
    // User information of a `Location` is not used. Both calls succeed for an
    // http URL, which has a host.
    let _ = to.set_username("");
    let _ = to.set_password(None);
    if to.fragment().is_none() {
        to.set_fragment(url.fragment());
    }
    Ok(Some(Hop {
        method: next,
        url: to,
        drop_content,
    }))
}

/// Whether two URLs name one origin: scheme, host and port.
pub(in crate::wire) fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// The names of the fields that `hop`, coming from `from`, must not carry.
pub(in crate::wire) fn left_behind(from: &Url, hop: &Hop) -> impl Iterator<Item = &'static str> {
    const CONTENT: [&str; 4] = [
        "content-type",
        "content-length",
        "content-encoding",
        "transfer-encoding",
    ];
    const ORIGIN: [&str; 6] = [
        "authorization",
        "cookie",
        "cookie2",
        "proxy-authorization",
        "www-authenticate",
        "host",
    ];
    let content = CONTENT.into_iter().filter(|_| hop.drop_content);
    let elsewhere = !same_origin(from, &hop.url);
    content.chain(ORIGIN.into_iter().filter(move |_| elsewhere))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fsfast_http_proto::header::HeaderValue;

    // spec: RFC9110:10.2.2:6
    // spec: RFC9110:10.2.2:7
    // The two examples of RFC 9110, 10.2.2, on the fragment of the target.
    #[test]
    fn the_examples_of_rfc_9110_on_fragments() {
        for (target, status, location, then) in [
            (
                "http://www.example.org/~tim",
                303,
                "/People.html#tim",
                "http://www.example.org/People.html#tim",
            ),
            (
                "http://www.example.org/index.html#larry",
                301,
                "http://www.example.net/index.html",
                "http://www.example.net/index.html#larry",
            ),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(LOCATION, HeaderValue::from_static(location));
            let hop = follow(
                &Method::GET,
                &Url::parse(target).unwrap(),
                true,
                StatusCode::from_u16(status).unwrap(),
                &headers,
                0,
                10,
            );
            assert_eq!(hop.unwrap().unwrap().url.as_str(), then);
        }
    }
}
