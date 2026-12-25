//! Byte-range helpers: `Content-Range` parsing and classification of the
//! response to a ranged GET (RFC 9110 §14).
//!
//! A server may honour a `Range` header (206 Partial Content), ignore it (200
//! with the whole representation), or reject it as unsatisfiable (416).
//! [`classify_range_response`] tells these apart so callers can always return
//! the bytes that were asked for; [`Response::range_bytes`](crate::Response::range_bytes)
//! does the whole job.

use std::ops::Range;

use fsfast_core::{ByteRange, Error, Result};
use fsfast_http_proto::StatusCode;
use fsfast_http_proto::header::{
    CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, HeaderMap,
};

/// A parsed `Content-Range` header (`bytes` unit only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentRange {
    /// `bytes first-last/total` or `bytes first-last/*`.
    Bytes {
        /// Offset of the first byte.
        start: u64,
        /// Offset one past the last byte (exclusive).
        end: u64,
        /// Size of the whole representation, if the server knows it.
        total: Option<u64>,
    },
    /// `bytes */total`: sent with 416 Range Not Satisfiable.
    Unsatisfied {
        /// Size of the whole representation.
        total: u64,
    },
}

impl ContentRange {
    /// The total size, if stated.
    pub fn total(&self) -> Option<u64> {
        match *self {
            ContentRange::Bytes { total, .. } => total,
            ContentRange::Unsatisfied { total } => Some(total),
        }
    }
}

/// Parse a `Content-Range` value. Lenient about whitespace and the case of the
/// unit, strict about numbers (digits only, `first <= last < total`).
pub fn parse_content_range(value: &str) -> Option<ContentRange> {
    let v = value.trim();
    let split = v.find(|c: char| c.is_ascii_whitespace())?;
    let (unit, rest) = v.split_at(split);
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range, total) = rest.trim().split_once('/')?;
    let total = match total.trim() {
        "*" => None,
        t => Some(parse_digits(t)?),
    };
    let range = range.trim();
    if range == "*" {
        return total.map(|total| ContentRange::Unsatisfied { total });
    }
    let (first, last) = range.split_once('-')?;
    let first = parse_digits(first.trim())?;
    let last = parse_digits(last.trim())?;
    if last < first || total.is_some_and(|t| last >= t) {
        return None;
    }
    Some(ContentRange::Bytes {
        start: first,
        end: last.checked_add(1)?,
        total,
    })
}

/// `u64::from_str` also accepts a leading `+`; HTTP numbers are digits only.
fn parse_digits(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Whether `Content-Range` states a total of zero bytes, however malformed
/// the rest of it is.
fn zero_total(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit_once('/'))
        .is_some_and(|(_, t)| t.trim() == "0")
}

/// The `Content-Range` header of a response, if present and valid.
pub fn content_range(headers: &HeaderMap) -> Option<ContentRange> {
    headers
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_content_range)
}

/// `Content-Length` as a number, if present and valid.
pub fn content_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_digits(v.trim()))
}

/// Whether the body is sent with a content coding, in which case
/// `Content-Length` does not describe the size of the content (fsspec's rule
/// in `_file_info`).
///
/// `Content-Encoding` is a list (RFC 9110, 8.4): members are separated by
/// commas, may come in several field lines, and empty members do not count.
/// Coding names are case-insensitive (8.4.1). `identity` should not be sent
/// and names no coding, so a list of nothing else is not coded; any other
/// member (also one that is no valid token) is.
pub fn has_content_coding(headers: &HeaderMap) -> bool {
    headers.get_all(CONTENT_ENCODING).iter().any(|line| {
        line.as_bytes()
            .split(|b| *b == b',')
            .map(trim_ows)
            .any(|coding| !coding.is_empty() && !coding.eq_ignore_ascii_case(b"identity"))
    })
}

