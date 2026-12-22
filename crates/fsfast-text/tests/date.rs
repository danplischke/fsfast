//! HTTP dates against RFC 9110, 5.6.7.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fsfast_text::date::{format_http_date, parse_http_date};

/// The instant `secs` seconds after the epoch. `None` where the system's
/// clock type cannot hold it (Windows starts in 1601).
fn at(secs: i64) -> Option<SystemTime> {
    let d = Duration::from_secs(secs.unsigned_abs());
    if secs < 0 {
        UNIX_EPOCH.checked_sub(d)
    } else {
        UNIX_EPOCH.checked_add(d)
    }
}

/// 2026-06-01T00:00:00Z, the "current time" of the tests.
const NOW: i64 = 1_780_272_000;

fn parse(text: &str) -> Option<SystemTime> {
    parse_http_date(text, || at(NOW).unwrap())
}

#[track_caller]
fn refused(text: &str) {
    assert_eq!(parse(text), None, "{text:?}");
}

const FIXDATE: &str = "Sun, 06 Nov 1994 08:49:37 GMT";
const RFC850: &str = "Sunday, 06-Nov-94 08:49:37 GMT";
const ASCTIME: &str = "Sun Nov  6 08:49:37 1994";

// spec: RFC9110:5.6.7:1 RFC9110:5.6.7:2 RFC9110:5.6.7:3 RFC9110:5.6.7:4 RFC9110:5.6.7:5 RFC9110:5.6.7:8 RFC9110:5.6.7:23
// RFC 9110, 5.6.7: a recipient accepts all three formats; the RFC's three
// examples are the same instant (asctime, which names no zone, is UTC).
#[test]
fn the_three_forms_are_the_same_instant() {
    for text in [FIXDATE, RFC850, ASCTIME] {
        assert_eq!(parse(text), at(784_111_777), "{text}");
    }
}

// spec: RFC9110:5.6.7:2 RFC9110:5.6.7:6 RFC9110:5.6.7:30 RFC9110:6.6.1:2 RFC9110:8.8.2:2
// RFC 9110, 5.6.7, 6.6.1 and 8.8.2: dates are generated as IMF-fixdate,
// with the four spaces of its grammar and no others. The examples of the
// Date and Last-Modified fields.
#[test]
fn dates_are_written_as_imf_fixdate() {
    for (secs, text) in [
        (784_111_777, FIXDATE),
        (784_887_151, "Tue, 15 Nov 1994 08:12:31 GMT"),
        (784_903_526, "Tue, 15 Nov 1994 12:45:26 GMT"),
        (0, "Thu, 01 Jan 1970 00:00:00 GMT"),
        (253_402_300_799, "Fri, 31 Dec 9999 23:59:59 GMT"),
    ] {
        assert_eq!(format_http_date(at(secs).unwrap()).unwrap(), text);
        assert_eq!(parse(text), at(secs));
        assert_eq!(text.len(), 29);
        let spaces: Vec<usize> = text.match_indices(' ').map(|(i, _)| i).collect();
        assert_eq!(spaces, [4, 7, 11, 16, 25]);
    }
    // Parts of a second are cut off, before the epoch too (towards the
    // past, as the calendar does).
    let half = Duration::from_millis(500);
    assert_eq!(
        format_http_date(UNIX_EPOCH + half).unwrap(),
        "Thu, 01 Jan 1970 00:00:00 GMT"
    );
    assert_eq!(
        format_http_date(UNIX_EPOCH - half).unwrap(),
        "Wed, 31 Dec 1969 23:59:59 GMT"
    );
}

