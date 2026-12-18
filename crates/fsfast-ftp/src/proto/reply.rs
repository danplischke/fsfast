//! Replies: a three-digit code and text, on one line or several
//! (RFC 959, 4.2; RFC 1123, 4.1.2.11).

use bytes::{Buf, BytesMut};
use fsfast_core::{Error, Result};

/// Longest line accepted. ftplib stops at 8 KiB; an `MLST` line carries a
/// path and may be longer.
const MAX_LINE: usize = 64 * 1024;

/// Lines kept of a multi-line reply. RFC 1123, 4.1.2.11 asks a client to
/// recover when its limit is exceeded: further lines are dropped and the
/// reply still ends where it ends.
const MAX_LINES: usize = 64;

/// One complete reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    code: u16,
    /// Text of each line, without line end; the code and the character
    /// after it are removed from the first and the last line.
    lines: Vec<Vec<u8>>,
}

impl Reply {
    /// The three-digit code.
    pub fn code(&self) -> u16 {
        self.code
    }

    /// The first digit, which alone drives the protocol (RFC 1123,
    /// 4.1.2.11).
    pub fn class(&self) -> u16 {
        self.code / 100
    }

    /// Text of the first line.
    pub fn text(&self) -> &[u8] {
        self.lines.first().map_or(&[], Vec::as_slice)
    }

    /// The lines between the first and the last; empty for a one-line reply.
    pub fn inner_lines(&self) -> &[Vec<u8>] {
        match self.lines.as_slice() {
            [_, inner @ .., _] => inner,
            _ => &[],
        }
    }
}

/// `421 Too many connections`, for messages.
impl std::fmt::Display for Reply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.code, String::from_utf8_lossy(self.text()))
    }
}

/// Cuts replies out of the bytes of a control connection, however they were
/// split on the way.
#[derive(Debug, Default)]
pub struct ReplyDecoder {
    /// Bytes at the start of the buffer known to hold no line end.
    scanned: usize,
    /// The reply being read, after its `ddd-` line.
    partial: Option<Reply>,
}

impl ReplyDecoder {
    /// Take the next complete reply off the front of `buf`; `None` when more
    /// bytes are needed. An error means the peer does not speak FTP: the
    /// connection cannot be used further.
    pub fn next(&mut self, buf: &mut BytesMut) -> Result<Option<Reply>> {
        while let Some(line) = self.next_line(buf)? {
            if let Some(reply) = self.push_line(&line)? {
                return Ok(Some(reply));
            }
        }
        Ok(None)
    }

    fn next_line(&mut self, buf: &mut BytesMut) -> Result<Option<BytesMut>> {
        let found = buf.iter().skip(self.scanned).position(|b| *b == b'\n');
        let length = found.map_or(buf.len(), |at| self.scanned + at);
        if length > MAX_LINE {
            return Err(Error::protocol(format!(
                "a reply line is longer than {MAX_LINE} bytes"
            )));
        }
        if found.is_none() {
            self.scanned = buf.len();
            return Ok(None);
        }
        self.scanned = 0;
        let mut line = buf.split_to(length);
        buf.advance(1);
        if line.last() == Some(&b'\r') {
            line.truncate(length - 1);
        }
        Ok(Some(line))
    }

    fn push_line(&mut self, line: &[u8]) -> Result<Option<Reply>> {
        let head = split_code(line);
        let Some(mut reply) = self.partial.take() else {
            let Some((code, separator, text)) = head else {
                return Err(Error::protocol(format!(
                    "not an FTP reply: {:?}",
                    String::from_utf8_lossy(line.get(..80).unwrap_or(line))
                )));
            };
            let reply = Reply {
                code,
                lines: vec![text.to_vec()],
            };
            if separator == Some(b'-') {
                self.partial = Some(reply);
                return Ok(None);
            }
            return Ok(Some(reply));
        };
        // Only the same code followed by a space (or by nothing) ends the
        // reply; every other line is text, whatever digits it starts with.
        let last = head.filter(|(code, sep, _)| *code == reply.code && *sep != Some(b'-'));
        if let Some((_, _, text)) = last {
            reply.lines.push(text.to_vec());
            return Ok(Some(reply));
        }
        if reply.lines.len() < MAX_LINES {
            reply.lines.push(line.to_vec());
        }
        self.partial = Some(reply);
        Ok(None)
    }
}

/// Code, separator and text of a line that starts like a reply.
fn split_code(line: &[u8]) -> Option<(u16, Option<u8>, &[u8])> {
    let (digits, rest) = line.split_at_checked(3)?;
    if !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let code: u16 = std::str::from_utf8(digits).ok()?.parse().ok()?;
    let separator = rest.first().copied();
    let well_formed = (100..600).contains(&code) && matches!(separator, None | Some(b' ' | b'-'));
    well_formed.then(|| (code, separator, rest.get(1..).unwrap_or_default()))
}
