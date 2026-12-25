//! HTTP targets: the HTTP backend's HTML index scraper (page decoding,
//! fsspec's link regexes, link resolution), and header values
//! (`Content-Range`, `Retry-After`, HTTP dates, the ISO 8601 timestamps of
//! the object stores) with round-trip and differential oracles.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use arbitrary::Unstructured;
use fsfast_core::ByteRange;
use fsfast_http::links;
use fsfast_http_transport::header::{CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, HeaderMap};
use fsfast_http_transport::{ContentRange, StatusCode, Url, fuzz_proxy_route};

use crate::alloc::{Budget, check};

const CHARSETS: [Option<&str>; 8] = [
    None,
    Some("text/html"),
    Some("text/html; charset=utf-8"),
    Some("text/html; charset=latin-1"),
    Some("text/html; charset=ascii"),
    Some("text/html; charset=shift_jis"),
    Some("text/html; charset=\"UTF-16\""),
    Some("text/html; charset=bogus"),
];

/// `http_links`: byte 0 selects `simple_links`, `same_scheme` and the
/// page's `Content-Type`; the first line is the page URL, the rest the
/// page body. Oracles: no panic, bounded allocation, every extracted link
/// is a slice of the decoded page, and every resolved child is either an
/// `http(s)` URL or lies below the page URL (fsspec's rules).
pub fn http_links(data: &[u8]) {
    check("http_links", data.len(), Budget::DEFAULT, || {
        let Some((&flags, rest)) = data.split_first() else {
            return 0;
        };
        let nl = rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
        let url = String::from_utf8_lossy(&rest[..nl]);
        let body = rest.get(nl + 1..).unwrap_or(&[]);
        let ct = CHARSETS[usize::from(flags >> 2) % CHARSETS.len()];
        let page = links::decode_page(body, ct);
        let found = links::extract_links(&page, flags & 1 != 0);
        let range = page.as_ptr() as usize..page.as_ptr() as usize + page.len();
        for l in &found {
            assert!(range.contains(&(l.as_ptr() as usize)) || l.is_empty());
        }
        let _ = links::scheme_and_netloc(&url);
        let resolved = links::resolve_links(&url, found.iter().copied(), flags & 2 != 0);
        let below = format!("{}/", url.trim_end_matches('/'));
        for r in &resolved {
            assert!(
                r.starts_with("http") || r.starts_with(&below),
                "resolved link {r:?} is neither absolute nor below {below:?}"
            );
        }
        0
    });
}

/// Whether the `NO_PROXY` list covers `host`, written a second way: the
/// reference of `no_proxy`.
fn covered(no: &str, host: &str) -> bool {
    use std::net::IpAddr;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let octets = |a: &IpAddr| match a {
        IpAddr::V4(a) => a.octets().to_vec(),
        IpAddr::V6(a) => a.octets().to_vec(),
    };
    let bits = |a: &IpAddr| -> Vec<u8> {
        octets(a)
            .iter()
            .flat_map(|o| (0..8).rev().map(move |i| (o >> i) & 1))
            .collect()
    };
    let address: Option<IpAddr> = host.parse().ok();
    for entry in no.split(',').map(str::trim) {
        if entry == "*" {
            return true;
        }
        let network = entry.split_once('/').and_then(|(net, length)| {
            let net: IpAddr = net.parse().ok()?;
            let digits = if net.is_ipv4() { 2 } else { 3 };
            let plain = !length.is_empty()
                && length.len() <= digits
                && length.chars().all(|c| c.is_ascii_digit());
            let length: usize = plain.then(|| length.parse().ok())??;
            (length <= bits(&net).len()).then_some((net, length))
        });
        let hit = if let Some((net, length)) = network {
            address.is_some_and(|a| {
                a.is_ipv4() == net.is_ipv4() && bits(&a)[..length] == bits(&net)[..length]
            })
        } else if let Ok(one) = entry.parse::<IpAddr>() {
            address == Some(one)
        } else if address.is_none() && !entry.is_empty() {
            let name = entry
                .strip_prefix('.')
                .unwrap_or(entry)
                .to_ascii_lowercase();
            let host = host.to_ascii_lowercase();
            host == name || host.ends_with(&format!(".{name}"))
        } else {
            false
        };
        if hit {
            return true;
        }
    }
    false
}

