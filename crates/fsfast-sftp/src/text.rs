//! Text chosen by the server, made safe for a log record or an error
//! message.
//!
//! RFC 4251 section 9.2 asks a client to replace control characters in text
//! it displays, "to avoid attacks by sending terminal control characters":
//! an authentication banner, a keyboard-interactive prompt, an SFTP status
//! message or the server's stderr could otherwise carry an escape sequence
//! into the terminal or the log file of whoever reads our output. Every
//! such string goes through [`server_text`] before it is logged or put into
//! an `Error`.

use std::borrow::Cow;
use std::fmt::Write as _;

/// Limit, in bytes of the server's text, for one short field: an SFTP
/// status message, a keyboard-interactive name or prompt, one chunk of the
/// server's stderr. Longer text is cut and says so.
pub(crate) const MAX_SERVER_TEXT: usize = 1024;

/// Limit, in bytes of the server's text, for the multi-line fields: the
/// authentication banner (RFC 4252 section 5.4) and the keyboard-interactive
/// instruction (RFC 4256 section 3.3: "SHOULD NOT be truncated"; we bound it
/// all the same so that a server cannot make one log record arbitrarily
/// large, and mark the cut).
pub(crate) const MAX_SERVER_LONG_TEXT: usize = 8 * 1024;

/// Whether `c` must not reach a terminal or a log line as it is.
///
/// * C0 controls except tab (RFC 4251 exempts tab, CR and LF; CR and LF
///   are escaped here all the same, see [`server_text`]), and DEL;
/// * C1 controls U+0080..U+009F: U+009B is CSI, an 8-bit ESC `[`;
/// * the line and paragraph separators and the bidirectional formatting
///   characters. The RFC does not name these (they are format characters,
///   not control characters); they are escaped because they forge log lines
///   and reorder displayed text just as well.
fn is_unsafe(c: char) -> bool {
    match c {
        '\t' => false,
        '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' => true,
        '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => true,
        '\u{200e}' | '\u{200f}' | '\u{61c}' => true,
        _ => false,
    }
}

/// `text` with every control character replaced by a visible escape, cut
/// after `limit` bytes of input.
///
/// * CR and LF become the two characters `\r` and `\n`: the RFC lets a
///   client keep them, but a log record and an error message are one line,
///   and a raw newline would let the server forge the next record;
/// * tab stays (RFC 4251 section 9.2 exempts it and it is harmless);
/// * other C0 controls and DEL become `\xNN`; C1 controls and the format
///   characters of [`is_unsafe`] become `\u{NNNN}`;
/// * a backslash is not doubled, so that a Windows path in a status message
///   reads as the server wrote it. An escape in the output can therefore
///   also be literal text of the server; nothing depends on telling them
///   apart;
/// * text longer than `limit` bytes is cut at a character boundary at or
///   below the limit and ends with `... [truncated after N bytes]`
///   (RFC 4256 section 3.3: a truncation must be obvious).
///
/// Clean text within the limit is returned borrowed: the common case (an
/// OpenSSH status message) costs one scan and no allocation.
pub(crate) fn server_text(text: &str, limit: usize) -> Cow<'_, str> {
    // The longest prefix of at most `limit` bytes that ends at a character
    // boundary (all of `text` when it fits).
    let shown = text.split_at(text.floor_char_boundary(limit)).0;
    if shown.len() == text.len() && !text.chars().any(is_unsafe) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(shown.len() + 48);
    for c in shown.chars() {
        match c {
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            c if is_unsafe(c) => {
                // Writing to a String cannot fail.
                let _ = if (c as u32) < 0x80 {
                    write!(out, "\\x{:02x}", c as u32)
                } else {
                    write!(out, "\\u{{{:04x}}}", c as u32)
                };
            }
            c => out.push(c),
        }
    }
    if shown.len() < text.len() {
        let _ = write!(out, "... [truncated after {} bytes]", shown.len());
    }
    Cow::Owned(out)
}

