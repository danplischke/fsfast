//! Lines of `MLST`/`MLSD` (RFC 3659, 7) and of `LIST` in the format of
//! `ls -l`, and the time format of RFC 3659, 2.3.

use std::time::{Duration, SystemTime};

use fsfast_core::{Error, Result};

/// One entry of `MLST` or `MLSD`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MlsxEntry<'a> {
    facts: &'a [u8],
    /// The name, spaces included.
    pub name: &'a [u8],
}

impl<'a> MlsxEntry<'a> {
    /// Split `line` (without line end) at its first space: facts hold none,
    /// so everything after it is the name.
    pub fn parse(line: &'a [u8]) -> Result<MlsxEntry<'a>> {
        match line.iter().position(|&b| b == b' ') {
            Some(space) => Ok(MlsxEntry {
                facts: line.get(..space).unwrap_or_default(),
                name: line.get(space + 1..).unwrap_or_default(),
            }),
            None => Err(Error::protocol(format!(
                "not an MLSD entry: {:?}",
                String::from_utf8_lossy(line)
            ))),
        }
    }

    /// Fact names in lower case and values as sent, in the server's order.
    /// A value may hold a `=` (`type=OS.unix=symlink`).
    pub fn facts(&self) -> impl Iterator<Item = (String, String)> + 'a {
        self.facts.split(|&b| b == b';').filter_map(|fact| {
            let fact = String::from_utf8_lossy(fact);
            let (name, value) = fact.split_once('=')?;
            Some((name.to_ascii_lowercase(), value.to_owned()))
        })
    }
}

/// One line of `LIST`, as far as fsspec uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListEntry<'a> {
    /// `drwxr-xr-x` and the like.
    pub mode: &'a [u8],
    /// Owner, a name or a number.
    pub owner: &'a [u8],
    /// Group, a name or a number.
    pub group: &'a [u8],
    /// Size in bytes; 0 for devices, which have none.
    pub size: u64,
    /// Month, day, and time or year, as the server wrote them.
    pub modify: [&'a [u8]; 3],
    /// The name, spaces included; of a symbolic link the part before ` -> `.
    pub name: &'a [u8],
}

impl<'a> ListEntry<'a> {
    /// Parse `line` (without line end). `None` for lines that are not
    /// entries, such as `total 12`.
    ///
    /// The fields are those of fsspec's `_mlsd2`, with two repairs: spaces
    /// at the start of a name are kept, and the two numbers of a device do
    /// not shift the fields after them.
    pub fn parse(line: &'a [u8]) -> Option<ListEntry<'a>> {
        let mut rest = line;
        let mode = field(&mut rest)?;
        let _links = field(&mut rest)?;
        let owner = field(&mut rest)?;
        let group = field(&mut rest)?;
        let size = field(&mut rest)?;
        let size = if matches!(mode.first(), Some(b'b' | b'c')) && size.ends_with(b",") {
            let _minor = field(&mut rest)?;
            0
        } else {
            std::str::from_utf8(size).ok()?.parse().ok()?
        };
        let modify = [field(&mut rest)?, field(&mut rest)?, field(&mut rest)?];
        // Exactly one space separates the date from the name.
        let mut name = rest.get(1..).filter(|name| !name.is_empty())?;
        if mode.starts_with(b"l")
            && let Some(arrow) = name.windows(4).position(|w| w == b" -> ")
        {
            name = name.get(..arrow)?;
        }
        Some(ListEntry {
            mode,
            owner,
            group,
            size,
            modify,
            name,
        })
    }
}

/// Take the next field off `rest`, up to the space or tab that ends it.
fn field<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
    let blank = |b: &u8| matches!(b, b' ' | b'\t');
    let start = rest.iter().position(|b| !blank(b))?;
    let tail = rest.get(start..)?;
    let end = tail.iter().position(blank).unwrap_or(tail.len());
    let (field, after) = tail.split_at_checked(end)?;
    *rest = after;
    Some(field)
}

/// `YYYYMMDDHHMMSS[.fraction]` in UTC; `None` for anything else. A leap
/// second (60) is the first second of the next minute.
pub fn parse_time(text: &str) -> Option<SystemTime> {
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (text, None),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if whole.len() != 14 || !digits(whole) || fraction.is_some_and(|f| !digits(f)) {
        return None;
    }
    let number = |from: usize, to: usize| whole.get(from..to)?.parse::<i64>().ok();
    let (year, month, day) = (number(0, 4)?, number(4, 6)?, number(6, 8)?);
    let (hour, minute, second) = (number(8, 10)?, number(10, 12)?, number(12, 14)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    if year < 1000 || !(1..=days).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    // Days since 1970-01-01, with years that start in March so that the leap
    // day is the last of its year.
    let (y, m) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let days = 365 * y + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + day - 1 - 719_468;
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second;
    let distance = Duration::from_secs(seconds.unsigned_abs());
    let time = if seconds < 0 {
        SystemTime::UNIX_EPOCH.checked_sub(distance)?
    } else {
        SystemTime::UNIX_EPOCH.checked_add(distance)?
    };
    // Digits beyond nanoseconds are cut off.
    let nanos = format!("{:0<9}", fraction.unwrap_or_default());
    time.checked_add(Duration::from_nanos(nanos.get(..9)?.parse().ok()?))
}