/// `no_proxy`: the first line is a URL, the second a proxy variable's value,
/// the rest a `NO_PROXY` list. Oracles: no panic, bounded allocation, a
/// usable proxy is bypassed exactly where the reference says, and no value
/// makes a proxy apply to a host the list covers.
pub fn no_proxy(data: &[u8]) {
    check("no_proxy", data.len(), Budget::DEFAULT, || {
        let text = String::from_utf8_lossy(data);
        let mut lines = text.splitn(3, '\n');
        let mut next = || lines.next().unwrap_or_default();
        let (url, value, no) = (next(), next(), next());
        let Ok(url) = Url::parse(url) else {
            return 0;
        };
        if !matches!(url.scheme(), "http" | "https") {
            return 0;
        }
        let covered = covered(no, url.host_str().unwrap_or_default());
        let routed = fuzz_proxy_route("p.test:1", no, &url);
        assert_eq!(routed, !covered, "{url} with NO_PROXY {no:?}");
        assert!(!(covered && fuzz_proxy_route(value, no, &url)));
        0
    });
}

/// Seconds since the epoch, from input, limited to years 1970..=9999 (the
/// formats have four-digit years).
fn secs(u: &mut Unstructured<'_>) -> u64 {
    u.int_in_range(0..=253_402_300_799u64).unwrap_or(0)
}

/// `http_headers`: header values from the input.
///
/// * `Content-Range`: parse; what parses re-formats and re-parses equal;
///   the range classifier with the value, a `Content-Length` and a
///   `Content-Type` taken from the input.
/// * `Retry-After`, HTTP dates: total.
/// * ISO 8601 parsers of S3, Azure and GCS: total; when two of them accept
///   the same string they agree on the second; the formatters round-trip
///   through the parsers for every second in years 1970..=9999.
/// * URL redaction never leaks the password.
pub fn http_headers(data: &[u8]) {
    check("http_headers", data.len(), Budget::DEFAULT, || {
        let s = String::from_utf8_lossy(data);
        if let Some(cr) = fsfast_http_transport::parse_content_range(&s) {
            let text = match cr {
                ContentRange::Bytes { start, end, total } => format!(
                    "bytes {start}-{}/{}",
                    end - 1,
                    total.map_or("*".to_owned(), |t| t.to_string())
                ),
                ContentRange::Unsatisfied { total } => format!("bytes */{total}"),
            };
            assert_eq!(
                fsfast_http_transport::parse_content_range(&text),
                Some(cr),
                "Content-Range re-format"
            );
        }
        let mut lines = s.split('\n');
        let mut h = HeaderMap::new();
        for name in [CONTENT_RANGE, CONTENT_LENGTH, CONTENT_TYPE] {
            if let Some(v) = lines.next()
                && let Ok(v) = v.parse()
            {
                h.insert(name, v);
            }
        }
        let mut u = Unstructured::new(data);
        let req = match u.int_in_range(0..=3u8).unwrap_or(0) {
            0 => ByteRange::Full,
            1 => {
                let a: u64 = u.arbitrary().unwrap_or(0);
                let b: u64 = u.arbitrary().unwrap_or(0);
                ByteRange::Bounded {
                    start: a.min(b),
                    end: a.max(b),
                }
            }
            2 => ByteRange::From(u.arbitrary().unwrap_or(0)),
            _ => ByteRange::Suffix(u.arbitrary().unwrap_or(0)),
        };
        for status in [200u16, 206, 416] {
            let _ = fsfast_http_transport::classify_range_response(
                StatusCode::from_u16(status).unwrap(),
                &h,
                req,
            );
        }
        let _ = fsfast_http::info::size_from_headers(&h);
        let now = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let _ = fsfast_http_transport::error::parse_retry_after(&s, now);
        let _ = fsfast_s3::encode::parse_http_date(&s);
        let _ = fsfast_azure::time::parse_rfc1123(&s);
        let _ = fsfast_http::is_strong_etag(&s);

        // ISO 8601: differential on whole seconds.
        let whole = |t: Option<SystemTime>| {
            t.map(|t| match t.duration_since(UNIX_EPOCH) {
                Ok(d) => d.as_secs() as i128,
                Err(e) => -(e.duration().as_secs_f64().ceil() as i128),
            })
        };
        let s3 = whole(fsfast_s3::encode::parse_iso8601(&s));
        let az = whole(fsfast_azure::time::parse_iso8601(&s));
        let gcs = whole(fsfast_gcs::info::parse_timestamp(&s));
        for (a, b, what) in [
            (s3, az, "s3/azure"),
            (s3, gcs, "s3/gcs"),
            (az, gcs, "azure/gcs"),
        ] {
            if let (Some(a), Some(b)) = (a, b) {
                assert_eq!(a, b, "ISO 8601 parsers disagree ({what}) on {s:?}");
            }
        }

        // Formatter/parser round trips.
        let t = UNIX_EPOCH + Duration::from_secs(secs(&mut u));
        let iso = fsfast_s3::encode::iso8601(t);
        assert_eq!(fsfast_s3::encode::parse_iso8601(&iso), Some(t), "{iso}");
        assert_eq!(fsfast_azure::time::parse_iso8601(&iso), Some(t), "{iso}");
        let mut with_frac = iso.trim_end_matches('Z').to_owned();
        with_frac.push_str(".000Z");
        assert_eq!(
            fsfast_gcs::info::parse_timestamp(&with_frac),
            Some(t),
            "{with_frac}"
        );
        assert_eq!(fsfast_azure::time::iso8601(t), iso);
        let http = fsfast_text::date::format_http_date(t).unwrap_or_default();
        assert_eq!(fsfast_s3::encode::parse_http_date(&http), Some(t), "{http}");
        let amz = fsfast_s3::encode::amz_date(t);
        assert_eq!(amz.len(), 16, "{amz}");

        // Redaction: the password of a parsed URL never survives.
        if let Ok(url) = Url::parse(&s)
            && let Some(pw) = url.password()
            && pw.len() >= 4
            // The password may also occur elsewhere (host, path, ...).
            && !{
                let mut bare = url.clone();
                let _ = bare.set_password(None);
                bare.as_str().contains(pw)
            }
        {
            let red = fsfast_http_transport::redact_url(&url);
            assert!(!red.contains(pw), "redact_url leaked the password: {red}");
        }
        0
    });
}

