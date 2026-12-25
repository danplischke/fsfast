//! HTTP dates (RFC 9110, section 5.6.7).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::ascii_string;

const SECS_PER_DAY: i64 = 86_400;

/// 0001-01-01T00:00:00Z to 9999-12-31T23:59:59Z, in seconds since the epoch.
/// A parsed date outside them is refused: the times go to Python, whose
/// `datetime` has no others.
const PARSED_SECS: std::ops::RangeInclusive<i64> = -62_135_596_800..=253_402_300_799;

/// Monday first.
const DAY_NAMES: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

const MONTHS: [[u8; 3]; 12] = [
    *b"Jan", *b"Feb", *b"Mar", *b"Apr", *b"May", *b"Jun", *b"Jul", *b"Aug", *b"Sep", *b"Oct",
    *b"Nov", *b"Dec",
];

/// Parses an HTTP date in any of the three forms a recipient must accept:
/// `Sun, 06 Nov 1994 08:49:37 GMT`, `Sunday, 06-Nov-94 08:49:37 GMT` and
/// `Sun Nov  6 08:49:37 1994`.
///
/// Strict: no white space around the date (trim first), names in the case
/// of the RFC, a date that exists, and the day name of that date. Second 60,
/// a leap second, is the instant after second 59.
///
/// `now` is asked only for the second form, whose year has two digits: a
/// date more than 50 years after it is one of the past. `None` for anything
/// that is no date, for an instant outside the years 1 to 9999 (year 0, and
/// the leap second at the end of 9999), and for one the system's
/// [`SystemTime`] cannot hold (before 1601 on Windows).
#[rustfmt::skip] // One line per layout; rustfmt would write one per octet.
pub fn parse_http_date(text: &str, now: impl FnOnce() -> SystemTime) -> Option<SystemTime> {
    let (weekday, date, seconds) = match *text.as_bytes() {
        // Sun, 06 Nov 1994 08:49:37 GMT
        [
            w0, w1, w2, b',', b' ', d1, d2, b' ', m0, m1, m2, b' ', y1, y2, y3, y4, b' ',
            ref time @ .., b' ', b'G', b'M', b'T'
        ] => {
            let date = Date {
                year: number(&[y1, y2, y3, y4])?,
                month: month([m0, m1, m2])?,
                day: number(&[d1, d2])?,
            };
            (short_day([w0, w1, w2])?, date, time_of_day(time)?)
        }
        // Sun Nov  6 08:49:37 1994
        [w0, w1, w2, b' ', m0, m1, m2, b' ', d1, d2, b' ', ref time @ .., b' ', y1, y2, y3, y4] => {
            let date = Date {
                year: number(&[y1, y2, y3, y4])?,
                month: month([m0, m1, m2])?,
                // A space stands for a missing first digit.
                day: number(&[if d1 == b' ' { b'0' } else { d1 }, d2])?,
            };
            (short_day([w0, w1, w2])?, date, time_of_day(time)?)
        }
        // Sunday, 06-Nov-94 08:49:37 GMT
        _ => {
            let (name, rest) = text.split_once(", ")?;
            let weekday = DAY_NAMES.iter().position(|d| *d == name)?;
            let [d1, d2, b'-', m0, m1, m2, b'-', y1, y2, b' ', time @ .., b' ', b'G', b'M', b'T'] =
                rest.as_bytes()
            else {
                return None;
            };
            let seconds = time_of_day(time)?;
            let short = Date {
                year: number(&[*y1, *y2])?,
                month: month([*m0, *m1, *m2])?,
                day: number(&[*d1, *d2])?,
            };
            (weekday, short.nearest_century(seconds, now()), seconds)
        }
    };
    let days = date.days_since_epoch()?;
    if weekday_of(days) != weekday {
        return None;
    }
    let secs = days.checked_mul(SECS_PER_DAY)?.checked_add(seconds)?;
    if !PARSED_SECS.contains(&secs) {
        return None;
    }
    from_unix(secs)
}

/// Formats an instant as an IMF-fixdate, `Sun, 06 Nov 1994 08:49:37 GMT`,
/// the one form that may be sent. Parts of a second are dropped. `None` when
/// the year is not one of 0 to 9999.
#[rustfmt::skip] // As above.
pub fn format_http_date(t: SystemTime) -> Option<String> {
    let (days, seconds) = split_days(unix_seconds(t)?);
    let date = Date::from_days(days);
    if !(0..=9999).contains(&date.year) {
        return None;
    }
    let [w0, w1, w2, ..] = *DAY_NAMES.get(weekday_of(days))?.as_bytes() else {
        return None;
    };
    let [m0, m1, m2] = *MONTHS.get(usize::try_from(date.month).ok()?.checked_sub(1)?)?;
    let [y1, y2] = two_digits(date.year / 100);
    let [y3, y4] = two_digits(date.year % 100);
    let [d1, d2] = two_digits(date.day);
    let [h1, h2] = two_digits(seconds / 3600);
    let [n1, n2] = two_digits(seconds / 60 % 60);
    let [s1, s2] = two_digits(seconds % 60);
    let text = [
        w0, w1, w2, b',', b' ', d1, d2, b' ', m0, m1, m2, b' ', y1, y2, y3, y4, b' ', h1, h2, b':',
        n1, n2, b':', s1, s2, b' ', b'G', b'M', b'T'
    ];
    Some(ascii_string(text.to_vec()))
}

