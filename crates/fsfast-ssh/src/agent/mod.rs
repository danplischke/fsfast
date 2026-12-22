//! The client side of the SSH agent protocol (draft-ietf-sshm-ssh-agent)
//! as a codec without I/O.
//!
//! We ask an agent two things: which keys it holds, and to sign with one
//! of them. We never add, remove, lock or constrain keys and send no
//! extension.
//!
//! The protocol is request and reply over a byte stream (a Unix-domain
//! socket; on Windows a named pipe), one request at a time. The driver
//! does the I/O:
//!
//! ```text
//! write  request_identities()            or sign_request(blob, data, flags)
//! read   4 bytes  -> reply_len(header)   (refuses lengths 0 and > MAX_REPLY_LEN)
//! read   that many bytes -> Reply::parse(body)
//! ```
//!
//! A reply other than the request's own success message is not an error
//! of the codec: [`Reply::Failure`] and [`Reply::Unexpected`] tell the
//! driver that this operation did not work, and it goes on with the next
//! key or the next method ("clients of the agent SHOULD be prepared to
//! fail gracefully if any operation is refused"). After
//! [`Reply::Unexpected`] or an `Err` the connection to the agent is out
//! of step and must be closed.
//!
//! Nothing here is secret: the data to sign and the signatures are sent
//! to the server anyway.

use crate::wire::{self, Reader};
use crate::{Error, ErrorKind, Result};

/// Message numbers (section 6.1 of the draft).
pub mod msg {
    /// `SSH_AGENT_FAILURE`.
    pub const FAILURE: u8 = 5;
    /// `SSH_AGENT_SUCCESS`: never the answer to one of our requests.
    pub const SUCCESS: u8 = 6;
    /// `SSH_AGENTC_REQUEST_IDENTITIES`.
    pub const REQUEST_IDENTITIES: u8 = 11;
    /// `SSH_AGENT_IDENTITIES_ANSWER`.
    pub const IDENTITIES_ANSWER: u8 = 12;
    /// `SSH_AGENTC_SIGN_REQUEST`.
    pub const SIGN_REQUEST: u8 = 13;
    /// `SSH_AGENT_SIGN_RESPONSE`.
    pub const SIGN_RESPONSE: u8 = 14;
    /// `SSH_AGENT_EXTENSION_FAILURE`: we send no extension.
    pub const EXTENSION_FAILURE: u8 = 28;
    /// `SSH_AGENT_EXTENSION_RESPONSE`: we send no extension.
    pub const EXTENSION_RESPONSE: u8 = 29;
}

/// Signature flag `SSH_AGENT_RSA_SHA2_256` (section 6.3).
pub const RSA_SHA2_256: u32 = 2;
/// Signature flag `SSH_AGENT_RSA_SHA2_512` (section 6.3).
pub const RSA_SHA2_512: u32 = 4;

/// Longest reply we read, in bytes after the length field. The draft
/// names no limit; this is OpenSSH's `MAX_AGENT_REPLY_LEN`.
pub const MAX_REPLY_LEN: usize = 256 * 1024;
/// Most identities of one listing that we look at (OpenSSH's
/// `MAX_AGENT_IDENTITIES`).
pub const MAX_IDENTITIES: usize = 2048;
/// Longest data we ask an agent to sign: the signed part of an
/// authentication request is a few kilobytes at most.
pub const MAX_SIGN_DATA_LEN: usize = 64 * 1024;
/// Longest key blob we send to an agent.
pub const MAX_KEY_BLOB_LEN: usize = 16 * 1024;

fn malformed(what: &str) -> Error {
    Error::new(ErrorKind::Malformed, what)
}

/// The `flags` of a signature request for a signature algorithm:
/// [`RSA_SHA2_256`] for `rsa-sha2-256`, [`RSA_SHA2_512`] for
/// `rsa-sha2-512`, 0 for everything else (the flags "are only valid for
/// "ssh-rsa" keys").
pub fn signature_flags(algorithm: &str) -> u32 {
    match algorithm {
        "rsa-sha2-256" => RSA_SHA2_256,
        "rsa-sha2-512" => RSA_SHA2_512,
        _ => 0,
    }
}

/// `SSH_AGENTC_REQUEST_IDENTITIES` with its length: the whole request.
pub fn request_identities() -> [u8; 5] {
    [0, 0, 0, 1, msg::REQUEST_IDENTITIES]
}

/// `SSH_AGENTC_SIGN_REQUEST` with its length: the whole request.
///
/// `key_blob` is the blob exactly as the agent listed it, `data` the bytes
/// to sign (unhashed), `flags` is 0, [`RSA_SHA2_256`] or [`RSA_SHA2_512`]:
/// any other value is refused, also both flags at once.
pub fn sign_request(key_blob: &[u8], data: &[u8], flags: u32) -> Result<Vec<u8>> {
    if !matches!(flags, 0 | RSA_SHA2_256 | RSA_SHA2_512) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "agent signature flags: only 0, SSH_AGENT_RSA_SHA2_256 or SSH_AGENT_RSA_SHA2_512",
        ));
    }
    if key_blob.len() > MAX_KEY_BLOB_LEN || data.len() > MAX_SIGN_DATA_LEN {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "agent signature request: key blob or data too long",
        ));
    }
    let len = 1 + 4 + key_blob.len() + 4 + data.len() + 4;
    let mut out = Vec::with_capacity(4 + len);
    wire::put_u32(
        &mut out,
        u32::try_from(len).map_err(|_| malformed("agent request too long"))?,
    );
    out.push(msg::SIGN_REQUEST);
    wire::put_string(&mut out, key_blob)?;
    wire::put_string(&mut out, data)?;
    wire::put_u32(&mut out, flags);
    Ok(out)
}