/// [`server_text`] for bytes that should be UTF-8 and may not be: every
/// invalid sequence becomes U+FFFD first, so no raw byte of the server
/// reaches the output.
pub(crate) fn server_bytes(bytes: &[u8], limit: usize) -> String {
    // Decode a bounded prefix only. Four bytes more than the limit are
    // enough for the cut to be noticed; a character split by this prefix
    // starts beyond the limit and is never shown.
    let head = bytes.get(..limit.saturating_add(4)).unwrap_or(bytes);
    server_text(&String::from_utf8_lossy(head), limit).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const L: usize = MAX_SERVER_TEXT;

    // spec: RFC4251:9.2:1 RFC4252:5.4:8 RFC4256:3.3:13
    // RFC 4251, 9.2 "Control Character Filtering": the client SHOULD replace
    // any control characters (except tab, carriage return, and newline) with
    // safe sequences; RFC 4252 5.4 and RFC 4256 3.3 ask for that filter on
    // banners and keyboard-interactive fields.
    #[test]
    fn every_c0_control_and_del_is_replaced() {
        for b in (0u8..0x20).chain([0x7f]) {
            let c = b as char;
            let input = format!("a{c}b");
            let out = server_text(&input, L);
            let want = match c {
                '\t' => "a\tb".to_owned(),
                '\r' => "a\\rb".to_owned(),
                '\n' => "a\\nb".to_owned(),
                _ => format!("a\\x{b:02x}b"),
            };
            assert_eq!(out, want, "byte {b:#04x}");
            assert!(
                !out.chars().any(|c| c.is_control() && c != '\t'),
                "byte {b:#04x} left a control character in {out:?}"
            );
        }
    }

    // spec: RFC4251:9.2:1 RFC4252:5.4:8
    // RFC 4251, 9.2: "to avoid attacks by sending terminal control
    // characters"; RFC 4252, 5.4: the banner filter exists for that. The
    // sequences are the ones a terminal acts on: ESC [ 2 J (clear screen),
    // OSC 0 (set the title, ended by BEL), and the 8-bit CSI U+009B.
    #[test]
    fn terminal_escape_sequences_are_defused() {
        assert_eq!(
            server_text("hello\x1b[2J\x1b[1;31mworld", L),
            "hello\\x1b[2J\\x1b[1;31mworld"
        );
        assert_eq!(server_text("\x1b]0;owned\x07", L), "\\x1b]0;owned\\x07");
        // C1 controls encoded in UTF-8 (0xC2 0x80..0x9F), all of them.
        for cp in 0x80u32..=0x9f {
            let c = char::from_u32(cp).unwrap();
            assert_eq!(
                server_text(&format!("x{c}2Jy"), L),
                format!("x\\u{{{cp:04x}}}2Jy")
            );
        }
        // The first characters after the C1 block are printable and stay.
        assert_eq!(server_text("\u{a0}\u{a1}é", L), "\u{a0}\u{a1}é");
    }

    // spec: RFC4252:5.4:7
    // RFC 4252, 5.4: "The 'message' may consist of multiple lines, with line
    // breaks indicated by CRLF pairs"; RFC 4256, 3.3: "All clients MUST
    // properly handle an instruction field with embedded newlines". Both
    // stay one record: the breaks are visible as \r\n and tabs are kept.
    #[test]
    fn line_breaks_become_visible_and_tabs_stay() {
        assert_eq!(
            server_text("Authorised use only.\r\n\tLine two\nLine three\r\n", L),
            "Authorised use only.\\r\\n\tLine two\\nLine three\\r\\n"
        );
        // Nothing to do: borrowed, no allocation.
        assert!(matches!(
            server_text("No such file", L),
            Cow::Borrowed("No such file")
        ));
        assert!(matches!(server_text("", L), Cow::Borrowed("")));
    }

    // spec: none
    // Not in RFC 4251 (these are Unicode format characters, not control
    // characters): the separators U+2028/U+2029 break a log line and the
    // bidirectional controls reorder what a reader sees (the "Trojan
    // Source" technique, CVE-2021-42574), so they are escaped as well.
    #[test]
    fn line_separators_and_bidi_controls_are_escaped() {
        assert_eq!(
            server_text("a\u{2028}b\u{2029}c", L),
            "a\\u{2028}b\\u{2029}c"
        );
        assert_eq!(
            server_text("user \u{202e}nimda\u{202c} ok \u{2066}x\u{2069}", L),
            "user \\u{202e}nimda\\u{202c} ok \\u{2066}x\\u{2069}"
        );
        assert_eq!(
            server_text("\u{200e}\u{200f}\u{61c}", L),
            "\\u{200e}\\u{200f}\\u{061c}"
        );
    }

    // spec: RFC4251:9.2:1
    // RFC 4251, 9.2: control characters are replaced "to avoid attacks by
    // sending terminal control characters". Text of the server that is not
    // valid UTF-8 is not rejected and no raw byte gets through: invalid
    // sequences become
    // U+FFFD, and a C1 control sent as a bare byte (0x9B is CSI in an 8-bit
    // terminal) is invalid UTF-8 and so never reaches the output.
    #[test]
    fn invalid_utf8_is_replaced_not_passed_through() {
        assert_eq!(
            server_bytes(b"ok \xff\xfe \x9b2J \xc3", L),
            "ok \u{fffd}\u{fffd} \u{fffd}2J \u{fffd}"
        );
        assert_eq!(server_bytes(b"plain\x1b[0m\n", L), "plain\\x1b[0m\\n");
        assert_eq!(server_bytes("grüße".as_bytes(), L), "grüße");
    }

    // spec: RFC4256:3.3:10 RFC4256:3.3:11
    // RFC 4256, 3.3: "the client MAY truncate these fields to the length it
    // can display. If the client does truncate any fields, there MUST be an
    // obvious indication that such truncation has occurred." The limits are
    // ours (`MAX_SERVER_TEXT` 1024 bytes, `MAX_SERVER_LONG_TEXT` 8 KiB); no
    // RFC states one.
    #[test]
    fn text_at_the_limit_is_whole_and_longer_text_says_it_was_cut() {
        assert_eq!(MAX_SERVER_TEXT, 1024);
        assert_eq!(MAX_SERVER_LONG_TEXT, 8192);
        let at = "a".repeat(L);
        assert!(matches!(server_text(&at, L), Cow::Borrowed(_)));
        let over = "a".repeat(L + 1);
        assert_eq!(
            server_text(&over, L),
            format!("{at}... [truncated after 1024 bytes]")
        );
        // The cut never splits a character: "é" is two bytes, so 1024 bytes
        // of limit after one ASCII byte hold 511 of them.
        let s = format!("x{}", "é".repeat(600));
        let out = server_text(&s, L);
        assert_eq!(
            out,
            format!("x{}... [truncated after 1023 bytes]", "é".repeat(511))
        );
        // Escapes are applied to the part that is shown; the limit counts
        // the server's bytes, so the output is at most 4 bytes per input
        // byte plus the marker.
        let ctl = "\x1b".repeat(L + 10);
        let out = server_text(&ctl, L);
        assert!(out.starts_with(&"\\x1b".repeat(L)));
        assert_eq!(out.len(), 4 * L + "... [truncated after 1024 bytes]".len());
        // Bytes: at the limit whole, above it cut with the size received.
        assert_eq!(server_bytes(at.as_bytes(), L), at);
        let big = vec![b'b'; 1 << 20];
        assert_eq!(
            server_bytes(&big, L),
            format!("{}... [truncated after 1024 bytes]", "b".repeat(L))
        );
        assert_eq!(
            server_bytes(over.as_bytes(), L),
            format!("{at}... [truncated after 1024 bytes]")
        );
        // A limit of 0 shows nothing but still reports.
        assert_eq!(server_text("abc", 0), "... [truncated after 0 bytes]");
        // A multi-byte character that straddles the limit of the decoded
        // prefix is dropped whole.
        let mut bytes = vec![b'c'; L - 1];
        bytes.extend_from_slice("éééé".as_bytes());
        assert_eq!(
            server_bytes(&bytes, L),
            format!("{}... [truncated after 1023 bytes]", "c".repeat(L - 1))
        );
    }
}
