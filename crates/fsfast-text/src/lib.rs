//! Text encodings and a checksum that several fsfast backends need, without
//! dependencies (`docs/phases/dependencies-plan.md`, steps 1.1 to 1.3,
//! 1.12 and 2.5).
//!
//! * [`base64`]: base64 and base64url, strict decoding (RFC 4648, 4 and 5).
//! * [`hex`]: base16 (RFC 4648, 8).
//! * [`percent`]: percent-encoding (RFC 3986, 2) in the forms botocore,
//!   google-cloud-storage and `application/x-www-form-urlencoded` use.
//! * [`date`]: HTTP dates (RFC 9110, 5.6.7), all three forms.
//! * [`crc32c`]: CRC-32C (RFC 7143, 13.1), with the CPU's instructions where
//!   it has them.
//! * [`json`](mod@json): JSON (RFC 8259), a parser into a borrowed tree and a
//!   writer.
//!
//! Request signatures are computed over the output of these encoders, so
//! their output is fixed octet for octet.
//!
//! Keys and tokens go through the base64 and hex codecs. They are written
//! without a table that the data indexes and without a branch on it (what
//! the compiler makes of that is not checked), they allocate their output
//! once, so that no growing buffer leaves a copy behind, and an error never
//! says what the input was.

pub mod base64;
pub mod crc32c;
pub mod date;
pub mod hex;
pub mod json;
pub mod percent;

use std::fmt;

/// Why base64 or hex text was refused. It says nothing about the content of
/// the text, which may be a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeError {
    /// No encoder produces text of this length (padding included).
    InvalidLength,
    /// A character outside the alphabet, or a pad character that is not at
    /// the end.
    InvalidCharacter,
    /// The unused low bits of the last base64 character are not zero.
    NonZeroPadBits,
    /// The text does not decode to as many bytes as the output slice has.
    OutputLength,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidLength => "invalid length",
            Self::InvalidCharacter => {
                "a character outside the alphabet or a misplaced pad character"
            }
            Self::NonZeroPadBits => "non-zero pad bits in the last character",
            Self::OutputLength => "the text does not have the expected length",
        })
    }
}

impl std::error::Error for DecodeError {}

/// All ones when `condition` holds, else zero.
#[inline(always)]
pub(crate) fn mask(condition: bool) -> u8 {
    0u8.wrapping_sub(u8::from(condition))
}

/// The `String` of an encoder's output, which is ASCII by construction.
pub(crate) fn ascii_string(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}
