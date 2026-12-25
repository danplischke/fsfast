//! Reading frames.

use bytes::{Buf, Bytes, BytesMut};

use super::settings::ENTRY_LEN;
use super::{
    ErrorCode, Fault, Frame, FrameError, HEADER_LEN, MaxFrameSize, Scope, Settings, StreamId, flag,
    kind,
};

/// Octets of the priority fields of a `HEADERS` frame, and of a `PRIORITY`.
const PRIORITY_LEN: usize = 5;

/// The fixed header of a frame, the reserved bit dropped.
#[derive(Clone, Copy)]
struct Header {
    len: usize,
    kind: u8,
    flags: u8,
    stream: Option<StreamId>,
}

impl Header {
    fn read(octets: &[u8; HEADER_LEN]) -> Header {
        let [a, b, c, kind, flags, s0, s1, s2, s3] = *octets;
        Header {
            len: u32::from_be_bytes([0, a, b, c]) as usize,
            kind,
            flags,
            stream: StreamId::from_wire(u32::from_be_bytes([s0, s1, s2, s3])),
        }
    }

    fn has(self, bit: u8) -> bool {
        self.flags & bit != 0
    }

    /// The stream of a type that needs one.
    fn on_stream(self) -> Result<StreamId, FrameError> {
        self.stream
            .ok_or_else(|| connection(ErrorCode::PROTOCOL_ERROR, Fault::Stream))
    }
}

fn connection(code: ErrorCode, fault: Fault) -> FrameError {
    FrameError {
        scope: Scope::Connection,
        code,
        fault,
    }
}

fn wrong_length() -> FrameError {
    connection(ErrorCode::FRAME_SIZE_ERROR, Fault::Length)
}

/// The 32 bits at the start of `payload`.
fn word(payload: &mut Bytes) -> Result<u32, FrameError> {
    if payload.len() < 4 {
        return Err(wrong_length());
    }
    Ok(payload.get_u32())
}

/// Cut the pad length and the padding off `payload`. `fixed` octets of other
/// fields stand between the two, and must be there.
fn unpad(header: Header, payload: &mut Bytes, fixed: usize) -> Result<(), FrameError> {
    let padded = header.has(flag::PADDED);
    if payload.len() < usize::from(padded) + fixed {
        return Err(wrong_length());
    }
    if padded {
        let pad = usize::from(payload.get_u8());
        let data = payload
            .len()
            .checked_sub(pad)
            .filter(|rest| *rest >= fixed)
            .ok_or_else(|| connection(ErrorCode::PROTOCOL_ERROR, Fault::Padding))?;
        payload.truncate(data);
    }
    Ok(())
}

/// What can be refused from the header alone, before the payload arrives.
fn check(header: Header, max: MaxFrameSize) -> Result<(), FrameError> {
    if header.len > max.get() as usize {
        return Err(connection(ErrorCode::FRAME_SIZE_ERROR, Fault::TooLarge));
    }
    let needs_connection = || match header.stream {
        None => Ok(()),
        Some(_) => Err(connection(ErrorCode::PROTOCOL_ERROR, Fault::Stream)),
    };
    let length = |ok: bool| if ok { Ok(()) } else { Err(wrong_length()) };
    match header.kind {
        kind::DATA | kind::HEADERS | kind::CONTINUATION => header.on_stream().map(drop),
        // A wrong length is a stream error, found once the frame is consumed.
        kind::PRIORITY => header.on_stream().map(drop),
        kind::RST_STREAM => {
            header.on_stream()?;
            length(header.len == 4)
        }
        kind::SETTINGS => {
            needs_connection()?;
            length(if header.has(flag::ACK) {
                header.len == 0
            } else {
                header.len.is_multiple_of(ENTRY_LEN)
            })
        }
        kind::PUSH_PROMISE => Err(connection(ErrorCode::PROTOCOL_ERROR, Fault::PushPromise)),
        kind::PING => {
            needs_connection()?;
            length(header.len == 8)
        }
        kind::GOAWAY => {
            needs_connection()?;
            length(header.len >= 8)
        }
        kind::WINDOW_UPDATE => length(header.len == 4),
        _ => Ok(()),
    }
}

