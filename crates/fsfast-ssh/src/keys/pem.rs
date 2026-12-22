//! The textual framing of key files: RFC 7468 ("-----BEGIN label-----",
//! base64 lines, "-----END label-----") and the header fields that the
//! legacy encryption of RFC 1421 puts in front of the base64 text.

use zeroize::Zeroizing;

use super::base64;
use crate::{Error, ErrorKind, Result};

/// One framed block of a key file.
pub(crate) struct Block {
    /// The label of the BEGIN line, for example `RSA PRIVATE KEY`.
    pub(crate) label: String,
    /// The header fields between the BEGIN line and the base64 text, as
    /// (name, value); only legacy encrypted files have them.
    pub(crate) headers: Vec<(String, String)>,
    /// The decoded bytes.
    pub(crate) data: Zeroizing<Vec<u8>>,
}

fn bad(what: &str) -> Error {
    Error::new(ErrorKind::Malformed, format!("key file: {what}"))
}

/// The white space of RFC 7468, section 2, that is not a line end (HT, VT,
/// FF and SP) removed from both ends of a line. `trim_ascii` would leave
/// VT; OpenSSL and ssh-keygen drop every byte up to SP from the end of a
/// line, so files with a VT or FF there exist and are read by them.
fn trim(line: &[u8]) -> &[u8] {
    let space = |b: &u8| matches!(*b, b'\t' | 0x0b | 0x0c | b' ');
    let start = line.iter().position(|b| !space(b)).unwrap_or(line.len());
    let end = line
        .iter()
        .rposition(|b| !space(b))
        .map_or(start, |i| i + 1);
    line.get(start..end).unwrap_or_default()
}

/// The label of a boundary line `-----<kind> <label>-----`.
fn boundary<'a>(line: &'a [u8], kind: &[u8]) -> Option<&'a [u8]> {
    line.strip_prefix(b"-----")?
        .strip_prefix(kind)?
        .strip_prefix(b" ")?
        .strip_suffix(b"-----")
}

/// The label of the one kind of block that may stand in front of a private
/// key block: `openssl ecparam -genkey` writes the curve's parameters there.
const EC_PARAMETERS: &str = "EC PARAMETERS";

/// Reads the private key block of `text`: the first framed block, after
/// any number of `EC PARAMETERS` blocks.
///
/// A parameters block must be well formed (ssh-keygen refuses the file
/// otherwise) but what it holds is not looked at: an EC key block names its
/// curve itself, and neither OpenSSL nor ssh-keygen compares the two. A
/// block of any other kind is returned as it is, so that the caller names
/// its label in the error: only parameters are skipped. The number of
/// blocks is bounded by the length of the file, which the caller limits.
pub(crate) fn parse_key(text: &[u8]) -> Result<Block> {
    let mut lines = lines(text);
    let mut skipped = false;
    loop {
        let block = match read_block(&mut lines, text.len()) {
            Ok(block) => block,
            Err(Missing::Begin) if skipped => {
                return Err(bad("an EC PARAMETERS block and no private key block"));
            }
            Err(missing) => return Err(missing.into()),
        };
        if block.label != EC_PARAMETERS {
            return Ok(block);
        }
        skipped = true;
    }
}

/// Reads the first framed block of `text`.
///
/// Lines end with LF, CRLF or CR. Lines before the BEGIN line and after the
/// END line are ignored, as are empty lines and white space around a line.
/// Between the two, a line with a colon is a header field (they come before
/// the base64 text) and every other line is base64 text, decoded strictly.
///
/// What is looked at byte by byte is where the lines end; the base64 text,
/// which is secret in a private key file, goes to a decoder that does not
/// branch on it.
pub(crate) fn parse(text: &[u8]) -> Result<Block> {
    read_block(&mut lines(text), text.len()).map_err(Error::from)
}

/// The lines of a file without the white space around them; empty lines
/// are left out. Splitting at both CR and LF makes an empty line out of
/// CRLF.
fn lines(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    text.split(|b| *b == b'\n' || *b == b'\r')
        .map(trim)
        .filter(|line| !line.is_empty())
}

/// Why no block was read: there is none (left), or one is not well formed.
enum Missing {
    Begin,
    Bad(Error),
}

impl From<Missing> for Error {
    fn from(missing: Missing) -> Self {
        match missing {
            Missing::Begin => bad("no -----BEGIN line"),
            Missing::Bad(err) => err,
        }
    }
}

impl From<Error> for Missing {
    fn from(err: Error) -> Self {
        Self::Bad(err)
    }
}

