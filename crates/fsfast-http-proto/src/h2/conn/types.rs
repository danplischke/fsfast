//! What goes into and comes out of a [`super::Connection`].

use std::fmt;
use std::time::Duration;

use bytes::Bytes;

use crate::h2::frame::{ErrorCode, Fault, StreamId};
use crate::header::HeaderMap;
use crate::hpack::DecodeError;
use crate::{Method, StatusCode};

/// What a server may send, and what we keep (plan, 7.8).
pub mod limits {
    /// Octets of one field block, compressed, over `HEADERS` and its
    /// `CONTINUATION` frames.
    pub const MAX_FIELD_BLOCK: usize = 262_144;
    /// `CONTINUATION` frames of one field block.
    pub const MAX_CONTINUATIONS: u32 = 64;
    /// Interim (1xx) responses of one request.
    pub const MAX_INTERIM: u32 = 1000;
    /// `PING` acknowledgements, and `SETTINGS` acknowledgements, that may be
    /// owed and not yet taken by the caller; each counted alone.
    pub const MAX_UNWRITTEN_ACKS: u32 = 32;
    /// Acknowledgements and `RST_STREAM` frames that may wait to be taken
    /// before [`super::Connection::receive`] stops reading.
    pub const MAX_CONTROL_QUEUE: u32 = 64;
    /// `RST_STREAM` frames sent because of the server's errors, over the life
    /// of the connection.
    pub const MAX_ERROR_RESETS: u32 = 1024;
    /// Frames that do no work, above what the traffic explains.
    pub const ALLOWANCE: u32 = 1024;
    /// What a response that ends gives back to the allowance.
    pub const REFILL_PER_RESPONSE: u32 = 16;
    /// Octets of delivered `DATA` that give one back to the allowance.
    pub const REFILL_DATA_OCTETS: u32 = 16 * 1024;
    /// A `DATA` frame below this, without `END_STREAM`, is small.
    pub const SMALL_DATA: usize = 256;
    /// The sum of (`SMALL_DATA` - length) of unread small frames may reach
    /// the greater of this and half the connection window.
    pub const SMALL_DATA_FLOOR: u64 = 25_600;
    /// A `DATA` payload below this is copied out of the read buffer, so that
    /// it does not keep the buffer alive.
    pub const COPY_BELOW: usize = 4096;
    /// Streams we may have open before the server's `SETTINGS`.
    pub const INITIAL_MAX_STREAMS: u32 = 100;
    /// No new stream has an identifier above this.
    pub const LAST_NEW_STREAM: u32 = (1 << 31) - (1 << 20);
    /// Streams we reset whose late frames are still told apart.
    pub const RESET_MEMORY: usize = 1024;
}

/// The settings of a connection. [`Config::default`] is what the client uses
/// (plan, 7.7).
#[derive(Debug, Clone)]
pub struct Config {
    /// Our `SETTINGS_INITIAL_WINDOW_SIZE`, 65,535 to 2^31-1.
    pub stream_window: u32,
    /// The receive window of the connection, 65,535 to 2^31-1.
    pub connection_window: u32,
    /// Our `SETTINGS_HEADER_TABLE_SIZE`, at least 4,096.
    pub header_table_size: u32,
    /// How long the answer to a [`super::Connection::ping`] may take.
    pub ping_timeout: Duration,
    /// How long the server may take to acknowledge our `SETTINGS`; `None`,
    /// the default, waits for as long as the connection lives.
    pub settings_timeout: Option<Duration>,
    /// The identifier of the first stream: odd. Other than 1 only in tests of
    /// the end of the identifiers.
    pub first_stream_id: u32,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            stream_window: 16 << 20,
            connection_window: 64 << 20,
            header_table_size: crate::hpack::limits::DEFAULT_TABLE_SIZE,
            ping_timeout: Duration::from_secs(10),
            settings_timeout: None,
            first_stream_id: 1,
        }
    }
}

