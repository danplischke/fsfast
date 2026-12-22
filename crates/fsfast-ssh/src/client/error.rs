//! The error of the async client.

use std::fmt;
use std::io;

use crate::transport::{DisconnectReason, TransportError, TransportErrorKind};

/// How a connection failed or ended, for callers that branch on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ClientErrorKind {
    /// The socket failed; [`ClientError::io_kind`] says how.
    Io,
    /// The server closed the socket without `SSH_MSG_DISCONNECT`.
    ConnectionClosed,
    /// The server sent `SSH_MSG_DISCONNECT`; [`ClientError::reason`] is
    /// its reason code and the message holds its text.
    Disconnected,
    /// The server broke the protocol of the transport, authentication or
    /// connection layer.
    Protocol,
    /// A packet's MAC or AEAD tag did not verify.
    Integrity,
    /// A payload did not decompress.
    Compression,
    /// The two sides share no algorithm of some kind.
    NoCommonAlgorithm,
    /// The key exchange failed for another reason.
    KeyExchange,
    /// The server does not speak SSH 2.0.
    VersionUnsupported,
    /// The host key was rejected by the [`HostKeyVerifier`](super::HostKeyVerifier),
    /// or changed in a later key exchange.
    HostKeyRejected,
    /// The server did not answer [`Config::keepalive_max`](super::Config::keepalive_max)
    /// keepalive requests in a row.
    KeepaliveTimeout,
    /// The server refused to open the session channel.
    ChannelOpenRefused,
    /// The server refused the subsystem.
    SubsystemRefused,
    /// The channel is closed; nothing more can be sent.
    ChannelClosed,
    /// The connection was closed from our side
    /// ([`ConnectionHandle::disconnect`](super::ConnectionHandle::disconnect),
    /// or every handle was dropped).
    Closed,
    /// The configuration is unusable.
    InvalidConfig,
    /// A call that is not allowed now (an authentication request while
    /// another is outstanding, a method the server does not offer).
    Usage,
    /// A cryptographic primitive failed, or the keys reached their limit
    /// without a key exchange.
    Crypto,
    /// Something of ours is of a kind this crate does not implement (a
    /// key that cannot make the signature that is asked for).
    Unsupported,
    /// The task that runs the connection was cancelled or panicked (its
    /// runtime was shut down) before the connection ended.
    Aborted,
}

/// An error of the client. Cloneable: when a connection dies both halves
/// of the channel and the handle report the same error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientError {
    kind: ClientErrorKind,
    message: String,
    reason: Option<DisconnectReason>,
    io_kind: Option<io::ErrorKind>,
}

/// `Result` with [`ClientError`].
pub type ClientResult<T> = Result<T, ClientError>;

