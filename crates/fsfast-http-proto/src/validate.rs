//! The octets RFC 9110 allows in names, methods and values. The value types
//! are built on these checks, and so will be the request encoders.

/// Whether `b` is a `tchar` (RFC 9110, 5.6.2): what names and methods are
/// made of.
#[must_use]
// The index is one octet and the table has 256 entries.
#[allow(clippy::indexing_slicing)]
pub const fn is_tchar(b: u8) -> bool {
    TCHAR[b as usize]
}

/// [`is_tchar`] of every octet: every name received is checked octet by
/// octet, and a load is cheaper than the comparisons.
const TCHAR: [bool; 256] = tchar_table();

// Const: an out-of-range index would not compile.
#[allow(clippy::indexing_slicing)]
const fn tchar_table() -> [bool; 256] {
    let mut table = [false; 256];
    let mut i = 0;
    while i < 256 {
        table[i] = matches!(
            i as u8,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
                | b'0'..=b'9'
                | b'A'..=b'Z'
                | b'a'..=b'z'
        );
        i += 1;
    }
    table
}

/// Whether `b` may stand in a field value: visible ASCII, `obs-text`
/// (0x80-0xFF), SP and HTAB (RFC 9110, 5.5). CR, LF, NUL and the other
/// control characters may not.
#[must_use]
pub const fn is_field_octet(b: u8) -> bool {
    matches!(b, b'\t' | 0x20..=0x7e | 0x80..=0xff)
}

/// Whether `s` is a `token`: one `tchar` or more (RFC 9110, 5.6.2).
#[must_use]
pub fn is_token(s: &[u8]) -> bool {
    !s.is_empty() && all(s, is_tchar)
}

/// Whether `ok` holds for every octet. Without an early exit, because the
/// compiler then checks many octets at a time, and nearly all input passes.
fn all(s: &[u8], ok: impl Fn(u8) -> bool) -> bool {
    s.iter().fold(true, |all, b| all & ok(*b))
}

/// Whether every octet of `s` may stand in a field value. The empty value is
/// one (RFC 9110, 5.5).
#[must_use]
pub fn is_field_value(s: &[u8]) -> bool {
    all(s, is_field_octet)
}