/// The request of a new stream.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// The method; `CONNECT` is not supported.
    pub method: &'a Method,
    /// `http` or `https`.
    pub scheme: &'a str,
    /// Host and optional port, without user information. A `Host` field in
    /// `headers` replaces it.
    pub authority: &'a str,
    /// Path and query: `/...`, or `*` for `OPTIONS`.
    pub path: &'a str,
    /// The fields. Connection-specific ones and `Host` are not sent.
    pub headers: &'a HeaderMap,
    /// Whether the request has no body.
    pub end_stream: bool,
}

/// Why a stream was not opened, or content not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendError {
    /// As many streams are open as the server allows.
    TooManyStreams,
    /// The server sent `GOAWAY`: this connection takes no new stream.
    GoingAway,
    /// The identifiers are used up: a new connection is needed.
    Exhausted,
    /// The connection has failed or was closed.
    Closed,
    /// No stream of this identifier takes content.
    NoSuchStream,
    /// The content does not agree with the request's `content-length`.
    BodyLength,
    /// The request cannot be put on the wire.
    Invalid(&'static str),
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SendError::TooManyStreams => "the server allows no further stream",
            SendError::GoingAway => "the connection is shutting down",
            SendError::Exhausted => "the connection has no stream identifier left",
            SendError::Closed => "the connection is closed",
            SendError::NoSuchStream => "the stream takes no content",
            SendError::BodyLength => "the content does not have the declared length",
            SendError::Invalid(what) => return write!(f, "invalid request: {what}"),
        })
    }
}

impl std::error::Error for SendError {}

/// What the server did wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Violation {
    /// A frame that breaks the layout rules.
    Frame(Fault),
    /// The first frame was not `SETTINGS`: the peer does not speak HTTP/2.
    Preface,
    /// A frame that its stream's state, or the connection's, does not allow.
    State,
    /// Another frame inside a field block.
    FieldBlock,
    /// A field block that HPACK cannot decode.
    Compression(DecodeError),
    /// More than was allowed by a flow-control window.
    FlowControl,
    /// A window above 2^31-1.
    WindowOverflow,
    /// A response that RFC 9113 calls malformed.
    Malformed(&'static str),
    /// A decoded header list of [`crate::hpack::limits::MAX_HEADER_LIST_SIZE`]
    /// octets or more.
    HeaderListSize,
    /// [`limits::MAX_FIELD_BLOCK`] or [`limits::MAX_CONTINUATIONS`]
    FieldBlockSize,
    /// [`limits::MAX_INTERIM`]
    InterimResponses,
    /// [`limits::MAX_UNWRITTEN_ACKS`]
    Acknowledgements,
    /// [`limits::MAX_ERROR_RESETS`]
    ResetFlood,
    /// The allowance of [`limits::ALLOWANCE`] is used up.
    Useless,
    /// Too many unread small `DATA` frames.
    SmallData,
    /// Our `SETTINGS` were not acknowledged in time.
    SettingsTimeout,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use limits::*;
        let text = match self {
            Violation::Frame(fault) => return write!(f, "invalid frame: {fault:?}"),
            Violation::Preface => "the server does not speak HTTP/2",
            Violation::State => "frame not allowed in this state",
            Violation::FieldBlock => "frame inside a field block",
            Violation::Compression(e) => return e.fmt(f),
            Violation::FlowControl => "flow-control window exceeded",
            Violation::WindowOverflow => "flow-control window above 2^31-1",
            Violation::Malformed(what) => return write!(f, "malformed response: {what}"),
            Violation::HeaderListSize => {
                return write!(
                    f,
                    "header list of {} octets or more (limit)",
                    crate::hpack::limits::MAX_HEADER_LIST_SIZE
                );
            }
            Violation::FieldBlockSize => {
                return write!(
                    f,
                    "field block above {MAX_FIELD_BLOCK} octets or \
                     {MAX_CONTINUATIONS} CONTINUATION frames (limit)"
                );
            }
            Violation::InterimResponses => {
                return write!(f, "more than {MAX_INTERIM} interim (1xx) responses (limit)");
            }
            Violation::Acknowledgements => {
                return write!(
                    f,
                    "more than {MAX_UNWRITTEN_ACKS} acknowledgements owed (limit)"
                );
            }
            Violation::ResetFlood => {
                return write!(
                    f,
                    "more than {MAX_ERROR_RESETS} streams reset for errors (limit)"
                );
            }
            Violation::Useless => "too many frames that do no work (limit)",
            Violation::SmallData => "too many small DATA frames unread (limit)",
            Violation::SettingsTimeout => "SETTINGS not acknowledged",
        };
        f.write_str(text)
    }
}

