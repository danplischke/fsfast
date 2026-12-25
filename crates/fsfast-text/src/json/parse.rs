//! Reading (RFC 8259, 2 to 9).

use std::borrow::Cow;
use std::fmt;

use super::limits::MAX_DEPTH;
use super::map::{Map, Member};
use super::number::{Number, Repr};
use super::value::Value;

/// Why a text was refused, and where.
///
/// It never holds or prints any of the text, which may contain keys and
/// tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    kind: ErrorKind,
    offset: usize,
    line: usize,
    column: usize,
}

impl Error {
    /// What is wrong.
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// The position in the text, in bytes from 0.
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// The line of the position, from 1.
    pub fn line(&self) -> usize {
        self.line
    }

    /// The position in its line, in bytes from 1.
    pub fn column(&self) -> usize {
        self.column
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} at line {} column {}",
            self.kind, self.line, self.column
        )
    }
}

impl std::error::Error for Error {}

/// What is wrong with a text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The text ends inside a value, or holds none.
    UnexpectedEnd,
    /// Something else where a value must be (a trailing comma included).
    ExpectedValue,
    /// Something else where the name of a member must be.
    ExpectedName,
    /// No colon after a name.
    ExpectedColon,
    /// Neither a comma nor the closing bracket after an element.
    ExpectedCommaOrBracket,
    /// Neither a comma nor the closing brace after a member.
    ExpectedCommaOrBrace,
    /// A number the grammar does not have.
    InvalidNumber,
    /// A number beyond the range of `f64`.
    NumberOutOfRange,
    /// A control character in a string that is not escaped.
    ControlCharacter,
    /// An escape the grammar does not have.
    InvalidEscape,
    /// Half of an escaped surrogate pair.
    LoneSurrogate,
    /// Not UTF-8.
    InvalidUtf8,
    /// More than [`MAX_DEPTH`](super::limits::MAX_DEPTH) levels.
    TooDeep,
    /// Something after the value.
    TrailingCharacters,
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnexpectedEnd => "unexpected end of the JSON text",
            Self::ExpectedValue => "expected value",
            Self::ExpectedName => "expected a member name in quotation marks",
            Self::ExpectedColon => "expected `:`",
            Self::ExpectedCommaOrBracket => "expected `,` or `]`",
            Self::ExpectedCommaOrBrace => "expected `,` or `}`",
            Self::InvalidNumber => "invalid number",
            Self::NumberOutOfRange => "number out of range",
            Self::ControlCharacter => "control character in a string that is not escaped",
            Self::InvalidEscape => "invalid escape",
            Self::LoneSurrogate => "lone surrogate in an escape",
            Self::InvalidUtf8 => "invalid UTF-8",
            Self::TooDeep => "nested too deeply",
            Self::TrailingCharacters => "trailing characters",
        })
    }
}

/// An error before its line is counted.
struct Fail(ErrorKind, usize);

type Parsed<T> = Result<T, Fail>;

impl Fail {
    #[cold]
    fn locate(self, text: &[u8]) -> Error {
        let Self(kind, offset) = self;
        let before = text.get(..offset).unwrap_or(text);
        let start = before
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |i| i + 1);
        Error {
            kind,
            offset,
            line: before.iter().filter(|b| **b == b'\n').count() + 1,
            column: before.len() - start + 1,
        }
    }
}

/// The one JSON value that `text` is.
pub fn from_str(text: &str) -> Result<Value<'_>, Error> {
    let mut parser = Parser {
        text,
        pos: 0,
        items: Vec::new(),
        members: Vec::new(),
    };
    parser.document().map_err(|e| e.locate(text.as_bytes()))
}

/// The one JSON value that `text`, in UTF-8, is.
pub fn from_slice(text: &[u8]) -> Result<Value<'_>, Error> {
    // Checked in one pass, which is a small part of the time of parsing, so
    // that strings can be cut out without checking each again.
    match std::str::from_utf8(text) {
        Ok(text) => from_str(text),
        Err(e) => Err(Fail(ErrorKind::InvalidUtf8, e.valid_up_to()).locate(text)),
    }
}

const ONES: u64 = u64::from_ne_bytes([0x01; 8]);
const HIGH: u64 = u64::from_ne_bytes([0x80; 8]);

/// The position of the first quotation mark, reverse solidus or control
/// character, else the length: where a run of characters that stand for
/// themselves ends (RFC 8259, 7: `unescaped`).
#[inline]
pub(super) fn scan(text: &[u8]) -> usize {
    let (words, tail) = text.as_chunks::<8>();
    let mut at = 0;
    for word in words {
        // Eight bytes at a time. A subtraction borrows from the next byte
        // only after a hit, so the lowest marked byte is always a true one.
        let w = u64::from_le_bytes(*word);
        let quote = w ^ (ONES * b'"' as u64);
        let escape = w ^ (ONES * b'\\' as u64);
        let hits = (w.wrapping_sub(ONES * 0x20) & !w
            | quote.wrapping_sub(ONES) & !quote
            | escape.wrapping_sub(ONES) & !escape)
            & HIGH;
        if hits != 0 {
            return at + (hits.trailing_zeros() / 8) as usize;
        }
        at += 8;
    }
    at + tail
        .iter()
        .position(|b| matches!(b, b'"' | b'\\' | 0..=0x1f))
        .unwrap_or(tail.len())
}

