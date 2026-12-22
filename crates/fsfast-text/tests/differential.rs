//! Our codecs against the crates they replaced (plan decision D4): the same
//! output for every input, and the same accept or reject, except for the
//! differences each test names.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ::base64::Engine as _;
use ::base64::engine::{GeneralPurpose, general_purpose as old64};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use proptest::prelude::*;

use fsfast_text::base64::{self, Base64};
use fsfast_text::date::{format_http_date, parse_http_date};
use fsfast_text::{hex, percent};

fn codecs() -> [(Base64, &'static GeneralPurpose); 4] {
    [
        (base64::STANDARD, &old64::STANDARD),
        (base64::STANDARD_NO_PAD, &old64::STANDARD_NO_PAD),
        (base64::URL_SAFE, &old64::URL_SAFE),
        (base64::URL_SAFE_NO_PAD, &old64::URL_SAFE_NO_PAD),
    ]
}

/// Every string of up to `max` symbols.
fn strings(symbols: &[&str], max: u32) -> impl Iterator<Item = String> {
    let n = symbols.len();
    let symbols: Vec<String> = symbols.iter().map(|s| (*s).to_owned()).collect();
    (0..=max).flat_map(move |len| {
        let symbols = symbols.clone();
        (0..n.pow(len)).map(move |mut i| {
            let mut s = String::new();
            for _ in 0..len {
                s.push_str(&symbols[i % n]);
                i /= n;
            }
            s
        })
    })
}

fn same_base64_decoding(text: &[u8]) {
    for (ours, old) in codecs() {
        assert_eq!(ours.decode(text).ok(), old.decode(text).ok(), "{text:?}");
    }
}

// spec: none
// Plan section 8, item 2: the replaced `base64` crate is the oracle.
#[test]
fn base64_of_every_short_input() {
    for (ours, old) in codecs() {
        assert_eq!(ours.encode([0u8; 0]), old.encode([0u8; 0]));
        for n in 0..=u16::MAX {
            let two = n.to_be_bytes();
            assert_eq!(ours.encode(two), old.encode(two));
            assert_eq!(
                ours.encode([0xa5, two[0], two[1]]),
                old.encode([0xa5, two[0], two[1]])
            );
        }
        for b in 0..=255u8 {
            assert_eq!(ours.encode([b]), old.encode([b]));
        }
    }
}

// spec: none
// As above: every text of up to four characters over the ends of each range
// of the alphabets, their neighbours in ASCII and the pad character.
#[test]
fn base64_decodes_what_the_old_crate_decodes() {
    let symbols = [
        "A", "Q", "Z", "a", "g", "w", "z", "0", "9", "+", "/", "-", "_", "=", "@", "\n",
    ];
    for text in strings(&symbols, 4) {
        same_base64_decoding(text.as_bytes());
    }
}

// spec: none
// The replaced `hex` crate is the oracle: every pair of bytes as text.
#[test]
fn hex_of_every_pair() {
    for n in 0..=u16::MAX {
        let two = n.to_be_bytes();
        assert_eq!(hex::encode(two), ::hex::encode(two));
        assert_eq!(hex::encode_upper(two), ::hex::encode_upper(two));
        assert_eq!(hex::decode(two).ok(), ::hex::decode(two).ok());
    }
}

/// The sets our backends passed to `percent-encoding`.
const QUOTE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');
const QUOTE_PATH: &AsciiSet = &QUOTE.remove(b'/');
const FORM: &AsciiSet = &QUOTE.remove(b' ');

fn same_percent(s: &str) {
    assert_eq!(
        percent::encode(s),
        utf8_percent_encode(s, QUOTE).to_string()
    );
    assert_eq!(
        percent::encode_path(s),
        utf8_percent_encode(s, QUOTE_PATH).to_string()
    );
    assert_eq!(
        percent::encode_form(s),
        utf8_percent_encode(s, FORM).to_string().replace(' ', "+")
    );
    let old: Vec<u8> = percent_decode_str(s).collect();
    assert_eq!(*percent::decode(s), *old, "{s:?}");
    let plus = s.replace('+', " ");
    let old = percent_decode_str(&plus);
    assert_eq!(percent::decode_form_lossy(s), old.decode_utf8_lossy());
}

// spec: none
// The replaced `percent-encoding` crate is the oracle, with the sets and
// the "+" handling the GCS backend had around it.
#[test]
fn percent_encoding_of_every_short_text() {
    let symbols = [
        "%", "+", " ", "/", "0", "2", "9", "a", "f", "g", "A", "F", "G", "~", "\u{e9}",
    ];
    for text in strings(&symbols, 4) {
        same_percent(&text);
    }
    for c in (0..0x3000).filter_map(char::from_u32) {
        same_percent(&c.to_string());
    }
}

const NOW: Duration = Duration::from_secs(1_780_272_000); // 2026-06-01

fn old_date(text: &str) -> Option<SystemTime> {
    httpdate::parse_http_date(text).ok()
}

/// Compares the parsers on `text`. The intended differences (rows of RFC
/// 9110, 5.6.7):
///
/// * white space around the date: the old crate trims, our callers do;
/// * second 60: the old crate refuses it, we give the following instant;
/// * years before 1970: the old crate refuses them;
/// * two-digit years: the old crate has a fixed pivot (70 to 99 are 19xx),
///   we have the 50 years of the RFC. In 2026 that differs for 70 to 76,
///   where `fifty_year_rule` says what is expected;
/// * the old crate (1.0.3) does not look at the character between date and
///   time of an RFC 850 date; it has to be a space.
fn same_date(text: &str) {
    let ours = parse_http_date(text.trim(), || UNIX_EPOCH + NOW);
    if let Some(expected) = fifty_year_rule(text.trim()) {
        assert_eq!(ours, expected, "{text:?}");
        return;
    }
    let old = old_date(text);
    if ours == old {
        return;
    }
    if text.contains(":60") {
        let before = old_date(&text.replace(":60", ":59"));
        if ours == before.map(|t| t + Duration::from_secs(1)) {
            return;
        }
    }
    if ours.is_some_and(|t| t < UNIX_EPOCH) && old.is_none() {
        return;
    }
    if let Some((_, date)) = text.split_once(", ")
        && let [_, _, b'-', _, _, _, b'-', y1, y2, separator, ..] = date.as_bytes()
        && y1.is_ascii_digit()
        && y2.is_ascii_digit()
        && *separator != b' '
        && ours.is_none()
    {
        return;
    }
    panic!("{text:?}: ours {ours:?}, httpdate {old:?}");
}

/// What an RFC 850 date of the years 70 to 76 means on 2026-06-01: the year
/// 20yy up to 1 June 2076 00:00:00, which is 50 years ahead, and 19yy from
/// then on. The instant is the old crate's reading of the IMF-fixdate of that
/// year, so the day name has to be that of the year chosen. `None` when
/// `text` is not such a date.
fn fifty_year_rule(text: &str) -> Option<Option<SystemTime>> {
    let (name, rest) = text.split_once(", ")?;
    if !LONG_DAYS.contains(&name)
        || rest.len() != 22
        || !rest.is_ascii()
        || &rest[2..3] != "-"
        || &rest[6..7] != "-"
        || &rest[9..10] != " "
        || &rest[18..] != " GMT"
    {
        return None;
    }
    let (day, month, time) = (&rest[..2], &rest[3..6], &rest[10..18]);
    let year: u32 = rest[7..9].parse().ok()?;
    if !(70..=76).contains(&year) || !rest[7..9].bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let month_number = "JanFebMarAprMayJunJulAugSepOctNovDec".find(month)? / 3 + 1;
    let ahead = (year, month_number, day, time) > (76, 6, "01", "00:00:00");
    let century = if ahead { 19 } else { 20 };
    let leap = time.ends_with(":60");
    let time = if leap {
        time.replacen(":60", ":59", 1)
    } else {
        time.to_owned()
    };
    let fixdate = format!("{}, {day} {month} {century}{year} {time} GMT", &name[..3]);
    Some(old_date(&fixdate).map(|t| t + Duration::from_secs(u64::from(leap))))
}

const SHORT_DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
const LONG_DAYS: [&str; 7] = [
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
];

/// The three forms of an instant, made from the old crate's IMF-fixdate.
fn forms(secs: u64) -> [String; 3] {
    let fix = httpdate::fmt_http_date(UNIX_EPOCH + Duration::from_secs(secs));
    let day = SHORT_DAYS.iter().position(|d| fix.starts_with(d)).unwrap();
    let (d, month, year, time) = (&fix[5..7], &fix[8..11], &fix[12..16], &fix[17..25]);
    let d1 = d.replacen('0', " ", 1);
    let d1 = if d.starts_with('0') { d1.as_str() } else { d };
    let rfc850 = format!("{}, {d}-{month}-{} {time} GMT", LONG_DAYS[day], &year[2..]);
    let asctime = format!("{} {month} {d1} {time} {year}", SHORT_DAYS[day]);
    [fix, rfc850, asctime]
}

// spec: none
// The replaced `httpdate` crate is the oracle: every day of 1970 to 2399 in
// the three forms, at a time that changes with the day.
#[test]
fn every_day_of_four_centuries() {
    for day in 0..157_054u64 {
        let secs = day * 86_400 + day * 7919 % 86_400;
        let t = UNIX_EPOCH + Duration::from_secs(secs);
        let [fix, rfc850, asctime] = forms(secs);
        assert_eq!(format_http_date(t).unwrap(), fix);
        let parse = |s: &str| parse_http_date(s, || UNIX_EPOCH + NOW);
        assert_eq!(parse(&fix), Some(t));
        assert_eq!(parse(&asctime), Some(t));
        // 1977 to 2069: where the two rules for two-digit years agree.
        if (2557..36_525).contains(&day) {
            assert_eq!(parse(&rfc850), Some(t), "{rfc850}");
            assert_eq!(old_date(&rfc850), Some(t));
        }
        same_date(&rfc850);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    // spec: none
    // The replaced crates as oracles, on random bytes.
    #[test]
    fn encoders_agree(data in proptest::collection::vec(any::<u8>(), 0..600)) {
        for (ours, old) in codecs() {
            let text = ours.encode(&data);
            prop_assert_eq!(&text, &old.encode(&data));
            prop_assert_eq!(ours.decode(&text).unwrap(), data.clone());
        }
        let text = hex::encode(&data);
        prop_assert_eq!(&text, &::hex::encode(&data));
        prop_assert_eq!(hex::decode(&text).unwrap(), data);
    }

    // spec: none
    // Valid text with a few characters replaced, inserted or removed: the
    // same accept or reject, the same bytes.
    #[test]
    fn decoders_agree_on_damaged_text(
        data in proptest::collection::vec(any::<u8>(), 0..150),
        edits in proptest::collection::vec((any::<prop::sample::Index>(), 0..3u8, any::<u8>()), 0..3),
    ) {
        let damage = |text: String| {
            let mut text = text.into_bytes();
            for (at, what, byte) in &edits {
                let byte = if *byte < 128 { *byte } else { b"AZaz09+/-_=fF"[usize::from(*byte) % 13] };
                match what {
                    0 if !text.is_empty() => { let i = at.index(text.len()); text[i] = byte; }
                    1 => text.insert(at.index(text.len() + 1), byte),
                    2 if !text.is_empty() => { text.remove(at.index(text.len())); }
                    _ => {}
                }
            }
            text
        };
        for (ours, _) in codecs() {
            same_base64_decoding(&damage(ours.encode(&data)));
        }
        let text = damage(hex::encode(&data));
        prop_assert_eq!(hex::decode(&text).ok(), ::hex::decode(&text).ok());
        let mut out = vec![0; data.len()];
        let mut old = vec![0; data.len()];
        let ours_ok = hex::decode_to_slice(&text, &mut out).is_ok();
        prop_assert_eq!(ours_ok, ::hex::decode_to_slice(&text, &mut old).is_ok());
        if ours_ok { prop_assert_eq!(out, old); }
    }

    // spec: none
    // Random text, and random text around triplets.
    #[test]
    fn percent_encoding_agrees(s in "\\PC{0,60}", t in "([%+/a-fA-F0-9 ~.\u{e9}]|%[0-9a-fA-F]{2}){0,40}") {
        same_percent(&s);
        same_percent(&t);
    }

    // spec: none
    // Dates of 1970 to 9999 in the three forms, as they are and with one or
    // two characters replaced.
    #[test]
    fn dates_agree(
        secs in 0u64..253_402_300_800,
        form in 0..3usize,
        edits in proptest::collection::vec((any::<prop::sample::Index>(), 0..24usize), 0..3),
        numbers in proptest::option::of((any::<prop::sample::Index>(), 0..100u32)),
    ) {
        let mut text = forms(secs)[form].clone().into_bytes();
        same_date(std::str::from_utf8(&text).unwrap());
        // A pair of digits replaced by another number: days, times, years.
        if let Some((at, n)) = numbers {
            let pairs: Vec<usize> = (0..text.len() - 1)
                .filter(|i| text[*i].is_ascii_digit() && text[i + 1].is_ascii_digit())
                .collect();
            let i = pairs[at.index(pairs.len())];
            text[i..i + 2].copy_from_slice(format!("{n:02}").as_bytes());
            same_date(std::str::from_utf8(&text).unwrap());
        }
        for (at, c) in edits {
            let i = at.index(text.len());
            text[i] = b"0123456789 :,-JFMASONDGTx"[c];
        }
        same_date(std::str::from_utf8(&text).unwrap());
    }
}
