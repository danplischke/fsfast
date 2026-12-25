//! The response body: by length, chunked or up to the close.

use bytes::{Buf, Bytes, BytesMut};

use super::fields::{field_line, trim_ows};
use super::limits::{
    MAX_CHUNK_EXTENSIONS, MAX_CHUNK_PADDING, MAX_CHUNK_SIZE_DIGITS, MAX_TRAILER_LINES, MAX_TRAILERS,
};
use super::{BodyKind, DecodeError, Limit};
use crate::validate::is_field_value;

/// What [`BodyDecoder::decode`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum Decoded {
    /// Content, a slice of the read buffer.
    Data(Bytes),
    /// More octets are needed.
    More,
    /// The body is complete; what is left in the buffer is not part of it.
    End,
}

#[derive(Debug, Clone, Copy)]
enum State {
    /// Octets still to come, not zero.
    Length(u64),
    UntilClose,
    /// The digits of a chunk size.
    Size {
        size: u64,
        digits: u8,
    },
    /// After the digits, up to the CR; `in_extension` once past the ";".
    Extension {
        size: u64,
        in_extension: bool,
    },
    SizeLf {
        size: u64,
    },
    /// Octets of the chunk still to come, not zero.
    Data(u64),
    DataCr,
    DataLf,
    Trailers,
    End,
    Failed(DecodeError),
}

/// Takes the body of one response out of the read buffer.
#[derive(Debug)]
pub struct BodyDecoder {
    state: State,
    /// Octets of chunk extensions so far.
    extensions: usize,
    /// Octets of padding on the size line that is being read.
    padding: usize,
    /// The connection ended, cleanly or not.
    ended: Option<bool>,
    /// Octets of complete trailer lines, and their number.
    trailers: usize,
    trailer_lines: usize,
    /// Octets of the incomplete trailer line already searched for its end.
    scanned: usize,
    /// Octets that were searched for a trailer line end, all calls together.
    #[cfg(test)]
    searched: usize,
}

impl BodyDecoder {
    /// The decoder for a body delimited as `kind` says.
    #[must_use]
    pub fn new(kind: BodyKind) -> Self {
        let state = match kind {
            BodyKind::Empty | BodyKind::Tunnel | BodyKind::Length(0) => State::End,
            BodyKind::Length(n) => State::Length(n),
            BodyKind::Chunked => State::Size { size: 0, digits: 0 },
            BodyKind::UntilClose => State::UntilClose,
        };
        BodyDecoder {
            state,
            extensions: 0,
            padding: 0,
            ended: None,
            trailers: 0,
            trailer_lines: 0,
            scanned: 0,
            #[cfg(test)]
            searched: 0,
        }
    }

    /// Whether the body is complete.
    #[must_use]
    pub fn is_end(&self) -> bool {
        matches!(self.state, State::End)
    }

    /// Take the next content out of `buf`, which holds what arrived and is
    /// not taken yet. Between calls the caller only appends to it.
    ///
    /// After [`BodyDecoder::eof`] this is never [`Decoded::More`]: once the
    /// content in `buf` is taken it is the end, or
    /// [`DecodeError::Incomplete`].
    pub fn decode(&mut self, buf: &mut BytesMut) -> Result<Decoded, DecodeError> {
        let result = match (self.step(buf), self.ended) {
            (Ok(Decoded::More), Some(clean)) => {
                // Only an until-close body is completed by the close.
                if clean && matches!(self.state, State::UntilClose) {
                    self.state = State::End;
                    Ok(Decoded::End)
                } else {
                    Err(DecodeError::Incomplete)
                }
            }
            (result, _) => result,
        };
        result.inspect_err(|e| self.state = State::Failed(*e))
    }

    /// Note that the connection ended: `clean` for a FIN over plain TCP and
    /// for `close_notify` over TLS, not for a reset or a TLS end without it
    /// (RFC 9112, 9.8). Nothing is decided here, so that no octet still in
    /// the buffer is lost: [`BodyDecoder::decode`] says what became of the
    /// body once it has given out what is there.
    pub fn eof(&mut self, clean: bool) {
        self.ended.get_or_insert(clean);
    }

    fn step(&mut self, buf: &mut BytesMut) -> Result<Decoded, DecodeError> {
        loop {
            match self.state {
                State::End => return Ok(Decoded::End),
                State::Failed(e) => return Err(e),
                State::Trailers => return self.trailer_section(buf),
                State::UntilClose if buf.is_empty() => return Ok(Decoded::More),
                State::UntilClose => return Ok(Decoded::Data(buf.split().freeze())),
                State::Length(left) => return Ok(self.data(buf, left, State::Length, State::End)),
                State::Data(left) => return Ok(self.data(buf, left, State::Data, State::DataCr)),
                framing => {
                    let Some(&b) = buf.first() else {
                        return Ok(Decoded::More);
                    };
                    buf.advance(1);
                    self.state = self.framing(framing, b)?;
                }
            }
        }
    }

    /// Up to `left` octets of `buf`, and the state after them.
    fn data(
        &mut self,
        buf: &mut BytesMut,
        left: u64,
        during: fn(u64) -> State,
        after: State,
    ) -> Decoded {
        if buf.is_empty() {
            return Decoded::More;
        }
        let n = usize::try_from(left).map_or(buf.len(), |left| left.min(buf.len()));
        let left = left.saturating_sub(n as u64);
        self.state = if left == 0 { after } else { during(left) };
        Decoded::Data(buf.split_to(n).freeze())
    }

