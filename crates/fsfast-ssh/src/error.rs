//! The error type of this crate.

use std::fmt;

/// What went wrong, for callers that branch on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// Bytes from a peer or a file do not follow their format.
    Malformed,
    /// A well-formed input asks for something we do not implement (an
    /// algorithm, a key type, a cipher of a key file).
    Unsupported,
    /// A value sent by the peer is outside the range the specification
    /// allows (a Diffie-Hellman public value, a group that is too small).
    InvalidPeerValue,
    /// The key file is encrypted and no passphrase was given.
    PassphraseRequired,
    /// The passphrase does not decrypt the key file.
    WrongPassphrase,
    /// An argument of ours is invalid (an even modulus, an empty output).
    InvalidInput,
    /// A cryptographic primitive refused the operation.
    Crypto,
}

/// An error of this crate: a kind and a message without secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    kind: ErrorKind,
    message: String,
}

impl Error {
    /// A new error. The message must not contain key material.
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// The kind.
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// The message.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// `Result` with this crate's [`Error`].
pub type Result<T> = std::result::Result<T, Error>;
