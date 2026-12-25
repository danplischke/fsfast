//! Writing the frames a client sends. No flag a type does not define, no
//! reserved bit and no padding can be written.

use std::fmt;

use bytes::{BufMut, BytesMut};

use super::settings::ENTRY_LEN;
use super::{ErrorCode, HEADER_LEN, MAX_WINDOW, MaxFrameSize, Settings, StreamId, flag, kind};

/// Why a frame was not written. Nothing was appended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodeError {
    /// A payload longer than the receiver's `SETTINGS_MAX_FRAME_SIZE`.
    FrameTooLarge,
    /// A `WINDOW_UPDATE` increment of 0 or above 2^31-1.
    Increment,
    /// A `SETTINGS_INITIAL_WINDOW_SIZE` above 2^31-1.
    WindowSize,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            EncodeError::FrameTooLarge => "payload longer than the peer's frame size",
            EncodeError::Increment => "window increment out of range",
            EncodeError::WindowSize => "initial window size above 2^31-1",
        })
    }
}

impl std::error::Error for EncodeError {}

/// The 9 octets of a header. `len` is at most 2^24-1: every caller bounds it.
fn header(len: u32, kind: u8, flags: u8, stream: Option<StreamId>) -> [u8; HEADER_LEN] {
    let [_, a, b, c] = len.to_be_bytes();
    let [s0, s1, s2, s3] = stream.map_or(0, StreamId::get).to_be_bytes();
    [a, b, c, kind, flags, s0, s1, s2, s3]
}

/// The header of a `DATA` frame of `len` octets. The content is not copied:
/// write this and then the `len` octets. `max` is the server's
/// `SETTINGS_MAX_FRAME_SIZE`.
pub fn data_header(
    stream: StreamId,
    len: usize,
    end_stream: bool,
    max: MaxFrameSize,
) -> Result<[u8; HEADER_LEN], EncodeError> {
    let len = u32::try_from(len)
        .ok()
        .filter(|len| *len <= max.get())
        .ok_or(EncodeError::FrameTooLarge)?;
    let flags = if end_stream { flag::END_STREAM } else { 0 };
    Ok(header(len, kind::DATA, flags, Some(stream)))
}

/// Append a field block as one `HEADERS` frame and the `CONTINUATION` frames
/// it needs, none longer than `max`, the server's
/// `SETTINGS_MAX_FRAME_SIZE`. They are appended together: nothing may be
/// written between them.
pub fn write_field_block(
    stream: StreamId,
    block: &[u8],
    end_stream: bool,
    max: MaxFrameSize,
    out: &mut BytesMut,
) {
    let max = max.get() as usize;
    let mut rest = block;
    let mut kind_ = kind::HEADERS;
    let mut flags = if end_stream { flag::END_STREAM } else { 0 };
    out.reserve(block.len() + (block.len() / max + 1) * HEADER_LEN);
    loop {
        let (fragment, tail) = rest.split_at(rest.len().min(max));
        rest = tail;
        if rest.is_empty() {
            flags |= flag::END_HEADERS;
        }
        // At most `max`, so it fits.
        out.put_slice(&header(fragment.len() as u32, kind_, flags, Some(stream)));
        out.put_slice(fragment);
        if rest.is_empty() {
            return;
        }
        kind_ = kind::CONTINUATION;
        flags = 0;
    }
}

/// Append a `RST_STREAM`.
pub fn write_rst_stream(stream: StreamId, code: ErrorCode, out: &mut BytesMut) {
    out.put_slice(&header(4, kind::RST_STREAM, 0, Some(stream)));
    out.put_u32(code.0);
}

/// Append a `SETTINGS` frame with the parameters that are set.
pub fn write_settings(settings: &Settings, out: &mut BytesMut) -> Result<(), EncodeError> {
    if settings.initial_window_size.is_some_and(|w| w > MAX_WINDOW) {
        return Err(EncodeError::WindowSize);
    }
    let len = settings.entries().count() * ENTRY_LEN;
    // At most six parameters.
    out.put_slice(&header(len as u32, kind::SETTINGS, 0, None));
    for (id, value) in settings.entries() {
        out.put_u16(id);
        out.put_u32(value);
    }
    Ok(())
}

/// Append the acknowledgement of the server's `SETTINGS`.
pub fn write_settings_ack(out: &mut BytesMut) {
    out.put_slice(&header(0, kind::SETTINGS, flag::ACK, None));
}

/// Append a `PING`, or with `ack` the answer to one.
pub fn write_ping(ack: bool, payload: [u8; 8], out: &mut BytesMut) {
    let flags = if ack { flag::ACK } else { 0 };
    out.put_slice(&header(8, kind::PING, flags, None));
    out.put_slice(&payload);
}

/// Append a `GOAWAY` without debug data. `last_stream` is the last stream of
/// the server's that we may act on; a client that disables push has none.
pub fn write_goaway(last_stream: Option<StreamId>, code: ErrorCode, out: &mut BytesMut) {
    out.put_slice(&header(8, kind::GOAWAY, 0, None));
    out.put_u32(last_stream.map_or(0, StreamId::get));
    out.put_u32(code.0);
}

/// Append a `WINDOW_UPDATE` for a stream, or with `None` for the connection.
pub fn write_window_update(
    stream: Option<StreamId>,
    increment: u32,
    out: &mut BytesMut,
) -> Result<(), EncodeError> {
    if !(1..=MAX_WINDOW).contains(&increment) {
        return Err(EncodeError::Increment);
    }
    out.put_slice(&header(4, kind::WINDOW_UPDATE, 0, stream));
    out.put_u32(increment);
    Ok(())
}
