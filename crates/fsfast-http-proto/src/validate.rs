//! The octets RFC 9110 allows in names, methods and values. The value types
//! are built on these checks, and so will be the request encoders.

/// Whether `b` is a `tchar` (RFC 9110, 5.6.2): what names and methods are
/// made of.
#[must_use]
pub const fn is_tchar(b: u8) -> bool {
    matches!(
        b,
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
    )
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
