//! The sink of `fsf`: one line per event on standard error, laid out as
//! `tracing-subscriber`'s default format.

use std::fmt::{self, Write as _};
use std::io::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use super::{Event, Filter, Level, Metadata, Sink, Value};

/// Writes `<time> <level> <target>: <message> <name>=<value>...` lines to
/// standard error.
///
/// * The time is UTC with microseconds, `2026-12-25T09:30:00.000001Z`.
/// * Strings are quoted, `%` and `?` values are as they format themselves.
/// * **One event is one line.** Line breaks and the other characters that
///   act on a terminal or change how the line reads (control characters but
///   tab, and Unicode's line, paragraph and direction marks) are written as
///   escapes (`\n`, `\x1b`, `\u{202e}`) in the message and in every value.
///   So a server's text can neither forge a line nor send terminal
///   commands. A `\` in the text itself is not doubled.
/// * An event is written with one call, so lines of threads do not mix.
///   What cannot be written is dropped without a word: a closed standard
///   error is not a reason to fail.
/// * After `fork()`: std's lock around standard error is taken for the
///   write. A child forked while another thread writes a line would wait
///   for it forever, as with every other use of [`std::io::stderr`].
#[derive(Clone, Debug)]
pub struct StderrSink {
    filter: Filter,
    ansi: bool,
}

impl StderrSink {
    /// A sink for the events `filter` takes, with terminal colours if
    /// `ansi`.
    pub fn new(filter: Filter, ansi: bool) -> Self {
        StderrSink { filter, ansi }
    }

    /// As the environment asks: [`Filter::from_env`], and colours unless
    /// `NO_COLOR` is set and not empty (also when standard error is not a
    /// terminal).
    pub fn from_env(default: Level) -> Self {
        let ansi = std::env::var("NO_COLOR").map_or(true, |v| v.is_empty());
        StderrSink::new(Filter::from_env(default), ansi)
    }

    /// The line for an event at the time `at`, with its line break.
    ///
    /// # Errors
    /// If a value's formatting fails.
    pub fn render(&self, event: &Event<'_>, at: SystemTime) -> Result<String, fmt::Error> {
        let paint = Paint(self.ansi);
        let mut out = String::with_capacity(256);

        paint.start(&mut out, DIM);
        write_time(&mut out, at)?;
        paint.end(&mut out);
        out.push(' ');

        let (name, colour) = match event.metadata().level() {
            Level::ERROR => ("ERROR", "31"),
            Level::WARN => (" WARN", "33"),
            Level::INFO => (" INFO", "32"),
            Level::DEBUG => ("DEBUG", "34"),
            Level::TRACE => ("TRACE", "35"),
        };
        paint.text(&mut out, colour, name);
        out.push(' ');

        paint.text(&mut out, DIM, event.metadata().target());
        paint.text(&mut out, DIM, ":");

        for (name, value) in event.fields() {
            out.push(' ');
            if name == "message" {
                match value {
                    Value::Str(text) => Escaped(&mut out).write_str(text)?,
                    value => write!(Escaped(&mut out), "{value:?}")?,
                }
            } else {
                paint.text(&mut out, ITALIC, name);
                paint.text(&mut out, DIM, "=");
                write!(Escaped(&mut out), "{value:?}")?;
            }
        }
        out.push('\n');
        Ok(out)
    }
}

impl Sink for StderrSink {
    fn max_level(&self) -> Option<Level> {
        self.filter.max_level()
    }

    fn enabled(&self, metadata: &Metadata) -> bool {
        self.filter.enabled(metadata)
    }

    fn event(&self, event: &Event<'_>) {
        if let Ok(line) = self.render(event, crate::clock::wall_now()) {
            let _ = std::io::stderr().write_all(line.as_bytes());
        }
    }
}

const DIM: &str = "2";
const ITALIC: &str = "3";

/// Terminal styles, if wanted.
#[derive(Clone, Copy)]
struct Paint(bool);

impl Paint {
    fn start(self, out: &mut String, code: &str) {
        if self.0 {
            out.push_str("\x1b[");
            out.push_str(code);
            out.push('m');
        }
    }

    fn end(self, out: &mut String) {
        if self.0 {
            out.push_str("\x1b[0m");
        }
    }

    fn text(self, out: &mut String, code: &str, text: &str) {
        self.start(out, code);
        out.push_str(text);
        self.end(out);
    }
}

/// Writes text with the characters that must not reach a terminal escaped.
struct Escaped<'a>(&'a mut String);

fn must_escape(c: char) -> bool {
    (c.is_control() && c != '\t')
        || matches!(
            c,
            // Line and paragraph separator; marks, embeddings, overrides
            // and isolates of the text direction.
            '\u{2028}' | '\u{2029}' | '\u{61c}' | '\u{200e}' | '\u{200f}'
                | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
}

impl fmt::Write for Escaped<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let mut rest = text;
        while let Some((at, c)) = rest.char_indices().find(|(_, c)| must_escape(*c)) {
            let (clean, tail) = rest.split_at(at);
            self.0.push_str(clean);
            match c {
                '\n' => self.0.push_str("\\n"),
                '\r' => self.0.push_str("\\r"),
                c if c.is_ascii() => write!(self.0, "\\x{:02x}", u32::from(c))?,
                c => write!(self.0, "\\u{{{:x}}}", u32::from(c))?,
            }
            rest = tail.get(c.len_utf8()..).unwrap_or("");
        }
        self.0.push_str(rest);
        Ok(())
    }
}

/// `YYYY-MM-DDTHH:MM:SS.ffffffZ`. A time outside the years 0 to 9999, which
/// has no such form, is `<unknown time>`.
fn write_time(out: &mut String, at: SystemTime) -> fmt::Result {
    const DAY: i64 = 86_400;
    // 0000-01-01 and 10000-01-01, in seconds since 1970.
    const YEARS: std::ops::Range<i64> = -62_167_219_200..253_402_300_800;

    let micros = match at.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_micros()).ok(),
        // Rounded down, as times after 1970 are.
        Err(before) => i64::try_from(before.duration().as_nanos().div_ceil(1000))
            .ok()
            .map(|n| -n),
    };
    let Some(micros) = micros.filter(|m| YEARS.contains(&m.div_euclid(1_000_000))) else {
        out.push_str("<unknown time>");
        return Ok(());
    };
    let seconds = micros.div_euclid(1_000_000);
    let (days, second) = (seconds.div_euclid(DAY), seconds.rem_euclid(DAY));

    // The civil date, counting years from 1 March so that the leap day ends
    // one: 400-year eras of 146,097 days, the first from 0000-03-01.
    let days = days + 719_468;
    let (era, day) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = era * 400 + year + i64::from(month <= 2);

    write!(
        out,
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:06}Z",
        second / 3600,
        second / 60 % 60,
        second % 60,
        micros.rem_euclid(1_000_000),
    )
}
