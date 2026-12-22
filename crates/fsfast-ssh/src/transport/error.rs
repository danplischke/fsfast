//! The error of the transport layer and the reason codes of
//! `SSH_MSG_DISCONNECT` (RFC 4253, section 11.1).

use std::fmt;

use crate::{Error, ErrorKind};

/// A reason code of `SSH_MSG_DISCONNECT`. Any `uint32` can arrive; the
/// constants are the codes RFC 4253, section 11.1, defines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DisconnectReason(pub u32);

impl DisconnectReason {
    /// `SSH_DISCONNECT_HOST_NOT_ALLOWED_TO_CONNECT`.
    pub const HOST_NOT_ALLOWED_TO_CONNECT: Self = Self(1);
    /// `SSH_DISCONNECT_PROTOCOL_ERROR`.
    pub const PROTOCOL_ERROR: Self = Self(2);
    /// `SSH_DISCONNECT_KEY_EXCHANGE_FAILED`.
    pub const KEY_EXCHANGE_FAILED: Self = Self(3);
    /// `SSH_DISCONNECT_RESERVED`.
    pub const RESERVED: Self = Self(4);
    /// `SSH_DISCONNECT_MAC_ERROR`.
    pub const MAC_ERROR: Self = Self(5);
    /// `SSH_DISCONNECT_COMPRESSION_ERROR`.
    pub const COMPRESSION_ERROR: Self = Self(6);
    /// `SSH_DISCONNECT_SERVICE_NOT_AVAILABLE`.
    pub const SERVICE_NOT_AVAILABLE: Self = Self(7);
    /// `SSH_DISCONNECT_PROTOCOL_VERSION_NOT_SUPPORTED`.
    pub const PROTOCOL_VERSION_NOT_SUPPORTED: Self = Self(8);
    /// `SSH_DISCONNECT_HOST_KEY_NOT_VERIFIABLE`.
    pub const HOST_KEY_NOT_VERIFIABLE: Self = Self(9);
    /// `SSH_DISCONNECT_CONNECTION_LOST`.
    pub const CONNECTION_LOST: Self = Self(10);
    /// `SSH_DISCONNECT_BY_APPLICATION`.
    pub const BY_APPLICATION: Self = Self(11);
    /// `SSH_DISCONNECT_TOO_MANY_CONNECTIONS`.
    pub const TOO_MANY_CONNECTIONS: Self = Self(12);
    /// `SSH_DISCONNECT_AUTH_CANCELLED_BY_USER`.
    pub const AUTH_CANCELLED_BY_USER: Self = Self(13);
    /// `SSH_DISCONNECT_NO_MORE_AUTH_METHODS_AVAILABLE`.
    pub const NO_MORE_AUTH_METHODS_AVAILABLE: Self = Self(14);
    /// `SSH_DISCONNECT_ILLEGAL_USER_NAME`.
    pub const ILLEGAL_USER_NAME: Self = Self(15);

    /// The name RFC 4253 gives the code, without the `SSH_DISCONNECT_`
    /// prefix; `None` for a code it does not define.
    pub const fn name(self) -> Option<&'static str> {
        Some(match self.0 {
            1 => "HOST_NOT_ALLOWED_TO_CONNECT",
            2 => "PROTOCOL_ERROR",
            3 => "KEY_EXCHANGE_FAILED",
            4 => "RESERVED",
            5 => "MAC_ERROR",
            6 => "COMPRESSION_ERROR",
            7 => "SERVICE_NOT_AVAILABLE",
            8 => "PROTOCOL_VERSION_NOT_SUPPORTED",
            9 => "HOST_KEY_NOT_VERIFIABLE",
            10 => "CONNECTION_LOST",
            11 => "BY_APPLICATION",
            12 => "TOO_MANY_CONNECTIONS",
            13 => "AUTH_CANCELLED_BY_USER",
            14 => "NO_MORE_AUTH_METHODS_AVAILABLE",
            15 => "ILLEGAL_USER_NAME",
            _ => return None,
        })
    }
}

impl fmt::Display for DisconnectReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name() {
            Some(name) => write!(f, "{name} ({})", self.0),
            None => write!(f, "reason {}", self.0),
        }
    }
}

/// What went wrong in the transport, for callers that branch on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TransportErrorKind {
    /// The configuration is unusable: an unknown algorithm name, an empty
    /// list, a limit out of range. Nothing was sent.
    InvalidConfig,
    /// The peer broke the protocol: a malformed packet or message, a bad
    /// length or padding, a message that is illegal in the current state.
    Protocol,
    /// A MAC or AEAD tag did not verify (or a length that only a forged
    /// packet can have arrived under an encrypted length field).
    Integrity,
    /// A payload did not inflate, or inflates beyond the limit.
    Compression,
    /// The key exchange failed: an invalid value from the server, a
    /// signature that does not verify, a violation of strict key
    /// exchange, a key exchange that took too long.
    KeyExchange,
    /// The key exchange failed because the two sides have no algorithm
    /// of some kind in common (RFC 4253, section 7.1); the message names
    /// the kind and both lists. Nothing a retry changes: the
    /// configuration of one side has to.
    NoCommonAlgorithm,
    /// The server speaks a protocol version other than 2.0 (or 1.99).
    VersionUnsupported,
    /// The caller rejected the server's host key.
    HostKeyRejected,
    /// The server sent `SSH_MSG_DISCONNECT`; [`TransportError::reason`]
    /// and [`TransportError::description`] hold what it said.
    Disconnected,
    /// The transport was used after it had been closed by
    /// [`Transport::disconnect`](super::Transport::disconnect).
    Closed,
    /// A cryptographic primitive or the random number generator failed.
    Crypto,
    /// The caller used the transport wrongly: a payload that is too
    /// large or empty, a host key decision nobody asked for.
    Usage,
    /// The peer did not complete a key exchange before the keys in use
    /// reached the number of packets they may protect.
    RekeyOverdue,
}