// spec: RFC9110:5.6.7:16
// RFC 9110, 5.6.7: a year is four digits. Years before 1970 are dates like
// others, and an instant that has no four-digit year has no text.
#[test]
fn years_have_four_digits() {
    for (secs, text) in [
        (-1, "Wed, 31 Dec 1969 23:59:59 GMT"),
        (-2_203_977_600, "Wed, 28 Feb 1900 00:00:00 GMT"),
        (-62_135_596_800, "Mon, 01 Jan 0001 00:00:00 GMT"),
    ] {
        // `None` where the system cannot hold the instant (`at`).
        assert_eq!(parse(text), at(secs), "{text}");
        if let Some(t) = at(secs) {
            assert_eq!(format_http_date(t).unwrap(), text);
        }
    }
    // Year 0 of the proleptic calendar, a leap year of 366 days, has a text
    // but is not read (`results_are_within_the_years_1_to_9999`).
    if let Some(t) = at(-62_167_219_200) {
        assert_eq!(
            format_http_date(t).unwrap(),
            "Sat, 01 Jan 0000 00:00:00 GMT"
        );
    }
    assert_eq!(format_http_date(at(253_402_300_800).unwrap()), None);
    if let Some(t) = at(-62_167_219_201) {
        assert_eq!(format_http_date(t), None);
    }
    if let Some(t) = at(i64::MAX) {
        assert_eq!(format_http_date(t), None);
    }
    for year in ["994", "19944", "+994", " 994", "199x", ""] {
        refused(&format!("Sun, 06 Nov {year} 08:49:37 GMT"));
        refused(&format!("Sun Nov  6 08:49:37 {year}"));
    }
}

// spec: none
// Ours: every parsed time reaches Python, whose datetime has the years 1 to
// 9999, so a date that means an instant outside them is no date.
#[test]
fn results_are_within_the_years_1_to_9999() {
    for text in [
        "Sat, 01 Jan 0000 00:00:00 GMT",
        "Sun, 31 Dec 0000 23:59:59 GMT",
        "Saturday, 01-Jan-00 00:00:00 GMT",
        // The leap second at the end of 9999 is the first instant of 10000.
        "Fri, 31 Dec 9999 23:59:60 GMT",
        "Fri Dec 31 23:59:60 9999",
    ] {
        // The current time matters for the two-digit year only: year 0.
        let t = parse_http_date(text, || at(-62_150_000_000).unwrap_or(UNIX_EPOCH));
        if text.contains('-') && at(-62_150_000_000).is_none() {
            continue; // Windows cannot hold such a current time.
        }
        assert_eq!(t, None, "{text}");
    }
    for (text, secs) in [
        ("Mon, 01 Jan 0001 00:00:00 GMT", -62_135_596_800),
        ("Sun, 31 Dec 0000 23:59:60 GMT", -62_135_596_800),
        ("Fri, 31 Dec 9999 23:59:59 GMT", 253_402_300_799),
        ("Fri Dec 31 23:59:59 9999", 253_402_300_799),
    ] {
        assert_eq!(parse(text), at(secs), "{text}");
    }
}

// spec: RFC9110:5.6.7:7 RFC9110:5.6.7:13 RFC9110:5.6.7:14 RFC9110:5.6.7:31
// RFC 9110, 5.6.7: Gregorian dates in UTC. The day exists in its month and
// year, and has two digits.
#[test]
fn days_are_those_of_the_gregorian_calendar() {
    assert_eq!(parse("Tue, 29 Feb 2000 00:00:00 GMT"), at(951_782_400));
    assert_eq!(parse("Thu, 29 Feb 2024 00:00:00 GMT"), at(1_709_164_800));
    assert_eq!(parse("Thu, 01 Mar 1900 00:00:00 GMT"), at(-2_203_891_200));
    let names = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    // Whatever the day name: these days do not exist.
    for date in [
        "29 Feb 1900",
        "29 Feb 2023",
        "30 Feb 2024",
        "31 Apr 2024",
        "31 Jun 2024",
        "31 Sep 2024",
        "31 Nov 2024",
        "32 Jan 2024",
        "00 Jan 2024",
        "6 Nov 1994",
        " 6 Nov 1994",
        "006 Nov 1994",
    ] {
        for name in names {
            refused(&format!("{name}, {date} 00:00:00 GMT"));
        }
    }
}