/// `bytes` without leading and trailing optional whitespace (SP and HTAB,
/// RFC 9110, 5.6.3).
fn trim_ows(mut bytes: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = bytes {
        bytes = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = bytes {
        bytes = rest;
    }
    bytes
}

/// Whether a `Content-Type` value names the media type of a multiple-range
/// response: `multipart/byteranges`, or the `multipart/x-byteranges` of
/// implementations coded to an early draft (RFC 9110, 14.6). Type and subtype
/// are case-insensitive and end at the `;` of the first parameter (8.3.1).
fn is_multipart_byteranges(content_type: &[u8]) -> bool {
    let essence = content_type
        .split(|b| *b == b';')
        .next()
        .map(trim_ows)
        .unwrap_or_default();
    essence.eq_ignore_ascii_case(b"multipart/byteranges")
        || essence.eq_ignore_ascii_case(b"multipart/x-byteranges")
}

/// How a server answered a GET that carried a `Range` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeReply {
    /// 206: the body holds bytes `start..start + len` of the representation.
    Partial {
        /// Offset of the first byte of the body.
        start: u64,
        /// Body length, when known before reading it.
        len: Option<u64>,
        /// Size of the whole representation, when stated.
        total: Option<u64>,
    },
    /// 200 (or another 2xx): the server ignored the range and sends the whole
    /// representation.
    Full {
        /// Its size, when known (`Content-Length` without a content coding).
        total: Option<u64>,
    },
    /// 416: the range starts at or beyond the end of the representation.
    NotSatisfiable {
        /// The representation's size, when stated (`Content-Range: bytes */N`).
        total: Option<u64>,
    },
}

/// Classify the response to a GET sent with `Range: requested`.
///
/// A 206 must describe a single range: `multipart/byteranges` or
/// `multipart/x-byteranges` (never requested by fsfast, which sends one range
/// per request and has no multipart reader) is a protocol error. A 206 without `Content-Range` is
/// accepted the way fsspec does, assuming the body starts at the requested
/// offset (impossible to place for a suffix request, which is an error).
pub fn classify_range_response(
    status: StatusCode,
    headers: &HeaderMap,
    requested: ByteRange,
) -> Result<RangeReply> {
    match status.as_u16() {
        206 => {
            let is_multipart = headers
                .get(CONTENT_TYPE)
                .is_some_and(|v| is_multipart_byteranges(v.as_bytes()));
            if is_multipart {
                return Err(Error::protocol(
                    "server sent a multipart/byteranges response to a single-range request",
                ));
            }
            match content_range(headers) {
                Some(ContentRange::Bytes { start, end, total }) => Ok(RangeReply::Partial {
                    start,
                    len: Some(end - start),
                    total,
                }),
                Some(ContentRange::Unsatisfied { .. }) => Err(Error::protocol(
                    "206 Partial Content with an unsatisfied Content-Range",
                )),
                // `bytes 0-0/0` (tower-http's answer for an empty file) is
                // invalid, but a zero total unambiguously means "empty".
                None if zero_total(headers) => Ok(RangeReply::NotSatisfiable { total: Some(0) }),
                None if headers.contains_key(CONTENT_RANGE) => Err(Error::protocol(format!(
                    "invalid Content-Range header {:?}",
                    headers.get(CONTENT_RANGE)
                ))),
                None => {
                    let start = match requested {
                        ByteRange::Full => 0,
                        ByteRange::Bounded { start, .. } | ByteRange::From(start) => start,
                        ByteRange::Suffix(_) => {
                            return Err(Error::protocol(
                                "206 Partial Content without Content-Range for a suffix range",
                            ));
                        }
                    };
                    Ok(RangeReply::Partial {
                        start,
                        len: content_length(headers),
                        total: None,
                    })
                }
            }
        }
        416 => Ok(RangeReply::NotSatisfiable {
            total: content_range(headers).and_then(|c| c.total()),
        }),
        200..=299 => Ok(RangeReply::Full {
            total: if has_content_coding(headers) {
                None
            } else {
                content_length(headers)
            },
        }),
        s => Err(Error::protocol(format!(
            "unexpected HTTP status {s} for a ranged GET"
        ))),
    }
}