/// Reads the next framed block from `lines`, leaving the lines after its
/// END line. `file_len` is the length of the whole file.
fn read_block<'a>(
    lines: &mut impl Iterator<Item = &'a [u8]>,
    file_len: usize,
) -> std::result::Result<Block, Missing> {
    let label = lines
        .by_ref()
        .find_map(|line| boundary(line, b"BEGIN"))
        .ok_or(Missing::Begin)?;
    let label = std::str::from_utf8(label)
        .map_err(|_| bad("a label that is not text"))?
        .to_owned();
    let mut headers = Vec::new();
    // The file's length is a bound for one block's text, so the buffer,
    // which holds secret text, never grows and leaves no copy behind.
    let mut encoded = Zeroizing::new(Vec::with_capacity(file_len));
    let mut ended = false;
    for line in lines {
        if line.starts_with(b"-----") {
            // The label is public, so it is compared directly.
            if boundary(line, b"END") != Some(label.as_bytes()) {
                return Err(bad("the -----END line does not match the -----BEGIN line").into());
            }
            ended = true;
            break;
        }
        // Whether a line is a header field is decided by a colon, which the
        // base64 alphabet does not have.
        if let Some(colon) = line.iter().position(|b| *b == b':') {
            if !encoded.is_empty() {
                return Err(bad("a header field after the base64 text").into());
            }
            let (name, value) = line.split_at_checked(colon).unwrap_or((line, b""));
            let value = value.strip_prefix(b":").unwrap_or(value);
            let field = |bytes: &[u8]| {
                std::str::from_utf8(trim(bytes))
                    .map(str::to_owned)
                    .map_err(|_| bad("a header field that is not text"))
            };
            headers.push((field(name)?, field(value)?));
        } else {
            encoded.extend_from_slice(line);
        }
    }
    if !ended {
        return Err(bad("no -----END line").into());
    }
    if encoded.is_empty() {
        return Err(bad("no data between the -----BEGIN and -----END lines").into());
    }
    let data = base64::decode(&encoded)?;
    Ok(Block {
        label,
        headers,
        data,
    })
}