// spec: RFC9110:5.6.7:12 RFC9110:5.6.7:15 RFC9110:5.6.7:26 RFC9110:5.6.7:31
// RFC 9110, 5.6.7: the names of the days and months. The day name is that
// of the date: of the seven names one is accepted, in each form.
#[test]
fn every_day_and_month_name() {
    let short = ["Tue", "Wed", "Thu", "Fri", "Sat", "Sun", "Mon"];
    let long = [
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
        "Monday",
    ];
    // 15 November 1994 was a Tuesday (the RFC's example).
    for day in 0..7usize {
        let secs = at(784_857_600 + day as i64 * 86_400);
        let n = 15 + day;
        for name in 0..7usize {
            let expected = if name == day { secs } else { None };
            let (s, l) = (short[name], long[name]);
            assert_eq!(parse(&format!("{s}, {n} Nov 1994 00:00:00 GMT")), expected);
            assert_eq!(parse(&format!("{l}, {n}-Nov-94 00:00:00 GMT")), expected);
            assert_eq!(parse(&format!("{s} Nov {n} 00:00:00 1994")), expected);
        }
    }
    // The first of each month of 2026, day numbers from a table.
    let months = [
        ("Jan", "Thu", 0),
        ("Feb", "Sun", 31),
        ("Mar", "Sun", 59),
        ("Apr", "Wed", 90),
        ("May", "Fri", 120),
        ("Jun", "Mon", 151),
        ("Jul", "Wed", 181),
        ("Aug", "Sat", 212),
        ("Sep", "Tue", 243),
        ("Oct", "Thu", 273),
        ("Nov", "Sun", 304),
        ("Dec", "Tue", 334),
    ];
    for (month, name, days) in months {
        let secs = at(1_767_225_600 + days * 86_400);
        let text = format!("{name}, 01 {month} 2026 00:00:00 GMT");
        assert_eq!(parse(&text), secs);
        assert_eq!(format_http_date(secs.unwrap()).unwrap(), text);
        assert_eq!(parse(&format!("{name} {month}  1 00:00:00 2026")), secs);
    }
    refused("Sun, 06 November 1994 08:49:37 GMT");
}

// spec: RFC9110:5.6.7:11 RFC9110:5.6.7:17 RFC9110:5.6.7:24 RFC9110:5.6.7:25 RFC9110:5.6.7:27 RFC9110:5.6.7:29 RFC9110:5.6.7:30 RFC9110:5.6.7:33
// RFC 9110, 5.6.7: the layout is exact. Changing one character of a date to
// anything but a digit is an error (letter case included), as is leaving
// one out, doubling one, or white space around it. Callers trim.
#[test]
fn the_layout_is_exact() {
    for text in [FIXDATE, RFC850, ASCTIME] {
        assert!(parse(text).is_some());
        for i in 0..text.len() {
            let c = text.as_bytes()[i];
            let (head, tail) = (&text[..i], &text[i + 1..]);
            for other in (0..128u8).filter(|o| *o != c && !o.is_ascii_digit()) {
                // " 6" and "06" are both days of an asctime date.
                refused(&format!("{head}{}{tail}", char::from(other)));
            }
            refused(&format!("{head}\u{e9}{tail}"));
            refused(&format!("{head}{tail}"));
            let twice = format!("{head}{0}{0}{tail}", char::from(c));
            refused(&twice);
        }
        for space in [" ", "\t", "\r\n", "\0"] {
            refused(&format!("{space}{text}"));
            refused(&format!("{text}{space}"));
        }
    }
    for text in [
        "",
        "GMT",
        "Sun",
        "Sunday, ",
        "Sun, 06 Nov 1994 08:49:37 UTC",
        "Sun, 06 Nov 1994 08:49:37 +0000",
        "Sun, 06 Nov 1994 08:49:37Z",
        "Sun, 06 Nov 1994 08:49 GMT",
        "Sun, 06-Nov-94 08:49:37 GMT",
        "Sunday, 06 Nov 1994 08:49:37 GMT",
        "Sunday, 06-Nov-1994 08:49:37 GMT",
        "Sun Nov 6 08:49:37 1994",
        "Sun Nov  6 08:49:37 1994 GMT",
        "1994-11-06T08:49:37Z",
    ] {
        refused(text);
    }
}

// spec: RFC9110:5.6.7:28
// RFC 9110, 5.6.7: the day of an asctime date is two digits, or a space and
// one digit.
#[test]
fn the_day_of_an_asctime_date() {
    assert_eq!(parse("Sun Nov 06 08:49:37 1994"), at(784_111_777));
    assert_eq!(parse("Wed Nov 16 00:00:00 1994"), at(784_944_000));
    refused("Sun Nov  0 08:49:37 1994");
    refused("Sun Nov 6  08:49:37 1994");
}