/// The absolute byte window `requested` selects in a representation of
/// `total` bytes; `None` for the end means "to the end" when the size is
/// unknown. A suffix with an unknown size has no known start (`None`).
pub fn requested_window(requested: ByteRange, total: Option<u64>) -> Option<Range<u64>> {
    let unknown_end = u64::MAX;
    match (requested, total) {
        (r, Some(t)) => Some(r.resolve(t)),
        (ByteRange::Full, None) => Some(0..unknown_end),
        (ByteRange::From(s), None) => Some(s..unknown_end),
        (ByteRange::Bounded { start, end }, None) => Some(start..end.max(start)),
        (ByteRange::Suffix(_), None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fsfast_http_proto::header::HeaderValue;
    use proptest::prelude::*;

    // spec: RFC9110:14.1:2
    // spec: RFC9110:14.4:1, RFC9110:14.4:2
    // RFC 9110, 14.4 "Content-Range": `bytes */N` in a 416 carries the
    // current length; a value whose last-pos is below its first-pos, or
    // whose complete-length does not exceed its last-pos, is invalid.
    #[test]
    fn content_range_forms() {
        assert_eq!(
            parse_content_range("bytes 0-499/1234"),
            Some(ContentRange::Bytes {
                start: 0,
                end: 500,
                total: Some(1234)
            })
        );
        assert_eq!(
            parse_content_range("  BYTES 5-5/*  "),
            Some(ContentRange::Bytes {
                start: 5,
                end: 6,
                total: None
            })
        );
        assert_eq!(
            parse_content_range("bytes */1234"),
            Some(ContentRange::Unsatisfied { total: 1234 })
        );
        assert_eq!(
            parse_content_range("bytes 1 - 2 / 3"),
            Some(ContentRange::Bytes {
                start: 1,
                end: 3,
                total: Some(3)
            })
        );
        for bad in [
            "",
            "bytes",
            "bytes */*",
            "items 0-1/2",
            "bytes 5-4/10",
            "bytes 0-10/10",
            "bytes +1-2/3",
            "bytes 1-2",
            "bytes -1-2/3",
            "bytes 0-18446744073709551615/*",
            "bytes0-1/2",
        ] {
            assert_eq!(parse_content_range(bad), None, "{bad:?}");
        }
    }

    // spec: RFC9110:14.4:3 RFC9110:14.4:4 RFC9110:14.4:5 RFC9110:14.4:6
    // spec: RFC9110:14.4:7 RFC9110:14.4:8 RFC9110:14.4:12 RFC9110:14.4:13
    // spec: RFC9110:14.4:14 RFC9110:14.4:17 RFC9110:14.1:1 RFC9110:14.1.2:3
    // spec: RFC9110:14.1.2:13 RFC9110:14.1.2:14 RFC9110:18.7:1
    // RFC 9110, 14.4: the examples of the text, the positions being decimal
    // and inclusive and "*" an unknown length; and what is no Content-Range,
    // or one that is invalid, in another unit, or beyond 64 bits.
    #[test]
    fn content_range_as_rfc_9110_writes_it() {
        let bytes = |start, end, total| Some(ContentRange::Bytes { start, end, total });
        for (value, want) in [
            ("bytes 42-1233/1234", bytes(42, 1234, Some(1234))),
            ("bytes 42-1233/*", bytes(42, 1234, None)),
            (
                "bytes */1234",
                Some(ContentRange::Unsatisfied { total: 1234 }),
            ),
            ("bytes 0-499/1234", bytes(0, 500, Some(1234))),
            ("bytes 500-999/1234", bytes(500, 1000, Some(1234))),
            ("bytes 500-1233/1234", bytes(500, 1234, Some(1234))),
            ("bytes 734-1233/1234", bytes(734, 1234, Some(1234))),
            ("bytes 0-0/1", bytes(0, 1, Some(1))),
            ("bytes */0", Some(ContentRange::Unsatisfied { total: 0 })),
            // The largest that fits, and leading zeros.
            (
                "bytes 0-18446744073709551614/18446744073709551615",
                bytes(0, u64::MAX, Some(u64::MAX)),
            ),
            ("bytes 007-010/0100", bytes(7, 11, Some(100))),
        ] {
            assert_eq!(parse_content_range(value), want, "{value}");
        }
        for value in [
            // last-pos below first-pos, and complete-length not above last-pos.
            "bytes 500-499/1234",
            "bytes 0-1234/1234",
            "bytes 0-1235/1234",
            "bytes 0-0/0",
            // A part is missing, or is no 1*DIGIT.
            "bytes 1-/3",
            "bytes -2/3",
            "bytes 1/3",
            "bytes 0-1/",
            "bytes 0-1",
            "bytes */",
            "bytes */*",
            "bytes 0x0-0x1/2",
            "bytes 0-1.5/9",
            "bytes 0-1/2/3",
            "bytes=0-1/2",
            // 2^64 and more: refused, never taken modulo 2^64.
            "bytes 18446744073709551616-18446744073709551617/*",
            "bytes 0-1/18446744073709551618",
            "bytes 0-99999999999999999999999999/*",
            "bytes */18446744073709551616",
            // Another unit, or none.
            "none 0-1/2",
            "seconds 0-1/2",
            "byte 0-1/2",
            " 0-1/2",
        ] {
            assert_eq!(parse_content_range(value), None, "{value}");
        }
    }

    // spec: RFC9110:14.4:8 RFC9110:15.3.7:2 RFC9110:15.3.7:3 RFC9110:15.3.7:5
    // spec: RFC9110:15.3.7.1:2 RFC9110:15.3.7.2:5 RFC9110:15.5.17:3
    // spec: RFC9110:14.4:16 RFC9110:15.3.1:1 RFC9110:14:1 RFC9110:14.3:4
    // RFC 9110, 15.3.7: a 206 is what its Content-Type and Content-Range say:
    // the examples of 15.3.7.1 and 15.3.7.2, and a unit we do not know, whose
    // content is not put anywhere. Its Content-Length is that of the part and
    // not the size. On a 200 a Content-Range means nothing (14.4), and a 200
    // to a range is the whole, whatever the server advertised.
    #[test]
    fn a_response_to_a_range_is_what_its_fields_say() {
        let whole = Some(47_022);
        for r in [ByteRange::From(21_010), ByteRange::Suffix(26_012)] {
            let h = headers(&[
                ("content-range", "bytes 21010-47021/47022"),
                ("content-length", "26012"),
                ("content-type", "image/gif"),
            ]);
            let want = RangeReply::Partial {
                start: 21_010,
                len: Some(26_012),
                total: whole,
            };
            let got = classify_range_response(StatusCode::PARTIAL_CONTENT, &h, r).unwrap();
            assert_eq!(got, want);
        }
        let r = ByteRange::Bounded {
            start: 7000,
            end: 8000,
        };
        for (kind, range) in [
            (
                "multipart/byteranges; boundary=THIS",
                "bytes 7000-7999/8000",
            ),
            ("application/pdf", "pages 7000-7999/8000"),
            ("application/pdf", "bytes */8000"),
            ("application/pdf", "bytes 7999-7000/8000"),
        ] {
            let h = headers(&[("content-type", kind), ("content-range", range)]);
            let got = classify_range_response(StatusCode::PARTIAL_CONTENT, &h, r);
            assert!(got.is_err(), "{kind} {range}: {got:?}");
        }
        let h = headers(&[
            ("content-range", "bytes 7000-7999/8000"),
            ("content-length", "5"),
            ("accept-ranges", "bytes"),
        ]);
        let got = classify_range_response(StatusCode::OK, &h, r).unwrap();
        assert_eq!(got, RangeReply::Full { total: Some(5) });
        let h = headers(&[("content-range", "bytes */47022")]);
        let r = ByteRange::From(50_000);
        let got = classify_range_response(StatusCode::RANGE_NOT_SATISFIABLE, &h, r).unwrap();
        assert_eq!(got, RangeReply::NotSatisfiable { total: whole });
    }

    proptest! {
        #[test]
        fn content_range_roundtrip(start in 0u64..1 << 50, len in 1u64..1 << 20, extra in 0u64..1 << 20, known in any::<bool>()) {
            let end = start + len;
            let total = known.then_some(end + extra);
            let s = format!(
                "bytes {}-{}/{}",
                start,
                end - 1,
                total.map_or("*".to_owned(), |t| t.to_string())
            );
            prop_assert_eq!(
                parse_content_range(&s),
                Some(ContentRange::Bytes { start, end, total })
            );
        }

        #[test]
        fn parser_never_panics(s in ".{0,40}") {
            let _ = parse_content_range(&s);
        }
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, HeaderValue::from_static(v));
        }
        h
    }

    #[test]
    fn classification() {
        let r = ByteRange::Bounded { start: 10, end: 20 };
        let h = headers(&[
            ("content-range", "bytes 10-19/100"),
            ("content-length", "10"),
        ]);
        assert_eq!(
            classify_range_response(StatusCode::PARTIAL_CONTENT, &h, r).unwrap(),
            RangeReply::Partial {
                start: 10,
                len: Some(10),
                total: Some(100)
            }
        );
        let h = headers(&[("content-length", "100")]);
        assert_eq!(
            classify_range_response(StatusCode::OK, &h, r).unwrap(),
            RangeReply::Full { total: Some(100) }
        );
        let h = headers(&[("content-length", "40"), ("content-encoding", "gzip")]);
        assert_eq!(
            classify_range_response(StatusCode::OK, &h, r).unwrap(),
            RangeReply::Full { total: None }
        );
        let h = headers(&[("content-range", "bytes */5")]);
        assert_eq!(
            classify_range_response(StatusCode::RANGE_NOT_SATISFIABLE, &h, r).unwrap(),
            RangeReply::NotSatisfiable { total: Some(5) }
        );
        // 206 without Content-Range: assume the requested start.
        let h = headers(&[("content-length", "10")]);
        assert_eq!(
            classify_range_response(StatusCode::PARTIAL_CONTENT, &h, r).unwrap(),
            RangeReply::Partial {
                start: 10,
                len: Some(10),
                total: None
            }
        );
        assert!(
            classify_range_response(StatusCode::PARTIAL_CONTENT, &h, ByteRange::Suffix(3)).is_err()
        );
        let h = headers(&[("content-type", "multipart/byteranges; boundary=x")]);
        assert!(classify_range_response(StatusCode::PARTIAL_CONTENT, &h, r).is_err());
        let h = headers(&[("content-range", "bytes 9-1/100")]);
        assert!(classify_range_response(StatusCode::PARTIAL_CONTENT, &h, r).is_err());
        // tower-http's empty file: an invalid range, but surely empty.
        let h = headers(&[("content-range", "bytes 0-0/0"), ("content-length", "0")]);
        assert_eq!(
            classify_range_response(StatusCode::PARTIAL_CONTENT, &h, r).unwrap(),
            RangeReply::NotSatisfiable { total: Some(0) }
        );
        assert!(classify_range_response(StatusCode::FOUND, &HeaderMap::new(), r).is_err());
    }

    fn header_lines(name: &'static str, values: &[&'static str]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for v in values {
            h.append(name, HeaderValue::from_static(v));
        }
        h
    }

    // spec: RFC9110:8.4.1.3:2 RFC9110:5.6.1:1
    // spec: RFC9110:8.4:1 RFC9110:8.4:3 RFC9110:8.4.1:2 RFC9110:8.4.1.1:1
    // RFC 9110, 8.4 "Content-Encoding": the field is a list of content
    // codings (in one or several field lines, RFC 9110 5.3); "identity" is
    // reserved and names no coding; 8.4.1: coding names are
    // case-insensitive; 8.4.1.1: x-compress is a coding like compress.
    #[test]
    fn content_coding_is_a_case_insensitive_list() {
        // Not coded: no field, no member, or only `identity` in any case.
        for lines in [
            &[][..],
            &[""],
            &[" "],
            &[","],
            &[" , ,"],
            &["identity"],
            &["Identity"],
            &["IDENTITY"],
            &[" identity "],
            &["\tidentity\t"],
            &["identity,"],
            &[",identity"],
            &["identity, identity"],
            &["identity", "Identity"],
            &["", "identity"],
        ] {
            let h = header_lines("content-encoding", lines);
            assert!(!has_content_coding(&h), "{lines:?}");
        }
        // Coded: any member that is not `identity`, wherever it stands.
        for lines in [
            &["gzip"][..],
            &["GZIP"],
            &[" gzip "],
            &["gzip,"],
            &["gzip, identity"],
            &["identity, gzip"],
            &["identity,gzip"],
            &["Identity ,\tbr"],
            &["identity", "gzip"],
            &["gzip", "identity"],
            &["", "br"],
            &["x-compress"],
            &["compress"],
            &["x-gzip"],
            &["identityx"],
            &["identity gzip"],
        ] {
            let h = header_lines("content-encoding", lines);
            assert!(has_content_coding(&h), "{lines:?}");
        }
        // A value that is not text cannot be `identity`: coded.
        let mut h = HeaderMap::new();
        h.insert(CONTENT_ENCODING, HeaderValue::from_bytes(b"\xff").unwrap());
        assert!(has_content_coding(&h));
    }

    // spec: RFC9110:8.4:4
    // RFC 9110, 8.4: with a content coding the other metadata, here
    // Content-Length, is about the coded form, so a 200 to a ranged GET
    // states no size of the content; without one (identity in any spelling)
    // Content-Length is the size.
    #[test]
    fn full_reply_trusts_content_length_only_without_a_coding() {
        let r = ByteRange::Bounded { start: 10, end: 20 };
        for (lines, total) in [
            (&["Identity"][..], Some(40)),
            (&["identity,"], Some(40)),
            (&["identity", "gzip"], None),
            (&["GZIP"], None),
            (&["gzip, identity"], None),
        ] {
            let mut h = header_lines("content-encoding", lines);
            h.insert(CONTENT_LENGTH, HeaderValue::from_static("40"));
            assert_eq!(
                classify_range_response(StatusCode::OK, &h, r).unwrap(),
                RangeReply::Full { total },
                "{lines:?}"
            );
        }
    }

    // spec: RFC9110:8.3.3:4
    // spec: RFC9110:14.6:1 RFC9110:14.6:2 RFC9110:14.6:3 RFC9110:14.6:5 RFC9110:14.6:6 RFC9110:14.6:7
    // RFC 9110, 14.6 "Media Type multipart/byteranges": several ranges come
    // as a multipart body whose parts carry the Content-Range fields; the
    // type is followed by a boundary parameter, quoted or not; early
    // implementations call it multipart/x-byteranges. We ask for one range
    // and read no multipart body, so each is a protocol error and never a
    // range that starts at the requested offset. Media types compare
    // case-insensitively (RFC 9110, 8.3.1).
    #[test]
    fn multipart_byteranges_reply_is_refused() {
        let r = ByteRange::Bounded { start: 10, end: 20 };
        for ct in [
            "multipart/byteranges; boundary=THIS_STRING_SEPARATES",
            "multipart/byteranges",
            "multipart/byteranges;boundary=\"x\"",
            "multipart/byteranges ; boundary=x",
            "Multipart/ByteRanges; Boundary=x",
            "  multipart/byteranges; boundary=x",
            "multipart/x-byteranges; boundary=x",
            "multipart/x-byteranges",
            "MULTIPART/X-BYTERANGES;boundary=\"x\"",
            "multipart/x-byteranges\t; boundary=x",
        ] {
            // The header section of the example in 14.6: a Content-Length
            // and no Content-Range.
            let h = headers(&[("content-type", ct), ("content-length", "2331785")]);
            let e = classify_range_response(StatusCode::PARTIAL_CONTENT, &h, r).expect_err(ct);
            assert!(e.to_string().contains("multipart"), "{ct}: {e}");
        }
        // Other media types, also ones that only begin alike, are a single
        // range (here without Content-Range: taken at the requested offset).
        for ct in [
            "multipart/mixed; boundary=x",
            "multipart/byterangesx",
            "multipart/x-byteranges-2",
            "application/octet-stream; note=multipart/byteranges",
            "text/plain",
        ] {
            let h = headers(&[("content-type", ct), ("content-length", "10")]);
            assert_eq!(
                classify_range_response(StatusCode::PARTIAL_CONTENT, &h, r).unwrap(),
                RangeReply::Partial {
                    start: 10,
                    len: Some(10),
                    total: None
                },
                "{ct}"
            );
        }
    }

    #[test]
    fn windows() {
        assert_eq!(
            requested_window(ByteRange::Suffix(4), Some(10)),
            Some(6..10)
        );
        assert_eq!(requested_window(ByteRange::Suffix(4), None), None);
        assert_eq!(
            requested_window(ByteRange::From(3), None),
            Some(3..u64::MAX)
        );
        assert_eq!(
            requested_window(ByteRange::Bounded { start: 3, end: 50 }, Some(10)),
            Some(3..10)
        );
    }
}