/// Decodes hexadecimal digits of either case: the IV of a `DEK-Info` field,
/// which is public.
pub(crate) fn decode_hex(text: &str) -> Result<Vec<u8>> {
    let digit = |c: u8| match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        b'A'..=b'F' => Ok(c - b'A' + 10),
        _ => Err(bad("a character that is not a hexadecimal digit")),
    };
    let (pairs, tail) = text.as_bytes().as_chunks::<2>();
    if !tail.is_empty() {
        return Err(bad("an odd number of hexadecimal digits"));
    }
    pairs
        .iter()
        .map(|[hi, lo]| Ok((digit(*hi)? << 4) | digit(*lo)?))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = "Zm9vYmFy";

    fn block(text: &str) -> Block {
        parse(text.as_bytes()).unwrap()
    }

    fn refused(text: &str) -> Error {
        let Err(err) = parse(text.as_bytes()) else {
            panic!("accepted: {text:?}");
        };
        assert_eq!(err.kind(), ErrorKind::Malformed, "{text:?}");
        err
    }

    // spec: RFC7468:2:1 RFC7468:2:2 RFC7468:2:3 RFC7468:2:14 RFC7468:3:1
    // RFC 7468, 2 "General Considerations" and 3 "ABNF": the boundaries
    // "-----BEGIN label-----" and "-----END label-----" around base64 text,
    // and the label taken from the BEGIN line.
    #[test]
    fn a_block_is_read() {
        let b = block("-----BEGIN PRIVATE KEY-----\nZm9v\nYmFy\n-----END PRIVATE KEY-----\n");
        assert_eq!(b.label, "PRIVATE KEY");
        assert_eq!(b.data.as_slice(), b"foobar");
        assert!(b.headers.is_empty());
        let b =
            block("-----BEGIN OPENSSH PRIVATE KEY-----\nZg==\n-----END OPENSSH PRIVATE KEY-----");
        assert_eq!(b.label, "OPENSSH PRIVATE KEY");
        assert_eq!(b.data.as_slice(), b"f");
    }

    // spec: RFC7468:2:8 RFC7468:3:2
    // RFC 7468, 2: the label of the END line must be the label of the BEGIN
    // line; a parser may ignore a difference, and this one does not.
    #[test]
    fn the_end_label_must_match() {
        refused(&format!("-----BEGIN A-----\n{BODY}\n-----END B-----\n"));
        refused(&format!("-----BEGIN A-----\n{BODY}\n-----END A----\n"));
        refused(&format!("-----BEGIN A-----\n{BODY}\n-----BEGIN A-----\n"));
        refused(&format!("-----BEGIN A-----\n{BODY}\n"));
        refused(&format!("{BODY}\n-----END A-----\n"));
        refused("-----BEGIN A-----\n-----END A-----\n");
        refused("");
    }

    // spec: RFC7468:2:4
    // RFC 7468, 2: data before the BEGIN line is permitted and must not
    // make the parser malfunction; the same goes for text after the END
    // line.
    #[test]
    fn text_around_the_block_is_ignored() {
        let text = format!(
            "Subject: a key\nexplanatory text\n\n-----BEGIN A-----\n{BODY}\n-----END A-----\ntrailer: x\n"
        );
        assert_eq!(block(&text).data.as_slice(), b"foobar");
    }

    // spec: RFC7468:2:6 RFC7468:3:4 RFC7468:3:6
    // RFC 7468, 2: parsers must handle different newline conventions, and
    // should ignore white space; section 3's lax grammar allows white space
    // around lines.
    #[test]
    fn every_newline_convention_is_read() {
        for newline in ["\n", "\r\n", "\r"] {
            let text = format!(
                "-----BEGIN A-----{newline}Zm9v{newline}YmFy{newline}-----END A-----{newline}"
            );
            assert_eq!(block(&text).data.as_slice(), b"foobar", "{newline:?}");
        }
        let text = "\n\n  -----BEGIN A-----  \n\n \tZm9v \n\nYmFy\t\n-----END A-----";
        assert_eq!(block(text).data.as_slice(), b"foobar");
    }

    // spec: RFC7468:3:4
    // RFC 7468, 3: white space after a line is ignored; which bytes those
    // are is said in section 2 (the row RFC7468:2:5): "whitespace means HT (0x09), VT (0x0B), FF (0x0C), SP
    // (0x20), CR (0x0D), and LF (0x0A)". Each of the four that do not end a
    // line is ignored at both ends of a line (section 3, Figure 2:
    // "W = WSP / CR / LF / %x0B / %x0C"). OpenSSL 4.1.1 and ssh-keygen
    // 10.6p1 read a key file with a VT or FF after every line. No other
    // control character is white space.
    #[test]
    fn white_space_is_what_rfc_7468_says() {
        for space in ["\t", "\x0b", "\x0c", " ", " \x0b\t\x0c"] {
            let text = format!(
                "{space}-----BEGIN A-----{space}\n{space}Zm9v{space}\n{space}YmFy{space}\n{space}-----END A-----{space}\n"
            );
            assert_eq!(block(&text).data.as_slice(), b"foobar", "{space:?}");
            assert_eq!(trim(format!("{space}{space}").as_bytes()), b"", "{space:?}");
        }
        for other in ["\x00", "\x08", "\x1f", "\x7f", "\u{a0}"] {
            refused(&format!(
                "-----BEGIN A-----\nZm9v{other}\nYmFy\n-----END A-----\n"
            ));
            assert_eq!(trim(other.as_bytes()), other.as_bytes());
        }
        assert_eq!(trim(b" a b \t"), b"a b");
    }

    // spec: RFC7468:3:3 RFC7468:3:5 RFC4648:3.3:1
    // RFC 7468, 3: the body is base64 text (with the padding the strict
    // grammar asks for). A character outside the alphabet inside a line, and
    // text that is not padded, is refused: the SHOULD of section 2, to
    // ignore such characters, is taken for white space around lines only.
    #[test]
    fn the_body_must_be_strict_base64() {
        for body in ["Zm9v YmFy", "Zm9v*mFy", "Zm9vYg", "Zm9vYg=", "Zg==\nZg=="] {
            refused(&format!("-----BEGIN A-----\n{body}\n-----END A-----\n"));
        }
        // Padding on a line of its own is the same text.
        let b = block("-----BEGIN A-----\nZm9vYg\n==\n-----END A-----\n");
        assert_eq!(b.data.as_slice(), b"foob");
    }

    // spec: RFC1421:4.6.1.1:3
    // RFC 1421, 4.6.1.1 "Proc-Type Field": header fields come before the
    // encoded text, each a name, a colon and a value (here with its two
    // subfields).
    #[test]
    fn header_fields_are_read() {
        let text = format!(
            "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,00FF\n\n{BODY}\n-----END RSA PRIVATE KEY-----\n"
        );
        let b = block(&text);
        let field = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        assert_eq!(
            b.headers,
            [
                field("Proc-Type", "4,ENCRYPTED"),
                field("DEK-Info", "AES-128-CBC,00FF")
            ]
        );
        assert_eq!(b.data.as_slice(), b"foobar");
        refused(&format!(
            "-----BEGIN A-----\n{BODY}\nProc-Type: 4,ENCRYPTED\n-----END A-----\n"
        ));
    }

    // spec: none
    // The IV of a DEK-Info field is hexadecimal (RFC 1423, 1.1; the legacy
    // key tests read real ones); OpenSSL writes upper case and reads both.
    #[test]
    fn hexadecimal_digits_of_either_case() {
        assert_eq!(decode_hex("00ffA9").unwrap(), [0, 0xff, 0xa9]);
        assert_eq!(decode_hex("").unwrap(), [] as [u8; 0]);
        assert!(decode_hex("0").is_err());
        assert!(decode_hex("0g").is_err());
        assert!(decode_hex("0 ").is_err());
    }
}
