//! The frames of HTTP/2 (RFC 9113, sections 4, 6 and 7): octets in, octets
//! out, no I/O and no connection state.
//!
//! * [`FrameDecoder`] takes one [`Frame`] after another out of the read
//!   buffer. Payloads are slices of that buffer, never copies.
//! * [`data_header`] and the `write_*` functions write what a client sends.
//!   A client sends no `PRIORITY`, no `PUSH_PROMISE` and no padding, so
//!   there is nothing to write them with.
//! * A [`FrameError`] says whether it ends a stream or the connection, and
//!   which [`ErrorCode`] goes on the wire.
//!
//! What depends on the state of a stream or of the connection (stream
//! states, flow control, that `CONTINUATION` follows its `HEADERS` with
//! nothing between, the limits on frames that do no work) is for the state
//! machine that reads the frames.
//!
//! This is the client's side only: a `PUSH_PROMISE` is refused from its
//! header (we disable push), and so is a `SETTINGS_ENABLE_PUSH` other than 0.

mod code;
mod decode;
mod encode;
mod settings;

use std::fmt;
use std::num::NonZeroU32;

use bytes::Bytes;

pub use code::ErrorCode;
pub use decode::FrameDecoder;
pub use encode::{
    EncodeError, data_header, write_field_block, write_goaway, write_ping, write_rst_stream,
    write_settings, write_settings_ack, write_window_update,
};
pub use settings::Settings;

/// Octets of the header of every frame.
pub const HEADER_LEN: usize = 9;

/// The largest flow-control window and `WINDOW_UPDATE` increment: 2^31-1.
pub const MAX_WINDOW: u32 = (1 << 31) - 1;

/// The type octets of RFC 9113, section 6.
pub(super) mod kind {
    pub const DATA: u8 = 0;
    pub const HEADERS: u8 = 1;
    pub const PRIORITY: u8 = 2;
    pub const RST_STREAM: u8 = 3;
    pub const SETTINGS: u8 = 4;
    pub const PUSH_PROMISE: u8 = 5;
    pub const PING: u8 = 6;
    pub const GOAWAY: u8 = 7;
    pub const WINDOW_UPDATE: u8 = 8;
    pub const CONTINUATION: u8 = 9;
}

/// The flag bits. Which of them a type defines is in RFC 9113, section 6.
pub(super) mod flag {
    pub const END_STREAM: u8 = 0x01;
    pub const ACK: u8 = 0x01;
    pub const END_HEADERS: u8 = 0x04;
    pub const PADDED: u8 = 0x08;
    pub const PRIORITY: u8 = 0x20;
}

/// The identifier of a stream: 1 to 2^31-1. Zero, which stands for the
/// connection, is not one; where a frame may name either, the type is
/// `Option<StreamId>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StreamId(NonZeroU32);

impl StreamId {
    /// The identifier `id`, or `None` if it is 0 or needs more than 31 bits.
    #[must_use]
    pub fn new(id: u32) -> Option<Self> {
        NonZeroU32::new(id)
            .filter(|id| id.get() <= MAX_WINDOW)
            .map(StreamId)
    }

    /// The identifier in 31 bits of the wire; the reserved bit is ignored.
    pub(super) fn from_wire(word: u32) -> Option<Self> {
        StreamId::new(word & MAX_WINDOW)
    }

    /// The number.
    #[must_use]
    pub fn get(self) -> u32 {
        self.0.get()
    }
}

/// A `SETTINGS_MAX_FRAME_SIZE`: the longest payload a receiver takes, 2^14
/// to 2^24-1 octets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct MaxFrameSize(u32);

impl MaxFrameSize {
    /// The initial value, and the smallest: 16,384.
    pub const MIN: MaxFrameSize = MaxFrameSize(1 << 14);
    /// The largest: 16,777,215.
    pub const MAX: MaxFrameSize = MaxFrameSize((1 << 24) - 1);

    /// The size `octets`, or `None` outside [`Self::MIN`] to [`Self::MAX`].
    #[must_use]
    pub fn new(octets: u32) -> Option<Self> {
        (Self::MIN.0..=Self::MAX.0)
            .contains(&octets)
            .then_some(MaxFrameSize(octets))
    }

    /// The number of octets.
    #[must_use]
    pub fn get(self) -> u32 {
        self.0
    }
}

