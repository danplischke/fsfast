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

/// Space and horizontal tab removed from both ends of a line.
fn trim(line: &[u8]) -> &[u8] {
    line.trim_ascii()
}

/// The label of a boundary line `-----<kind> <label>-----`.
fn boundary<'a>(line: &'a [u8], kind: &[u8]) -> Option<&'a [u8]> {
    line.strip_prefix(b"-----")?
        .strip_prefix(kind)?
        .strip_prefix(b" ")?
        .strip_suffix(b"-----")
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
    // Splitting at both CR and LF makes an empty line out of CRLF; empty
    // lines are skipped everywhere.
    let mut lines = text
        .split(|b| *b == b'\n' || *b == b'\r')
        .map(trim)
        .filter(|line| !line.is_empty());
    let label = lines
        .by_ref()
        .find_map(|line| boundary(line, b"BEGIN"))
        .ok_or_else(|| bad("no -----BEGIN line"))?;
    let label = std::str::from_utf8(label)
        .map_err(|_| bad("a label that is not text"))?
        .to_owned();
    let mut headers = Vec::new();
    let mut encoded = Zeroizing::new(Vec::with_capacity(text.len()));
    let mut ended = false;
    for line in lines {
        if line.starts_with(b"-----") {
            // The label is public, so it is compared directly.
            if boundary(line, b"END") != Some(label.as_bytes()) {
                return Err(bad("the -----END line does not match the -----BEGIN line"));
            }
            ended = true;
            break;
        }
        // Whether a line is a header field is decided by a colon, which the
        // base64 alphabet does not have.
        if let Some(colon) = line.iter().position(|b| *b == b':') {
            if !encoded.is_empty() {
                return Err(bad("a header field after the base64 text"));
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
        return Err(bad("no -----END line"));
    }
    if encoded.is_empty() {
        return Err(bad("no data between the -----BEGIN and -----END lines"));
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