    /// One octet of the lines around the chunk data (RFC 9112, 7.1). They
    /// end in CRLF; a bare LF does not end them.
    fn framing(&mut self, state: State, b: u8) -> Result<State, DecodeError> {
        Ok(match state {
            State::Size { size, digits } => match char::from(b).to_digit(16) {
                Some(digit) => {
                    if digits == MAX_CHUNK_SIZE_DIGITS {
                        return Err(DecodeError::Limit(Limit::ChunkSizeDigits));
                    }
                    let size = size
                        .checked_mul(16)
                        .and_then(|s| s.checked_add(u64::from(digit)))
                        .ok_or(DecodeError::ChunkSize)?;
                    State::Size {
                        size,
                        digits: digits + 1,
                    }
                }
                None if digits == 0 => return Err(DecodeError::ChunkSize),
                None => self.after_size(size, false, b)?,
            },
            State::Extension { size, in_extension } => self.after_size(size, in_extension, b)?,
            State::SizeLf { size } if b == b'\n' => match size {
                0 => State::Trailers,
                n => State::Data(n),
            },
            State::DataCr if b == b'\r' => State::DataLf,
            State::DataLf if b == b'\n' => State::Size { size: 0, digits: 0 },
            _ => return Err(DecodeError::ChunkFraming),
        })
    }

    /// What follows the digits of a chunk size. Extensions are not looked
    /// into (RFC 9112, 7.1.1): as today's client, any octet but LF is taken
    /// in them, and CR ends the line. Before the ";" only SP and HTAB stand.
    fn after_size(&mut self, size: u64, in_extension: bool, b: u8) -> Result<State, DecodeError> {
        match b {
            b'\r' => {
                self.padding = 0;
                return Ok(State::SizeLf { size });
            }
            b'\n' => return Err(DecodeError::ChunkFraming),
            _ if in_extension => {
                if self.extensions == MAX_CHUNK_EXTENSIONS {
                    return Err(DecodeError::Limit(Limit::ChunkExtensions));
                }
                self.extensions += 1;
            }
            b';' => {}
            b' ' | b'\t' => {
                if self.padding == MAX_CHUNK_PADDING {
                    return Err(DecodeError::Limit(Limit::ChunkPadding));
                }
                self.padding += 1;
            }
            _ => return Err(DecodeError::ChunkSize),
        }
        Ok(State::Extension {
            size,
            in_extension: in_extension || b == b';',
        })
    }

    /// The trailer fields are checked line by line and dropped.
    fn trailer_section(&mut self, buf: &mut BytesMut) -> Result<Decoded, DecodeError> {
        loop {
            let unscanned = buf.get(self.scanned..).unwrap_or_default();
            let found = unscanned.iter().position(|b| *b == b'\n');
            #[cfg(test)]
            {
                self.searched += found.map_or(unscanned.len(), |lf| lf + 1);
            }
            let Some(lf) = found else {
                self.scanned = buf.len();
                if self.trailers + buf.len() > MAX_TRAILERS {
                    return Err(DecodeError::Limit(Limit::TrailerSize));
                }
                return Ok(Decoded::More);
            };
            let end = self.scanned + lf + 1;
            self.scanned = 0;
            self.trailers += end;
            if self.trailers > MAX_TRAILERS {
                return Err(DecodeError::Limit(Limit::TrailerSize));
            }
            let line = buf.split_to(end);
            let Some(line) = line.strip_suffix(b"\r\n") else {
                return Err(DecodeError::ChunkFraming);
            };
            if line.contains(&b'\r') {
                return Err(DecodeError::BareCr);
            }
            match line {
                [] => {
                    self.state = State::End;
                    return Ok(Decoded::End);
                }
                [b' ' | b'\t', ..] if self.trailer_lines == 0 => {
                    return Err(DecodeError::LeadingWhitespace);
                }
                [b' ' | b'\t', ..] => {
                    if !is_field_value(trim_ows(line)) {
                        return Err(DecodeError::FieldValue);
                    }
                }
                _ => {
                    if self.trailer_lines == MAX_TRAILER_LINES {
                        return Err(DecodeError::Limit(Limit::TrailerLines));
                    }
                    self.trailer_lines += 1;
                    field_line(line)?;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // plan: C8
    // spec: none
    // A trailer section that arrives octet by octet is searched for line
    // ends once.
    #[test]
    fn every_octet_of_a_trailer_section_is_searched_once() {
        let trailers = format!("x: {}\r\ny: 1\r\n\r\n", "v".repeat(5000));
        let mut decoder = BodyDecoder::new(BodyKind::Chunked);
        let mut buf = BytesMut::from(&b"0\r\n"[..]);
        for octet in trailers.bytes() {
            assert_eq!(decoder.decode(&mut buf), Ok(Decoded::More));
            buf.extend_from_slice(&[octet]);
        }
        assert_eq!(decoder.decode(&mut buf), Ok(Decoded::End));
        assert_eq!(decoder.searched, trailers.len());
    }
}
