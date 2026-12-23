//! A chunk decoder written from RFC 9112, 7.1, that shares no code with ours:
//! the oracle of the tests and of the fuzz target `h1_body`, which includes
//! this file. It takes the whole body at once and knows no limits and no
//! field syntax.

/// The content of the chunked body at the start of `wire` and the number of
/// octets it takes, or `None` if it is refused or not all there.
pub(crate) fn decode(wire: &[u8]) -> Option<(Vec<u8>, usize)> {
    fn line(wire: &[u8], at: &mut usize) -> Option<String> {
        let rest = &wire[*at..];
        let lf = rest.iter().position(|b| *b == b'\n')?;
        let line = rest[..lf].strip_suffix(b"\r")?;
        if line.contains(&b'\r') {
            return None;
        }
        *at += lf + 1;
        Some(line.iter().map(|b| char::from(*b)).collect())
    }
    let (mut at, mut body) = (0, Vec::new());
    loop {
        let size = line(wire, &mut at)?;
        let digits: String = size.chars().take_while(char::is_ascii_hexdigit).collect();
        let tail = size[digits.len()..].trim_start_matches([' ', '\t']);
        if digits.is_empty()
            || !(tail.is_empty() || tail.starts_with(';'))
            || tail
                .chars()
                .any(|c| c.is_control() && c != '\t' && u32::from(c) < 0x80)
        {
            return None;
        }
        let n = usize::try_from(u64::from_str_radix(&digits, 16).ok()?).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(wire.get(at..at.checked_add(n)?)?);
        at += n;
        if wire.get(at..at + 2)? != b"\r\n" {
            return None;
        }
        at += 2;
    }
    while !line(wire, &mut at)?.is_empty() {}
    Some((body, at))
}