/// Seed inputs for the HTTP targets.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    let page = br#"<html><body><h1>Index of /data/</h1>
<a href="../">../</a>
<A HREF="sub/">sub/</A>
<a class="x" href='file%201.txt'>file 1</a>
<a
 href="/abs/path.bin">abs</a>
<a href="http://example.com/data/other.txt">other</a> https://example.com/data/bare?x=1&y=2
<a href="https://elsewhere.org/x">x</a>
</body></html>"#;
    let mut out = Vec::new();
    for flags in [0u8, 1, 3, 9, 21] {
        let mut v = vec![flags];
        v.extend_from_slice(b"http://example.com/data/\n");
        v.extend_from_slice(page);
        out.push(("http_links", v));
    }
    out.push((
        "http_links",
        [
            &[21u8][..],
            b"https://h/\n",
            &[0x82, 0xa0, 0x82, 0xa2, b'<', b'a', b' ', b'h'],
        ]
        .concat(),
    ));
    for case in [
        "http://a.example.com/\nhttp://u:p@h:1\n example.com,.corp.test",
        "http://10.1.2.3/\nsocks5://h\n10.0.0.0/8,192.168.1.1",
        "https://[fd00::1]/\n\nfd00::/8,::1,*",
        "http://corp.test./\n@\n.,10.0.0.0/008",
    ] {
        out.push(("no_proxy", case.as_bytes().to_vec()));
    }
    for h in [
        "bytes 0-99/1000\n100\ntext/plain",
        "bytes */1000",
        "bytes 5-9/*\n5\nmultipart/byteranges; boundary=x",
        "Wed, 21 Oct 2015 07:28:00 GMT",
        "Sunday, 06-Nov-94 08:49:37 GMT",
        "Sun Nov  6 08:49:37 1994",
        "120",
        "2024-01-02T03:04:05.123456789Z",
        "2024-01-02T03:04:05+01:30",
        "2024-01-02 03:04:05-0800",
        "2024-01-02T03:04:05",
        "W/\"etag\"",
        "https://user:secret@host.example:8443/p?q=1#f",
    ] {
        out.push(("http_headers", h.as_bytes().to_vec()));
    }
    out
}
