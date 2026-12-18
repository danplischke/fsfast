//! The ports announced by `EPSV` (229, RFC 2428) and `PASV` (227, RFC 959).

use fsfast_core::{Error, Result};

/// The port of a 229 reply: `(<d><d><d><port><d>)`, with any printable
/// delimiter, after any text.
pub fn parse_epsv(text: &[u8]) -> Result<u16> {
    text.iter()
        .enumerate()
        .filter(|(_, b)| **b == b'(')
        .find_map(|(open, _)| extended_port(text.get(open + 1..)?))
        .ok_or_else(|| malformed("EPSV", text))
}

fn extended_port(inner: &[u8]) -> Option<u16> {
    let (head, rest) = inner.split_at_checked(3)?;
    let delimiter = *head.first()?;
    if !(33..=126).contains(&delimiter) || head.iter().any(|b| *b != delimiter) {
        return None;
    }
    // The closing parenthesis is looked for after the first digit, because
    // the delimiter itself may be one.
    let end = 1 + rest
        .get(1..)?
        .windows(2)
        .position(|w| w == [delimiter, b')'])?;
    port(number(rest.get(..end)?)?)
}

/// The port of a 227 reply: six numbers `h1,h2,h3,h4,p1,p2` somewhere in the
/// text, with or without parentheses (RFC 1123, 4.1.2.6).
///
/// The address is checked for form and dropped: servers behind NAT announce
/// one that cannot be reached, so the control connection's is used. Zero is
/// accepted although RFC 959, 5.3.2 starts at 1: real addresses have zeros.
pub fn parse_pasv(text: &[u8]) -> Result<u16> {
    text.split(|b| !(b.is_ascii_digit() || *b == b','))
        .find_map(|run| {
            let mut fields = run.split(|b| *b == b',');
            let mut next = || number(fields.next()?).filter(|n| *n <= 255);
            let numbers = [next()?, next()?, next()?, next()?, next()?, next()?];
            let [_, _, _, _, high, low] = numbers;
            // A trailing comma is punctuation, a seventh number is not.
            match fields.next() {
                None | Some([]) => port(high * 256 + low),
                Some(_) => None,
            }
        })
        .ok_or_else(|| malformed("PASV", text))
}

fn number(digits: &[u8]) -> Option<u32> {
    if digits.is_empty() || digits.len() > 5 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse().ok()
}

fn port(n: u32) -> Option<u16> {
    u16::try_from(n).ok().filter(|p| *p != 0)
}

fn malformed(verb: &str, text: &[u8]) -> Error {
    Error::protocol(format!(
        "no usable port in the reply to {verb}: {}",
        String::from_utf8_lossy(text)
    ))
}