impl Default for MaxFrameSize {
    fn default() -> Self {
        Self::MIN
    }
}

/// One frame as received. Padding, priority fields, reserved bits and flags a
/// type does not define are gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// Content of a response.
    Data {
        /// The stream.
        stream: StreamId,
        /// Whether the server sends nothing more on the stream.
        end_stream: bool,
        /// The content, a slice of the read buffer.
        data: Bytes,
        /// What the frame counts against flow control: the whole payload,
        /// padding and its length octet included.
        flow_len: u32,
    },
    /// The first part of a field block.
    Headers {
        /// The stream.
        stream: StreamId,
        /// Whether the server sends nothing more on the stream once the block
        /// is complete.
        end_stream: bool,
        /// Whether this is the whole block.
        end_headers: bool,
        /// Octets of the block, a slice of the read buffer.
        fragment: Bytes,
    },
    /// A deprecated priority signal; nothing follows from it.
    Priority {
        /// The stream.
        stream: StreamId,
    },
    /// The server ends a stream.
    RstStream {
        /// The stream.
        stream: StreamId,
        /// Why.
        code: ErrorCode,
    },
    /// The server's settings, to be applied and acknowledged.
    Settings(Settings),
    /// The server acknowledges our settings.
    SettingsAck,
    /// A ping, or the answer to ours.
    Ping {
        /// Whether it answers a ping.
        ack: bool,
        /// The octets to send back.
        payload: [u8; 8],
    },
    /// The server closes the connection.
    GoAway {
        /// The last of our streams it may act on; `None` for none.
        last_stream: Option<StreamId>,
        /// Why.
        code: ErrorCode,
        /// Octets for a person; they mean nothing to the protocol.
        debug: Bytes,
    },
    /// More room in a flow-control window.
    WindowUpdate {
        /// The stream, or `None` for the connection.
        stream: Option<StreamId>,
        /// Octets, 1 to 2^31-1.
        increment: u32,
    },
    /// The next part of a field block.
    Continuation {
        /// The stream.
        stream: StreamId,
        /// Whether the block is now complete.
        end_headers: bool,
        /// Octets of the block, a slice of the read buffer.
        fragment: Bytes,
    },
    /// A frame of a type RFC 9113 does not define. Its payload is dropped; it
    /// is returned so that it can be counted, and refused inside a field
    /// block.
    Unknown {
        /// The type octet.
        kind: u8,
        /// The stream, or `None` for stream 0.
        stream: Option<StreamId>,
    },
}

/// What an error ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The connection: send `GOAWAY` and close.
    Connection,
    /// One stream: send `RST_STREAM`. The frame is consumed and decoding goes
    /// on. Inside a field block, where no other frame may stand, the state
    /// machine makes it a connection error instead.
    Stream(StreamId),
}

/// What was wrong with a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// A payload longer than the size we advertised.
    TooLarge,
    /// A length its type does not allow.
    Length,
    /// Stream 0 where the type needs a stream, or a stream where it needs 0.
    Stream,
    /// Padding that does not fit in the payload.
    Padding,
    /// A `PUSH_PROMISE`, though we disable push.
    PushPromise,
    /// A setting with a value out of its range.
    SettingValue,
    /// A `WINDOW_UPDATE` of zero.
    ZeroIncrement,
}

/// A frame that breaks the protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameError {
    /// What the error ends.
    pub scope: Scope,
    /// The code for the `GOAWAY` or `RST_STREAM`.
    pub code: ErrorCode,
    /// What was wrong.
    pub fault: Fault,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let fault = match self.fault {
            Fault::TooLarge => "frame larger than the advertised size",
            Fault::Length => "frame length not allowed for its type",
            Fault::Stream => "frame on a stream its type does not allow",
            Fault::Padding => "padding does not fit in the frame",
            Fault::PushPromise => "PUSH_PROMISE with push disabled",
            Fault::SettingValue => "setting value out of range",
            Fault::ZeroIncrement => "WINDOW_UPDATE of zero",
        };
        match self.scope {
            Scope::Connection => write!(f, "connection error {}: {fault}", self.code),
            Scope::Stream(id) => {
                write!(f, "error {} on stream {}: {fault}", self.code, id.get())
            }
        }
    }
}

impl std::error::Error for FrameError {}