/// A date of the proleptic Gregorian calendar. Ordered by time.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Date {
    year: i64,
    month: i64,
    day: i64,
}

impl Date {
    /// The date `days` after 1970-01-01.
    fn from_days(days: i64) -> Self {
        // Years are counted from 1 March, so that the leap day is the last
        // day of a year, in cycles of 400 years (146 097 days). 719 468 days
        // lie between 0000-03-01 and the epoch.
        let days = days.saturating_add(719_468);
        let (cycle, day) = (days.div_euclid(146_097), days.rem_euclid(146_097));
        // Leap days before `day`: one every 1 460 days, less one every
        // 36 524, plus the one that ends the cycle.
        let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
        let day_of_year = day - (365 * year + year / 4 - year / 100);
        // The months from March have 153 days in every five.
        let from_march = (5 * day_of_year + 2) / 153;
        let (month, next_year) = if from_march < 10 {
            (from_march + 3, 0)
        } else {
            (from_march - 9, 1)
        };
        Date {
            year: cycle * 400 + year + next_year,
            month,
            day: day_of_year - (153 * from_march + 2) / 5 + 1,
        }
    }

    /// Days since 1970-01-01, or `None` when the month has no such day. The
    /// month is 1 to 12 and the year has at most four digits.
    fn days_since_epoch(self) -> Option<i64> {
        // The inverse of `from_days`, by the same counting from 1 March.
        let (year, from_march) = if self.month > 2 {
            (self.year, self.month - 3)
        } else {
            (self.year - 1, self.month + 9)
        };
        let (cycle, year) = (year.div_euclid(400), year.rem_euclid(400));
        let day_of_year = (153 * from_march + 2) / 5 + self.day - 1;
        let days = cycle * 146_097 + year * 365 + year / 4 - year / 100 + day_of_year - 719_468;
        // 31 April counts as 1 May: a date that exists survives.
        (Self::from_days(days) == self).then_some(days)
    }

    /// The date meant by one whose year has two digits: that of the current
    /// century, or the one before if it is more than 50 years ahead.
    fn nearest_century(mut self, seconds: i64, now: SystemTime) -> Self {
        let (days, now_seconds) = split_days(unix_seconds(now).unwrap_or(0));
        let mut limit = Self::from_days(days);
        self.year += limit.year - limit.year.rem_euclid(100);
        limit.year += 50;
        if (self, seconds) > (limit, now_seconds) {
            self.year -= 100;
        }
        self
    }
}

/// Monday is 0. The epoch was a Thursday.
fn weekday_of(days: i64) -> usize {
    usize::try_from((days % 7 + 10) % 7).unwrap_or(0)
}

fn short_day(name: [u8; 3]) -> Option<usize> {
    DAY_NAMES
        .iter()
        .position(|d| d.as_bytes().starts_with(&name))
}

/// 1 to 12.
fn month(name: [u8; 3]) -> Option<i64> {
    (1..).zip(MONTHS).find(|(_, m)| *m == name).map(|(n, _)| n)
}

/// `HH:MM:SS` in seconds. 23:59:60 is allowed.
fn time_of_day(text: &[u8]) -> Option<i64> {
    let [h1, h2, b':', n1, n2, b':', s1, s2] = *text else {
        return None;
    };
    let (hour, minute, second) = (number(&[h1, h2])?, number(&[n1, n2])?, number(&[s1, s2])?);
    (hour <= 23 && minute <= 59 && second <= 60).then_some(hour * 3600 + minute * 60 + second)
}

/// The value of a few decimal digits (callers pass two or four).
fn number(digits: &[u8]) -> Option<i64> {
    digits.iter().try_fold(0, |n, c| {
        c.is_ascii_digit().then(|| n * 10 + i64::from(c - b'0'))
    })
}

/// The digits of a number of 0 to 99.
fn two_digits(n: i64) -> [u8; 2] {
    let n = u8::try_from(n).unwrap_or(0);
    [b'0' + n / 10 % 10, b'0' + n % 10]
}

/// Whole days since the epoch and the seconds of the day.
fn split_days(secs: i64) -> (i64, i64) {
    (secs.div_euclid(SECS_PER_DAY), secs.rem_euclid(SECS_PER_DAY))
}

/// Seconds since the epoch, rounded towards the past.
fn unix_seconds(t: SystemTime) -> Option<i64> {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).ok(),
        Err(e) => {
            let d = e.duration();
            let secs = i64::try_from(d.as_secs()).ok()?;
            secs.checked_add(i64::from(d.subsec_nanos() > 0))?
                .checked_neg()
        }
    }
}

fn from_unix(secs: i64) -> Option<SystemTime> {
    let distance = Duration::from_secs(secs.unsigned_abs());
    if secs < 0 {
        UNIX_EPOCH.checked_sub(distance)
    } else {
        UNIX_EPOCH.checked_add(distance)
    }
}
