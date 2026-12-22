//! `fsfast-text`: the base64, hex and percent decoders and the HTTP date
//! parser, on bytes a server, a key file or a `known_hosts` file chose.
//!
//! The replaced crates are the oracles of `fsfast-text`'s own differential
//! tests. Here the oracle is the encoder: base64, hex and IMF-fixdate have
//! one text per value, so whatever a decoder accepts must be exactly what
//! the encoder writes for the result.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fsfast_text::base64::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use fsfast_text::date::{format_http_date, parse_http_date};
use fsfast_text::{hex, percent};

use crate::alloc::{Budget, check};

/// `text_codecs`: the input as base64, hex and percent-encoded text, and as
/// the data to encode.
pub fn text_codecs(data: &[u8]) {
    check("text_codecs", data.len(), Budget::DEFAULT, || {
        for codec in [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD] {
            if let Ok(bytes) = codec.decode(data) {
                assert_eq!(codec.encode(&bytes).as_bytes(), data, "{codec:?}");
            }
            let text = codec.encode(data);
            assert_eq!(codec.decode(&text).as_deref(), Ok(data), "{text}");
        }

        if let Ok(bytes) = hex::decode(data) {
            assert_eq!(
                hex::encode(&bytes).into_bytes(),
                data.to_ascii_lowercase(),
                "hex"
            );
        }
        assert_eq!(hex::decode(hex::encode(data)).as_deref(), Ok(data));
        assert_eq!(hex::decode(hex::encode_upper(data)).as_deref(), Ok(data));

        let text = String::from_utf8_lossy(data);
        assert!(percent::decode(&text).len() <= text.len());
        assert!(percent::decode_form(&text).len() <= text.len());
        assert_eq!(
            percent::decode_form_lossy(&text),
            String::from_utf8_lossy(&percent::decode_form(&text))
        );
        // Without triplets and plus signs there is nothing to decode.
        if !text.contains(['%', '+']) {
            assert_eq!(*percent::decode_form(&text), *text.as_bytes());
        }
        let encoded = percent::encode(&text);
        let path = percent::encode_path(&text);
        let form = percent::encode_form(&text);
        let allowed = |b: u8| b.is_ascii_alphanumeric() || b"-._~%".contains(&b);
        assert!(encoded.bytes().all(allowed), "{encoded}");
        assert_eq!(*path, encoded.replace("%2F", "/"));
        assert_eq!(form, encoded.replace("%20", "+"));
        assert_eq!(*percent::decode(&encoded), *text.as_bytes());
        assert_eq!(*percent::decode(&path), *text.as_bytes());
        assert_eq!(percent::decode_form_lossy(&form), text);
        0
    });
}

/// `http_date`: bytes 0 to 3 are the current time (seconds since 1970), the
/// rest is the date.
pub fn http_date(data: &[u8]) {
    let Some((now, text)) = data.split_first_chunk::<4>() else {
        return;
    };
    let now = UNIX_EPOCH + Duration::from_secs(u32::from_le_bytes(*now).into());
    let text = String::from_utf8_lossy(text);
    check("http_date", data.len(), Budget::DEFAULT, || {
        let mut asked = false;
        let parsed = parse_http_date(&text, || {
            asked = true;
            now
        });
        let Some(t) = parsed else { return 0 };
        assert!(text.is_ascii());
        assert_eq!(asked, text.contains('-'), "only RFC 850 dates need a clock");
        let Some(written) = format_http_date(t) else {
            panic!("{text} is after the year 9999");
        };
        let (year, rest) = calendar(&written);
        assert!(year >= 1, "{text} is before the year 1");
        if asked {
            // At most 50 calendar years ahead, and less than 50 behind.
            let Some(current) = format_http_date(now) else {
                panic!("the current time has a date");
            };
            let (this_year, today) = calendar(&current);
            let limit = (this_year + 50, today);
            assert!((year, rest) <= limit, "{text} is too far ahead");
            assert!((year + 100, rest) > limit, "{text} is too far behind");
        }
        let again = parse_http_date(&written, || SystemTime::UNIX_EPOCH);
        assert_eq!(again, Some(t), "{text} is {written}");
        if text.len() == written.len() && text.contains(',') && !asked && !text.contains(":60") {
            assert_eq!(written, text, "IMF-fixdate has one text per second");
        }
        0
    });
}

/// The year of an IMF-fixdate, and the rest in an order that is that of
/// time: month, day, time of day.
fn calendar(fixdate: &str) -> (u32, (usize, &str, &str)) {
    const MONTHS: &str = "JanFebMarAprMayJunJulAugSepOctNovDec";
    let part = |r| fixdate.get(r).unwrap_or_default();
    let month = MONTHS.find(part(8..11)).unwrap_or_default();
    let year = part(12..16).parse().unwrap_or_default();
    (year, (month, part(5..7), part(17..25)))
}

/// Valid text of every kind, and the edges the parsers check.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    let mut out: Vec<(&'static str, Vec<u8>)> = Vec::new();
    for text in [
        "Zm9vYg==",
        "Zm9vYg",
        "FPucA9k=",
        "-_8=",
        "+/8=",
        "Zh==",
        "Zg==Zg==",
        "XrY7u+Ae7tCTyyK7j1rNww==",
        "666f6F62",
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "warehouse/year%3D2026/part+0001%2Bx.parquet",
        "%C3%BC%zz%4%",
        "Laguna Beach/\u{30a2}",
    ] {
        out.push(("text_codecs", text.as_bytes().to_vec()));
    }
    out.push(("text_codecs", (0..=255).collect()));
    for text in [
        "Sun, 06 Nov 1994 08:49:37 GMT",
        "Sunday, 06-Nov-94 08:49:37 GMT",
        "Sun Nov  6 08:49:37 1994",
        "Sat, 31 Dec 2016 23:59:60 GMT",
        "Fri, 31 Dec 9999 23:59:60 GMT",
        "Sat, 01 Jan 0000 00:00:00 GMT",
        "Wed, 31 Dec 1969 23:59:59 GMT",
        "Tue, 29 Feb 2000 00:00:00 GMT",
        "Wednesday, 01-Jan-76 00:00:00 GMT",
        "Wednesday, 01-Dec-76 00:00:00 GMT",
    ] {
        // 2026-06-01T00:00:00Z
        let mut v = 1_780_272_000u32.to_le_bytes().to_vec();
        v.extend_from_slice(text.as_bytes());
        out.push(("http_date", v));
    }
    out
}