// spec: RFC9110:5.6.7:18 RFC9110:5.6.7:19 RFC9110:5.6.7:20 RFC9110:5.6.7:21 RFC9110:5.6.7:22
// RFC 9110, 5.6.7: 00:00:00 to 23:59:60, two digits each. The leap second
// is the instant that follows it (Unix time does not count it), and is
// never written.
#[test]
fn the_time_of_day() {
    let leap = at(1_483_228_800);
    assert_eq!(parse("Sat, 31 Dec 2016 23:59:59 GMT"), at(1_483_228_799));
    assert_eq!(parse("Sat, 31 Dec 2016 23:59:60 GMT"), leap);
    assert_eq!(parse("Saturday, 31-Dec-16 23:59:60 GMT"), leap);
    assert_eq!(parse("Sat Dec 31 23:59:60 2016"), leap);
    assert_eq!(
        format_http_date(leap.unwrap()).unwrap(),
        "Sun, 01 Jan 2017 00:00:00 GMT"
    );
    for h in 0..100 {
        let text = format!("Sat, 31 Dec 2016 {h:02}:07:09 GMT");
        let secs = (h < 24).then(|| at(1_483_142_400 + h * 3600 + 429).unwrap());
        assert_eq!(parse(&text), secs, "{text}");
        let text = format!("Sat, 31 Dec 2016 07:{h:02}:09 GMT");
        let secs = (h < 60).then(|| at(1_483_142_400 + 25_209 + h * 60).unwrap());
        assert_eq!(parse(&text), secs, "{text}");
        let text = format!("Sat, 31 Dec 2016 07:09:{h:02} GMT");
        let secs = (h <= 60).then(|| at(1_483_142_400 + 25_740 + h).unwrap());
        assert_eq!(parse(&text), secs, "{text}");
    }
}

// spec: RFC9110:5.6.7:32 RFC9110:5.6.7:9 RFC9110:5.6.7:3
// RFC 9110, 5.6.7: a two-digit year that appears to be more than 50 years
// in the future is the most recent past year with these digits. The clock
// is a parameter, and only this form reads it.
#[test]
fn a_two_digit_year_is_at_most_50_years_ahead() {
    for (text, secs) in [
        ("Wednesday, 01-Jan-76 00:00:00 GMT", Some(3_345_062_400)), // 2076
        ("Monday, 01-Jun-76 00:00:00 GMT", Some(3_358_195_200)),    // 2076, 50 years
        ("Tuesday, 01-Jun-76 00:00:01 GMT", Some(202_435_201)),     // 1976
        ("Wednesday, 02-Jun-76 00:00:00 GMT", Some(202_521_600)),   // 1976
        ("Wednesday, 01-Dec-76 00:00:00 GMT", Some(218_246_400)),   // 1976
        ("Saturday, 01-Jan-77 00:00:00 GMT", Some(220_924_800)),    // 1977
        // The day name is that of the year the rule chooses.
        ("Thursday, 01-Jan-76 00:00:00 GMT", None),
        ("Thursday, 01-Jan-70 00:00:00 GMT", None),
    ] {
        assert_eq!(parse(text), secs.and_then(at), "{text}");
    }
    // In 1990, "94" is 1994; in 2050 too: 2094 would be 44 years ahead, but
    // its 6 November is a Saturday.
    let in_1990 = parse_http_date(RFC850, || at(631_152_000).unwrap());
    assert_eq!(in_1990, at(784_111_777));
    let in_2050 = |text| parse_http_date(text, || at(2_524_608_000).unwrap());
    assert_eq!(in_2050(RFC850), None);
    assert_eq!(
        in_2050("Saturday, 06-Nov-94 08:49:37 GMT"),
        at(3_939_871_777)
    );
    for text in [FIXDATE, ASCTIME] {
        let t = parse_http_date(text, || unreachable!("four digits need no clock"));
        assert_eq!(t, at(784_111_777));
    }
}