impl ClientError {
    /// A new error. The message must not contain a secret.
    pub fn new(kind: ClientErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            reason: None,
            io_kind: None,
        }
    }

    /// The kind.
    pub fn kind(&self) -> ClientErrorKind {
        self.kind
    }

    /// The message. Text of the server in it is escaped.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The reason code of the `SSH_MSG_DISCONNECT` that was received
    /// ([`ClientErrorKind::Disconnected`]) or sent.
    pub fn reason(&self) -> Option<DisconnectReason> {
        self.reason
    }

    /// The kind of the socket error behind [`ClientErrorKind::Io`].
    pub fn io_kind(&self) -> Option<io::ErrorKind> {
        self.io_kind
    }

    /// The error with `reason` as the reason code of its
    /// `SSH_MSG_DISCONNECT` ([`Self::reason`]).
    pub fn with_reason(mut self, reason: DisconnectReason) -> Self {
        self.reason = Some(reason);
        self
    }

    pub(crate) fn protocol(message: impl Into<String>) -> Self {
        Self::new(ClientErrorKind::Protocol, message).with_reason(DisconnectReason::PROTOCOL_ERROR)
    }

    pub(crate) fn usage(message: impl Into<String>) -> Self {
        Self::new(ClientErrorKind::Usage, message)
    }

    pub(crate) fn connection_closed() -> Self {
        Self::new(
            ClientErrorKind::ConnectionClosed,
            "the server closed the connection",
        )
    }

    pub(crate) fn closed() -> Self {
        Self::new(ClientErrorKind::Closed, "the connection was closed")
    }

    pub(crate) fn channel_closed() -> Self {
        Self::new(ClientErrorKind::ChannelClosed, "the channel is closed")
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ClientError {}

impl From<TransportError> for ClientError {
    fn from(e: TransportError) -> Self {
        let kind = match e.kind() {
            TransportErrorKind::InvalidConfig => ClientErrorKind::InvalidConfig,
            TransportErrorKind::Protocol => ClientErrorKind::Protocol,
            TransportErrorKind::Integrity => ClientErrorKind::Integrity,
            TransportErrorKind::Compression => ClientErrorKind::Compression,
            TransportErrorKind::NoCommonAlgorithm => ClientErrorKind::NoCommonAlgorithm,
            TransportErrorKind::KeyExchange => ClientErrorKind::KeyExchange,
            TransportErrorKind::VersionUnsupported => ClientErrorKind::VersionUnsupported,
            TransportErrorKind::HostKeyRejected => ClientErrorKind::HostKeyRejected,
            TransportErrorKind::Disconnected => ClientErrorKind::Disconnected,
            TransportErrorKind::Closed => ClientErrorKind::Closed,
            TransportErrorKind::Usage => ClientErrorKind::Usage,
            TransportErrorKind::Crypto | TransportErrorKind::RekeyOverdue => {
                ClientErrorKind::Crypto
            }
        };
        // The server's own words in SSH_MSG_DISCONNECT are what a user
        // needs ("too many connections"); they are a peer's bytes, so
        // they are escaped (RFC 4251, section 9.2) and already cut to the
        // transport's limit.
        let mut message = e.message().to_owned();
        if !e.description().is_empty() {
            let text = String::from_utf8_lossy(e.description());
            message.push_str(": \"");
            message.extend(text.chars().flat_map(char::escape_default));
            message.push('"');
        }
        Self {
            kind,
            message,
            reason: e.reason(),
            io_kind: None,
        }
    }
}

impl From<io::Error> for ClientError {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            return Self::connection_closed();
        }
        Self {
            kind: ClientErrorKind::Io,
            message: e.to_string(),
            reason: None,
            io_kind: Some(e.kind()),
        }
    }
}

impl From<crate::Error> for ClientError {
    /// An error of the authentication or channel state machine, or of a
    /// key, for one of *our* calls (not for a message of the server:
    /// those are answered with a disconnect where they are received).
    fn from(e: crate::Error) -> Self {
        let kind = match e.kind() {
            // Signing failed inside the library.
            crate::ErrorKind::Crypto => ClientErrorKind::Crypto,
            // A key that cannot make the signature that is asked for.
            crate::ErrorKind::Unsupported => ClientErrorKind::Unsupported,
            // A call that is not allowed now, or an argument of ours
            // that is not what it has to be (a key blob that does not
            // parse, a name that is too long).
            _ => ClientErrorKind::Usage,
        };
        Self::new(kind, e.message().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: none
    // Code review 2026-12-22, item J: every error of the crate's own
    // calls became `Usage`, also a signature that the library could not
    // make and a key of a kind that cannot sign what is asked for.
    #[test]
    fn errors_of_our_own_calls_keep_their_kind() {
        let kind = |kind| ClientError::from(crate::Error::new(kind, "x")).kind();
        assert_eq!(kind(crate::ErrorKind::Crypto), ClientErrorKind::Crypto);
        assert_eq!(
            kind(crate::ErrorKind::Unsupported),
            ClientErrorKind::Unsupported
        );
        assert_eq!(kind(crate::ErrorKind::InvalidInput), ClientErrorKind::Usage);
        assert_eq!(kind(crate::ErrorKind::Malformed), ClientErrorKind::Usage);
    }

    // spec: none
    // Code review 2026-12-22, item J: "no common algorithm" was told from
    // other failures of the key exchange by the start of the message. It
    // is a kind of the transport's error now, and the text decides
    // nothing.
    #[test]
    fn no_common_algorithm_is_told_by_the_kind_not_by_the_text() {
        let by_text = TransportError::new(
            TransportErrorKind::KeyExchange,
            "no common sense in the server's public value",
        );
        assert_eq!(
            ClientError::from(by_text).kind(),
            ClientErrorKind::KeyExchange
        );
        let by_kind = TransportError::new(
            TransportErrorKind::NoCommonAlgorithm,
            "the two lists share nothing",
        );
        assert_eq!(
            ClientError::from(by_kind).kind(),
            ClientErrorKind::NoCommonAlgorithm
        );
    }
}