/// The number of bytes that follow the length field of a reply. A reply
/// has at least its type byte; one longer than [`MAX_REPLY_LEN`] is
/// refused before anything of it is read.
pub fn reply_len(header: [u8; 4]) -> Result<usize> {
    let len = usize::try_from(u32::from_be_bytes(header))
        .map_err(|_| malformed("agent reply length does not fit"))?;
    if len == 0 {
        return Err(malformed("agent reply without a type"));
    }
    if len > MAX_REPLY_LEN {
        return Err(malformed("agent reply longer than 256 KiB"));
    }
    Ok(len)
}

/// One key of an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Identity<'a> {
    /// The public key blob. Send it back unchanged in the signature
    /// request and in the authentication request; a blob that
    /// [`crate::keys::PublicKey::from_blob`] does not read (a certificate,
    /// a security key) is an identity to skip, not an error.
    pub key_blob: &'a [u8],
    /// The comment: UTF-8 by the draft, not checked here.
    pub comment: &'a [u8],
}

/// The keys of an `SSH_AGENT_IDENTITIES_ANSWER`, in the agent's order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identities<'a> {
    rest: &'a [u8],
    left: usize,
}

impl<'a> Identities<'a> {
    /// Checks the whole listing, so that iterating cannot fail.
    fn parse(mut r: Reader<'a>) -> Result<Self> {
        let count = usize::try_from(r.u32()?)
            .map_err(|_| malformed("agent identities: count does not fit"))?;
        // Each key needs two length fields: a count the reply cannot hold
        // is refused before anything is walked.
        if count > MAX_IDENTITIES || count > r.rest().len() / 8 {
            return Err(malformed(
                "agent identities: more keys than allowed or than the reply holds",
            ));
        }
        let listing = r.rest();
        for _ in 0..count {
            r.string()?;
            r.string()?;
        }
        // Bytes after the last key are ignored.
        Ok(Self {
            rest: listing,
            left: count,
        })
    }

    /// How many identities are left.
    pub fn len(&self) -> usize {
        self.left
    }

    /// Whether no identity is left.
    pub fn is_empty(&self) -> bool {
        self.left == 0
    }
}

impl<'a> Iterator for Identities<'a> {
    type Item = Identity<'a>;

    fn next(&mut self) -> Option<Identity<'a>> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        let mut r = Reader::new(self.rest);
        let key_blob = r.string().ok()?;
        let comment = r.string().ok()?;
        self.rest = r.rest();
        Some(Identity { key_blob, comment })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}

/// A reply of the agent: the bytes after the length field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply<'a> {
    /// `SSH_AGENT_FAILURE`: the agent refused, does not have the key, does
    /// not know the flag, or the user declined.
    Failure,
    /// `SSH_AGENT_IDENTITIES_ANSWER`: the answer to
    /// [`request_identities`].
    Identities(Identities<'a>),
    /// `SSH_AGENT_SIGN_RESPONSE`: the answer to [`sign_request`]. The
    /// signature is `string algorithm, string signature`; whether its
    /// algorithm is the one asked for is checked by
    /// [`crate::auth::Authenticator::request_publickey`] (an old agent
    /// ignores the SHA-2 flags and signs `ssh-rsa`).
    Signature(&'a [u8]),
    /// Any other type (`SSH_AGENT_SUCCESS`, an extension reply, a number
    /// of the legacy protocol, an unknown number): the operation failed
    /// and the connection to the agent must not be used again.
    Unexpected(u8),
}

impl<'a> Reply<'a> {
    /// Parses a reply. An `Err` means that the contents end before a field
    /// is complete.
    pub fn parse(body: &'a [u8]) -> Result<Self> {
        let mut r = Reader::new(body);
        match r
            .u8()
            .map_err(|_| malformed("agent reply without a type"))?
        {
            msg::FAILURE => Ok(Self::Failure),
            msg::IDENTITIES_ANSWER => Ok(Self::Identities(Identities::parse(r)?)),
            msg::SIGN_RESPONSE => Ok(Self::Signature(r.string()?)),
            other => Ok(Self::Unexpected(other)),
        }
    }

    /// The identities, if this is the answer to a listing; `None` for a
    /// failure and for the answer to something else.
    pub fn into_identities(self) -> Option<Identities<'a>> {
        match self {
            Self::Identities(ids) => Some(ids),
            _ => None,
        }
    }

    /// The signature, if this is the answer to a signature request.
    pub fn into_signature(self) -> Option<&'a [u8]> {
        match self {
            Self::Signature(signature) => Some(signature),
            _ => None,
        }
    }
}