struct Parser<'a> {
    text: &'a str,
    /// In bytes.
    pos: usize,
    /// The elements of all arrays that are open, the innermost last. Each
    /// closed array moves its own into one allocation of the right size.
    items: Vec<Value<'a>>,
    /// The same for the members of objects.
    members: Vec<Member<'a>>,
}

impl<'a> Parser<'a> {
    #[inline]
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }

    #[inline]
    fn rest(&self) -> &'a [u8] {
        self.text.as_bytes().get(self.pos..).unwrap_or_default()
    }

    /// Skip whitespace and look at the byte after it.
    #[inline]
    fn token(&mut self) -> Option<u8> {
        loop {
            match self.peek() {
                Some(b' ' | b'\n' | b'\r' | b'\t') => self.pos += 1,
                next => return next,
            }
        }
    }

    /// `kind` here, or the end of the text if this is it.
    #[cold]
    fn fail<T>(&self, kind: ErrorKind) -> Parsed<T> {
        let kind = match self.peek() {
            None => ErrorKind::UnexpectedEnd,
            Some(_) => kind,
        };
        Err(Fail(kind, self.pos))
    }

    fn document(&mut self) -> Parsed<Value<'a>> {
        let value = self.value(0)?;
        match self.token() {
            None => Ok(value),
            Some(_) => self.fail(ErrorKind::TrailingCharacters),
        }
    }

    /// A value inside `depth` arrays and objects.
    fn value(&mut self, depth: usize) -> Parsed<Value<'a>> {
        match self.token() {
            Some(b'"') => Ok(Value::String(self.string()?)),
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b'-' | b'0'..=b'9') => Ok(Value::Number(self.number()?)),
            Some(b't') => self.literal("true", Value::Bool(true)),
            Some(b'f') => self.literal("false", Value::Bool(false)),
            Some(b'n') => self.literal("null", Value::Null),
            _ => self.fail(ErrorKind::ExpectedValue),
        }
    }

    fn literal(&mut self, name: &str, value: Value<'a>) -> Parsed<Value<'a>> {
        for b in name.bytes() {
            if self.peek() != Some(b) {
                return self.fail(ErrorKind::ExpectedValue);
            }
            self.pos += 1;
        }
        // What follows is for the caller, which accepts a separator, a
        // closing bracket or the end and so refuses `nulll`.
        Ok(value)
    }

    /// Enter an array or object that is inside `depth` others.
    fn open(&mut self, depth: usize) -> Parsed<()> {
        if depth >= MAX_DEPTH {
            return self.fail(ErrorKind::TooDeep);
        }
        self.pos += 1;
        Ok(())
    }

    fn array(&mut self, depth: usize) -> Parsed<Value<'a>> {
        self.open(depth)?;
        if self.token() == Some(b']') {
            self.pos += 1;
            return Ok(Value::Array(Vec::new()));
        }
        let base = self.items.len();
        loop {
            let item = self.value(depth + 1)?;
            self.items.push(item);
            match self.token() {
                Some(b',') => self.pos += 1,
                Some(b']') => break,
                _ => return self.fail(ErrorKind::ExpectedCommaOrBracket),
            }
        }
        self.pos += 1;
        Ok(Value::Array(self.items.drain(base..).collect()))
    }

    fn object(&mut self, depth: usize) -> Parsed<Value<'a>> {
        self.open(depth)?;
        if self.token() == Some(b'}') {
            self.pos += 1;
            return Ok(Value::Object(Map::new()));
        }
        if self.members.capacity() == 0 {
            // One allocation instead of three for the objects services send.
            self.members.reserve(16);
        }
        let base = self.members.len();
        loop {
            if self.token() != Some(b'"') {
                return self.fail(ErrorKind::ExpectedName);
            }
            let name = self.string()?;
            if self.token() != Some(b':') {
                return self.fail(ErrorKind::ExpectedColon);
            }
            self.pos += 1;
            let value = self.value(depth + 1)?;
            self.members.push((name, value));
            match self.token() {
                Some(b',') => self.pos += 1,
                Some(b'}') => break,
                _ => return self.fail(ErrorKind::ExpectedCommaOrBrace),
            }
        }
        self.pos += 1;
        Ok(Value::Object(Map::from_stack(&mut self.members, base)))
    }

    /// The string whose opening quotation mark is next.
    fn string(&mut self) -> Parsed<Cow<'a, str>> {
        let start = self.pos + 1;
        let mut escaped = false;
        self.pos = start;
        loop {
            self.pos += scan(self.rest());
            match self.peek() {
                Some(b'"') => break,
                Some(b'\\') => {
                    escaped = true;
                    self.pos += 1;
                    // Whatever is escaped does not end the string. Only its
                    // first byte is skipped: `scan` passes over the others.
                    if self.peek().is_some() {
                        self.pos += 1;
                    }
                }
                _ => return self.fail(ErrorKind::ControlCharacter),
            }
        }
        let raw = self.slice(start)?;
        self.pos += 1;
        if escaped {
            unescape(raw, start).map(Cow::Owned)
        } else {
            Ok(Cow::Borrowed(raw))
        }
    }

    /// The text from `start` to the current position. Both are next to an
    /// ASCII character, so the cut never fails.
    #[inline]
    fn slice(&self, start: usize) -> Parsed<&'a str> {
        self.text
            .get(start..self.pos)
            .ok_or(Fail(ErrorKind::InvalidUtf8, start))
    }

    /// Skip digits and return them.
    #[inline]
    fn digits(&mut self) -> &'a [u8] {
        let rest = self.rest();
        let len = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        self.pos += len;
        rest.get(..len).unwrap_or_default()
    }

    /// `[ minus ] int [ frac ] [ exp ]`
    fn number(&mut self) -> Parsed<Number> {
        let start = self.pos;
        let negative = self.peek() == Some(b'-');
        if negative {
            self.pos += 1;
        }
        let first = self.pos;
        let digits = self.digits();
        match digits {
            [] => return self.fail(ErrorKind::InvalidNumber),
            [b'0', _, ..] => return Err(Fail(ErrorKind::InvalidNumber, first)),
            _ => {}
        }
        // The magnitude, if it fits.
        let mut integer = magnitude(digits);
        if self.peek() == Some(b'.') {
            integer = None;
            self.pos += 1;
            if self.digits().is_empty() {
                return self.fail(ErrorKind::InvalidNumber);
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            integer = None;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if self.digits().is_empty() {
                return self.fail(ErrorKind::InvalidNumber);
            }
        }
        let integer = match (integer, negative) {
            (Some(n), false) => Some(Repr::Pos(n)),
            // An integer has no negative zero: -0 is a float.
            (Some(0), true) => None,
            (Some(n), true) => 0i64.checked_sub_unsigned(n).map(Repr::Neg),
            (None, _) => None,
        };
        if let Some(n) = integer {
            return Ok(Number(n));
        }
        // Rust reads every text of the JSON grammar, rounds to the nearest
        // value and gives infinity beyond the range.
        self.slice(start)?
            .parse()
            .ok()
            .and_then(Number::from_f64)
            .ok_or(Fail(ErrorKind::NumberOutOfRange, start))
    }
}