/// The frame of a header that [`check`] passed.
fn frame(header: Header, mut payload: Bytes) -> Result<Frame, FrameError> {
    Ok(match header.kind {
        kind::DATA => {
            let stream = header.on_stream()?;
            // At most 2^24-1.
            let flow_len = header.len as u32;
            unpad(header, &mut payload, 0)?;
            Frame::Data {
                stream,
                end_stream: header.has(flag::END_STREAM),
                data: payload,
                flow_len,
            }
        }
        kind::HEADERS => {
            let stream = header.on_stream()?;
            let priority = header.has(flag::PRIORITY);
            unpad(
                header,
                &mut payload,
                if priority { PRIORITY_LEN } else { 0 },
            )?;
            if priority {
                payload.advance(PRIORITY_LEN);
            }
            Frame::Headers {
                stream,
                end_stream: header.has(flag::END_STREAM),
                end_headers: header.has(flag::END_HEADERS),
                fragment: payload,
            }
        }
        kind::PRIORITY => {
            let stream = header.on_stream()?;
            if header.len != PRIORITY_LEN {
                return Err(FrameError {
                    scope: Scope::Stream(stream),
                    code: ErrorCode::FRAME_SIZE_ERROR,
                    fault: Fault::Length,
                });
            }
            Frame::Priority { stream }
        }
        kind::RST_STREAM => Frame::RstStream {
            stream: header.on_stream()?,
            code: ErrorCode(word(&mut payload)?),
        },
        kind::SETTINGS if header.has(flag::ACK) => Frame::SettingsAck,
        kind::SETTINGS => {
            let mut settings = Settings::default();
            while payload.len() >= ENTRY_LEN {
                let id = payload.get_u16();
                settings.apply(id, payload.get_u32())?;
            }
            Frame::Settings(settings)
        }
        kind::PING => Frame::Ping {
            ack: header.has(flag::ACK),
            payload: payload.as_ref().try_into().map_err(|_| wrong_length())?,
        },
        kind::GOAWAY => Frame::GoAway {
            last_stream: StreamId::from_wire(word(&mut payload)?),
            code: ErrorCode(word(&mut payload)?),
            debug: payload,
        },
        kind::WINDOW_UPDATE => {
            let increment = word(&mut payload)? & super::MAX_WINDOW;
            if increment == 0 {
                return Err(FrameError {
                    scope: header.stream.map_or(Scope::Connection, Scope::Stream),
                    code: ErrorCode::PROTOCOL_ERROR,
                    fault: Fault::ZeroIncrement,
                });
            }
            Frame::WindowUpdate {
                stream: header.stream,
                increment,
            }
        }
        kind::CONTINUATION => Frame::Continuation {
            stream: header.on_stream()?,
            end_headers: header.has(flag::END_HEADERS),
            fragment: payload,
        },
        other => Frame::Unknown {
            kind: other,
            stream: header.stream,
        },
    })
}

/// Takes the server's frames out of the read buffer.
///
/// It keeps no octets of its own and reserves nothing: the caller's buffer
/// holds at most one incomplete frame, of no more than
/// [`HEADER_LEN`] and the advertised size.
#[derive(Debug, Default)]
pub struct FrameDecoder {
    max: MaxFrameSize,
    failed: Option<FrameError>,
}

impl FrameDecoder {
    /// A decoder that takes payloads of up to 16,384 octets.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Take payloads of up to `max` octets: the value of our
    /// `SETTINGS_MAX_FRAME_SIZE`, once the server has acknowledged it.
    pub fn set_max_frame_size(&mut self, max: MaxFrameSize) {
        self.max = max;
    }

    /// Take the next frame out of `buf`, which holds what arrived and is not
    /// taken yet; `None` until a frame is complete. Between calls the caller
    /// only appends to it.
    ///
    /// A frame that cannot be taken is refused as soon as its header is read
    /// where the header says enough. After an error of
    /// [`Scope::Connection`] every call returns it again.
    pub fn decode(&mut self, buf: &mut BytesMut) -> Result<Option<Frame>, FrameError> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        let result = self.next(buf);
        if let Err(error) = result
            && error.scope == Scope::Connection
        {
            self.failed = Some(error);
        }
        result
    }

    fn next(&self, buf: &mut BytesMut) -> Result<Option<Frame>, FrameError> {
        let Some(octets) = buf.first_chunk::<HEADER_LEN>() else {
            return Ok(None);
        };
        let header = Header::read(octets);
        check(header, self.max)?;
        // `check` bounds the length by 2^24-1.
        if buf.len() < HEADER_LEN + header.len {
            return Ok(None);
        }
        buf.advance(HEADER_LEN);
        frame(header, buf.split_to(header.len).freeze()).map(Some)
    }
}
