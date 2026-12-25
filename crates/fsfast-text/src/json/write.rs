//! Writing (RFC 8259, 10).
//!
//! Only what must be escaped is escaped, with the two-character form where
//! there is one and `\u00xx` in lower case otherwise: the output of
//! `serde_json`, but for the last digit of some floats (`float` below).

use std::io::Write as _;

use super::number::{Number, Repr};
use super::parse::scan;
use super::value::Value;

/// `value` as JSON text without whitespace.
pub fn to_string(value: &Value<'_>) -> String {
    text(to_vec(value))
}

/// `value` as JSON text without whitespace, in UTF-8.
pub fn to_vec(value: &Value<'_>) -> Vec<u8> {
    let mut out = Vec::with_capacity(128);
    write(&mut out, value, None);
    out
}

/// `value` as JSON text for people: each member and element on a line of its
/// own, indented by two spaces per level. Empty objects and arrays stay `{}`
/// and `[]`, and no line feed follows the text.
pub fn to_string_pretty(value: &Value<'_>) -> String {
    let mut out = Vec::with_capacity(128);
    write(&mut out, value, Some(0));
    text(out)
}

/// Writes one object member by member, in the order given and without a tree:
/// for a line that is written once per operation, or whose order a reader
/// looks at.
///
/// ```
/// use fsfast_text::json::ObjectWriter;
///
/// let line = ObjectWriter::new().member("t", "end").member("events", 3u64).finish();
/// assert_eq!(line, br#"{"t":"end","events":3}"#);
/// ```
#[derive(Clone)]
pub struct ObjectWriter(Vec<u8>);

impl ObjectWriter {
    /// An object without members.
    #[allow(clippy::new_without_default)] // Nothing generic builds one.
    pub fn new() -> Self {
        let mut out = Vec::with_capacity(128);
        out.push(b'{');
        Self(out)
    }

    /// Add a member. The caller gives each name once (RFC 8259, 4); it is
    /// not checked.
    #[must_use]
    pub fn member<'v>(mut self, name: &str, value: impl Into<Value<'v>>) -> Self {
        // Longer than the opening brace: there is a member before this one.
        if self.0.len() > 1 {
            self.0.push(b',');
        }
        string(&mut self.0, name);
        self.0.push(b':');
        write(&mut self.0, &value.into(), None);
        self
    }

    /// The text, in UTF-8.
    pub fn finish(mut self) -> Vec<u8> {
        self.0.push(b'}');
        self.0
    }
}

/// What [`write`] wrote, which is UTF-8: whole strings, cut at ASCII
/// characters only, and ASCII.
fn text(out: Vec<u8>) -> String {
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Append `value`. `level` is the indentation of the line it starts on.
fn write(out: &mut Vec<u8>, value: &Value<'_>, level: Option<usize>) {
    match value {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(true) => out.extend_from_slice(b"true"),
        Value::Bool(false) => out.extend_from_slice(b"false"),
        Value::Number(n) => number(out, n),
        Value::String(s) => string(out, s),
        Value::Array(items) => {
            out.push(b'[');
            let inner = level.map(|l| l + 1);
            for (i, item) in items.iter().enumerate() {
                separate(out, i, inner);
                write(out, item, inner);
            }
            close(out, items.is_empty(), level);
            out.push(b']');
        }
        Value::Object(members) => {
            out.push(b'{');
            let inner = level.map(|l| l + 1);
            for (i, (name, value)) in members.iter().enumerate() {
                separate(out, i, inner);
                string(out, name);
                out.push(b':');
                if level.is_some() {
                    out.push(b' ');
                }
                write(out, value, inner);
            }
            close(out, members.is_empty(), level);
            out.push(b'}');
        }
    }
}

/// What precedes element or member number `i`.
fn separate(out: &mut Vec<u8>, i: usize, level: Option<usize>) {
    if i > 0 {
        out.push(b',');
    }
    if let Some(level) = level {
        line(out, level);
    }
}

/// What precedes the closing bracket.
fn close(out: &mut Vec<u8>, empty: bool, level: Option<usize>) {
    if let Some(level) = level
        && !empty
    {
        line(out, level);
    }
}

fn line(out: &mut Vec<u8>, level: usize) {
    out.push(b'\n');
    for _ in 0..level {
        out.extend_from_slice(b"  ");
    }
}

fn number(out: &mut Vec<u8>, n: &Number) {
    let mut rest = match n.0 {
        Repr::Pos(n) => n,
        Repr::Neg(n) => {
            out.push(b'-');
            n.unsigned_abs()
        }
        Repr::Float(x) => {
            float(out, x);
            return;
        }
    };
    // By hand, because the formatting machinery takes longer than writing a
    // whole member. `u64::MAX` has 20 digits.
    let mut digits = [b'0'; 20];
    let mut len = 0;
    for pair in digits.as_chunks_mut::<2>().0.iter_mut().rev() {
        let two = (rest % 100) as u8;
        *pair = [b'0' + two / 10, b'0' + two % 10];
        rest /= 100;
        len += if two < 10 && rest == 0 { 1 } else { 2 };
        if rest == 0 {
            break;
        }
    }
    out.extend_from_slice(digits.get(20 - len..).unwrap_or_default());
}

/// The shortest text that reads back as `x`, which is finite, in the form
/// `serde_json` gives it: with an exponent from 1e+16 up and from 1e-6 down.
/// Where two texts are as short and as near, Rust takes the one above and
/// `serde_json` the one with the even digit.
fn float(out: &mut Vec<u8>, x: f64) {
    // Writing to a `Vec` does not fail.
    if (1e-5..1e-4).contains(&x.abs()) {
        // Here `Debug` has an exponent already. `Display` never has one.
        let _ = write!(out, "{x}");
        return;
    }
    let start = out.len();
    let _ = write!(out, "{x:?}");
    let digits = out.get(start..).unwrap_or_default();
    if let Some(e) = digits.iter().position(|b| *b == b'e')
        && digits.get(e + 1) != Some(&b'-')
    {
        out.insert(start + e + 1, b'+');
    }
}

fn string(out: &mut Vec<u8>, s: &str) {
    out.push(b'"');
    let mut rest = s.as_bytes();
    // `scan` stops at exactly the characters that must be escaped.
    while let Some((run, [b, tail @ ..])) = rest.split_at_checked(scan(rest)) {
        out.extend_from_slice(run);
        let short = match b {
            0x08 => b'b',
            0x0c => b'f',
            b'\n' => b'n',
            b'\r' => b'r',
            b'\t' => b't',
            // The other control characters.
            0..0x20 => {
                let _ = write!(out, "\\u{b:04x}");
                rest = tail;
                continue;
            }
            b => *b,
        };
        out.extend_from_slice(&[b'\\', short]);
        rest = tail;
    }
    out.extend_from_slice(rest);
    out.push(b'"');
}