/// The value of decimal digits, if it fits.
#[inline]
fn magnitude(digits: &[u8]) -> Option<u64> {
    let digit = |b: &u8| u64::from(b.wrapping_sub(b'0'));
    if digits.len() < 20 {
        // Fewer digits than `u64::MAX` has, so nothing can wrap.
        return Some(
            digits
                .iter()
                .fold(0u64, |n, b| n.wrapping_mul(10).wrapping_add(digit(b))),
        );
    }
    digits
        .iter()
        .try_fold(0u64, |n, b| n.checked_mul(10)?.checked_add(digit(b)))
}

/// The text `raw`, which stands at `offset` between two quotation marks,
/// without its escapes.
fn unescape(raw: &str, offset: usize) -> Parsed<String> {
    // No escape is shorter than what it stands for, so this never grows and
    // no copy of a secret is left behind.
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some((run, tail)) = rest.split_once('\\') {
        out.push_str(run);
        let at = offset + (raw.len() - tail.len()) - 1;
        let fail = |kind| Err(Fail(kind, at));
        let mut chars = tail.chars();
        let c = match chars.next() {
            Some(c @ ('"' | '\\' | '/')) => c,
            Some('b') => '\u{8}',
            Some('f') => '\u{c}',
            Some('n') => '\n',
            Some('r') => '\r',
            Some('t') => '\t',
            Some('u') => {
                let Some((unit, after)) = hex4(chars.as_str()) else {
                    return fail(ErrorKind::InvalidEscape);
                };
                chars = after.chars();
                if (0xD800..0xDC00).contains(&unit) {
                    let low = after.strip_prefix("\\u").and_then(hex4);
                    let Some((low @ 0xDC00..0xE000, after)) = low else {
                        return fail(ErrorKind::LoneSurrogate);
                    };
                    chars = after.chars();
                    let c = 0x10000 + ((unit - 0xD800) << 10) + (low - 0xDC00);
                    char::from_u32(c).unwrap_or(char::REPLACEMENT_CHARACTER)
                } else if let Some(c) = char::from_u32(unit) {
                    c
                } else {
                    // A low half without a high one before it.
                    return fail(ErrorKind::LoneSurrogate);
                }
            }
            _ => return fail(ErrorKind::InvalidEscape),
        };
        out.push(c);
        rest = chars.as_str();
    }
    out.push_str(rest);
    Ok(out)
}

/// The value of four hexadecimal digits, and the text after them.
fn hex4(text: &str) -> Option<(u32, &str)> {
    let (digits, rest) = text.split_at_checked(4)?;
    let mut value = 0;
    for c in digits.chars() {
        value = value * 16 + c.to_digit(16)?;
    }
    Some((value, rest))
}