/// An error of the transport. Every error that
/// [`Transport::poll_event`](super::Transport::poll_event) returns is
/// final: the connection is dead, and the same error is returned again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportError {
    kind: TransportErrorKind,
    reason: Option<DisconnectReason>,
    message: String,
    description: Vec<u8>,
}

impl TransportError {
    /// A new error. The message must not contain key material.
    pub fn new(kind: TransportErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            reason: None,
            message: message.into(),
            description: Vec::new(),
        }
    }

    pub(crate) fn with_reason(mut self, reason: DisconnectReason) -> Self {
        self.reason = Some(reason);
        self
    }

    pub(crate) fn disconnected(reason: DisconnectReason, description: &[u8]) -> Self {
        Self {
            kind: TransportErrorKind::Disconnected,
            reason: Some(reason),
            message: format!("the server disconnected: {reason}"),
            description: description.to_vec(),
        }
    }

    /// The kind.
    pub fn kind(&self) -> TransportErrorKind {
        self.kind
    }

    /// The reason code of the `SSH_MSG_DISCONNECT` that goes with this
    /// error: the one the server sent ([`TransportErrorKind::Disconnected`])
    /// or the one the transport queued for the server before it closed.
    /// `None` when no such message was received or sent.
    pub fn reason(&self) -> Option<DisconnectReason> {
        self.reason
    }

    /// Our message, without secrets and without bytes chosen by the peer
    /// other than escaped algorithm names.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The description string of a received `SSH_MSG_DISCONNECT`, exactly
    /// as the server sent it: **unfiltered bytes**, not necessarily UTF-8,
    /// possibly with control characters (RFC 4253, section 11.1; RFC 4251,
    /// section 9.2). Escape it before it reaches a terminal or a log.
    /// Cut to [`MAX_DISCONNECT_DESCRIPTION`](super::MAX_DISCONNECT_DESCRIPTION)
    /// bytes. Empty for every other kind.
    pub fn description(&self) -> &[u8] {
        &self.description
    }
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TransportError {}

impl From<TransportError> for Error {
    fn from(e: TransportError) -> Self {
        let kind = match e.kind {
            TransportErrorKind::InvalidConfig | TransportErrorKind::Usage => {
                ErrorKind::InvalidInput
            }
            TransportErrorKind::VersionUnsupported => ErrorKind::Unsupported,
            TransportErrorKind::KeyExchange | TransportErrorKind::NoCommonAlgorithm => {
                ErrorKind::InvalidPeerValue
            }
            TransportErrorKind::Crypto | TransportErrorKind::Integrity => ErrorKind::Crypto,
            _ => ErrorKind::Malformed,
        };
        Error::new(kind, e.message)
    }
}

/// `Result` with [`TransportError`].
pub type TransportResult<T> = std::result::Result<T, TransportError>;

pub(crate) fn protocol(message: impl Into<String>) -> TransportError {
    TransportError::new(TransportErrorKind::Protocol, message)
        .with_reason(DisconnectReason::PROTOCOL_ERROR)
}

pub(crate) fn kex_failed(message: impl Into<String>) -> TransportError {
    TransportError::new(TransportErrorKind::KeyExchange, message)
        .with_reason(DisconnectReason::KEY_EXCHANGE_FAILED)
}

pub(crate) fn no_common_algorithm(message: impl Into<String>) -> TransportError {
    TransportError::new(TransportErrorKind::NoCommonAlgorithm, message)
        .with_reason(DisconnectReason::KEY_EXCHANGE_FAILED)
}

pub(crate) fn integrity(message: impl Into<String>) -> TransportError {
    TransportError::new(TransportErrorKind::Integrity, message)
        .with_reason(DisconnectReason::MAC_ERROR)
}

pub(crate) fn crypto(message: impl Into<String>) -> TransportError {
    TransportError::new(TransportErrorKind::Crypto, message)
}

pub(crate) fn usage(message: impl Into<String>) -> TransportError {
    TransportError::new(TransportErrorKind::Usage, message)
}

/// A name or text from the peer for one of our messages: printable ASCII
/// kept, everything else as `\xNN`, cut to 64 characters of input.
pub(crate) fn printable(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &b in bytes.iter().take(64) {
        if (0x20..0x7f).contains(&b) && b != b'\\' {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("\\x{b:02x}"));
        }
    }
    if bytes.len() > 64 {
        out.push_str("...");
    }
    out
}