/// Why a whole connection ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionError {
    /// We found the server in error and sent `GOAWAY` with `code`.
    Local {
        /// The code on the wire.
        code: ErrorCode,
        /// What was wrong.
        violation: Violation,
    },
    /// The server sent `GOAWAY`, with this code.
    GoAway(ErrorCode),
    /// The transport ended.
    Closed,
    /// No answer to our `PING` in time.
    PingTimeout,
}

impl fmt::Display for ConnectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConnectionError::Local { code, violation } => {
                write!(f, "HTTP/2 connection error {code}: {violation}")
            }
            ConnectionError::GoAway(code) => write!(f, "the server sent GOAWAY {code}"),
            ConnectionError::Closed => f.write_str("the connection was closed"),
            ConnectionError::PingTimeout => f.write_str("no answer to PING"),
        }
    }
}

impl std::error::Error for ConnectionError {}

/// What ended one stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// The server's `RST_STREAM`, with this code.
    Reset(ErrorCode),
    /// The server's `GOAWAY`, with this code, names an earlier stream as the
    /// last one.
    GoAway(ErrorCode),
    /// We reset the stream with `code`.
    Local {
        /// The code on the wire.
        code: ErrorCode,
        /// What was wrong.
        violation: Violation,
    },
    /// The connection ended.
    Connection(ConnectionError),
}

/// Why a request failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Failure {
    /// What happened.
    pub kind: FailureKind,
    /// Whether the server certainly did not process the request: it refused
    /// the stream, or said it acts on none above an earlier one, and had sent
    /// no response on it (RFC 9113, 8.7).
    pub unprocessed: bool,
}

impl Failure {
    /// Whether the request is sent again at once, whatever its method: an
    /// unprocessed one refused with `REFUSED_STREAM` or cut off by
    /// `GOAWAY(NO_ERROR)` (plan, 7.9 and J4). Everything else is for the
    /// caller's retry rules.
    #[must_use]
    pub fn may_resend(&self) -> bool {
        self.unprocessed
            && matches!(
                self.kind,
                FailureKind::Reset(ErrorCode::REFUSED_STREAM)
                    | FailureKind::GoAway(ErrorCode::NO_ERROR)
            )
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            FailureKind::Reset(code) => write!(f, "the server reset the stream: {code}"),
            FailureKind::GoAway(code) => {
                write!(f, "the server sent GOAWAY {code} before the stream")
            }
            FailureKind::Local { code, violation } => {
                write!(f, "stream reset with {code}: {violation}")
            }
            FailureKind::Connection(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for Failure {}

/// What the server's octets amounted to.
#[derive(Debug)]
pub enum Event {
    /// The head of the final response.
    Response {
        /// The stream.
        stream: StreamId,
        /// The status code.
        status: StatusCode,
        /// The fields.
        headers: HeaderMap,
    },
    /// Content. Give the octets to [`super::Connection::consume`] once the
    /// reader took them.
    Data {
        /// The stream.
        stream: StreamId,
        /// The octets.
        data: Bytes,
    },
    /// The response is complete.
    End {
        /// The stream.
        stream: StreamId,
    },
    /// The request failed; nothing more follows for the stream.
    Failed {
        /// The stream.
        stream: StreamId,
        /// Why.
        failure: Failure,
    },
    /// The server takes no more of the request's content. The response, which
    /// is complete, stands (RFC 9113, 8.1).
    StopSending {
        /// The stream.
        stream: StreamId,
    },
}
