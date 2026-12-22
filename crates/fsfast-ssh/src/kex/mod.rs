//! Key exchange methods: what each computes, without the packets around it.
//!
//! This module holds what the methods share and what a transport needs from
//! them: the method names and their hashes ([`Method`], [`HashAlg`]), the
//! two messages of the exchanges whose values are `string`s
//! ([`encode_init`], [`Reply`]), the exchange hash over those values
//! ([`exchange_hash`]) and the key derivation of RFC 4253, section 7.2
//! ([`derive_key`]).
//!
//! What is secret here: the shared secret K ([`SharedSecret`]), every key
//! derived from it and, by RFC 4253 section 8 ("The exchange hash SHOULD be
//! kept secret"), the exchange hash H. They live in [`Secret`], which wipes
//! its bytes on drop and does not print them. What is public: the
//! identification strings, the KEXINIT payloads, the host key, the
//! ephemeral public values, the method and all lengths.

pub mod dh;
pub mod ecdh;
pub mod hybrid_mlkem;

use std::fmt;

use sha1::Sha1;
use sha2::digest::Output;
use sha2::{Digest, Sha256, Sha384, Sha512};
use zeroize::Zeroize;

use crate::wire::{Reader, put_mpint, put_string};
use crate::{Error, ErrorKind, Result};

/// The first message of a key exchange whose client value is a `string`:
/// `SSH_MSG_KEX_ECDH_INIT` (RFC 5656, section 7.1) and
/// `SSH_MSG_KEX_HYBRID_INIT` (draft-ietf-sshm-mlkem-hybrid-kex, section
/// 2.2). Both are number 30.
pub const SSH_MSG_KEX_INIT_STRING: u8 = 30;

/// The server's answer: `SSH_MSG_KEX_ECDH_REPLY` and
/// `SSH_MSG_KEX_HYBRID_REPLY`, both number 31.
pub const SSH_MSG_KEX_REPLY_STRING: u8 = 31;

/// The longest key [`derive_key`] produces. The longest key an SSH cipher
/// or MAC of today takes is 64 bytes (chacha20-poly1305, hmac-sha2-512);
/// the limit leaves room and keeps a wrong length from turning into a long
/// loop of hashes.
pub const MAX_DERIVED_KEY_LEN: usize = 256;

/// Secret bytes: wiped when dropped, never printed.
pub struct Secret(Vec<u8>);

impl Secret {
    /// Takes ownership of secret bytes. The vector's whole allocation is
    /// wiped on drop; the caller must not keep another copy.
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// The bytes. Do not log them and do not compare them with `==`
    /// against a value an attacker chose.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The number of bytes (public).
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are no bytes.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        // `Vec::zeroize` wipes the spare capacity too.
        self.0.zeroize();
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Secret({} bytes)", self.0.len())
    }
}

/// The shared secret K of a key exchange, in the encoding its method
/// feeds to the hash: an `mpint` for the Diffie-Hellman methods (RFC 4253
/// section 8, RFC 5656 section 4, RFC 8731 section 3.1), a `string` for
/// the ML-KEM hybrid (draft-ietf-sshm-mlkem-hybrid-kex, section 2.5). The
/// length prefix is part of the encoding.
#[derive(Debug)]
pub struct SharedSecret {
    encoded: Secret,
}

impl SharedSecret {
    /// K as an `mpint` from the big-endian magnitude a method computed.
    ///
    /// The encoding drops leading zero bytes and adds one when the top bit
    /// is set, so its length tells how many leading zero bytes the secret
    /// had. The protocol demands exactly that (RFC 8731, section 4, names
    /// the side channel and keeps the encoding); the bytes below the
    /// leading zeros are not branched on.
    pub fn from_mpint_magnitude(magnitude: &[u8]) -> Result<Self> {
        // The capacity covers the length, a padding byte and the
        // magnitude, so the vector never moves and leaves no copy behind.
        let mut encoded = Vec::with_capacity(magnitude.len().saturating_add(5));
        let written = put_mpint(&mut encoded, magnitude);
        let secret = Secret::new(encoded);
        written?;
        Ok(Self { encoded: secret })
    }

    /// K as a `string` holding `bytes`, whatever their value.
    pub fn from_string(bytes: &[u8]) -> Result<Self> {
        let mut encoded = Vec::with_capacity(bytes.len().saturating_add(4));
        let written = put_string(&mut encoded, bytes);
        let secret = Secret::new(encoded);
        written?;
        Ok(Self { encoded: secret })
    }

    /// The encoded K: what goes last into the exchange hash and first into
    /// every hash of the key derivation.
    pub fn encoded(&self) -> &[u8] {
        self.encoded.as_bytes()
    }
}

/// The hash function of a key exchange method. One hash computes both the
/// exchange hash and the key derivation (RFC 4253, section 7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HashAlg {
    /// SHA-1, for `diffie-hellman-group14-sha1` only.
    Sha1,
    /// SHA-256.
    Sha256,
    /// SHA-384.
    Sha384,
    /// SHA-512.
    Sha512,
}

impl HashAlg {
    /// The length of a digest in bytes.
    pub const fn output_len(self) -> usize {
        match self {
            Self::Sha1 => 20,
            Self::Sha256 => 32,
            Self::Sha384 => 48,
            Self::Sha512 => 64,
        }
    }

    /// A running hash.
    pub fn hasher(self) -> Hasher {
        Hasher(match self {
            Self::Sha1 => Inner::Sha1(Sha1::new()),
            Self::Sha256 => Inner::Sha256(Sha256::new()),
            Self::Sha384 => Inner::Sha384(Sha384::new()),
            Self::Sha512 => Inner::Sha512(Sha512::new()),
        })
    }
}

#[derive(Clone)]
enum Inner {
    Sha1(Sha1),
    Sha256(Sha256),
    Sha384(Sha384),
    Sha512(Sha512),
}

/// A running hash of one of the [`HashAlg`] functions. A copy carries
/// everything the hash has absorbed; like the original it is wiped on drop.
#[derive(Clone)]
pub struct Hasher(Inner);

impl fmt::Debug for Hasher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Hasher")
    }
}

/// Finishes `hasher` into `out` and wipes the digest's stack copy.
fn finish_into<D: Digest>(hasher: D, out: &mut Vec<u8>) {
    let mut digest = Output::<D>::default();
    hasher.finalize_into(&mut digest);
    out.extend_from_slice(digest.as_slice());
    digest.as_mut_slice().zeroize();
}

impl Hasher {
    /// Hashes `bytes` as they are.
    pub fn update(&mut self, bytes: &[u8]) {
        match &mut self.0 {
            Inner::Sha1(h) => h.update(bytes),
            Inner::Sha256(h) => h.update(bytes),
            Inner::Sha384(h) => h.update(bytes),
            Inner::Sha512(h) => h.update(bytes),
        }
    }

    /// Hashes `bytes` as a `string`: a `uint32` length, then the bytes.
    /// Nothing is copied.
    pub fn update_string(&mut self, bytes: &[u8]) -> Result<()> {
        let len = u32::try_from(bytes.len()).map_err(|_| {
            Error::new(ErrorKind::InvalidInput, "string longer than 2^32 - 1 bytes")
        })?;
        self.update(&len.to_be_bytes());
        self.update(bytes);
        Ok(())
    }

    /// Appends the digest to `out`. `out` should have room for it, so that
    /// it does not move while it holds key material.
    pub fn finish_into(self, out: &mut Vec<u8>) {
        match self.0 {
            Inner::Sha1(h) => finish_into(h, out),
            Inner::Sha256(h) => finish_into(h, out),
            Inner::Sha384(h) => finish_into(h, out),
            Inner::Sha512(h) => finish_into(h, out),
        }
    }

    /// The digest. It is returned as a [`Secret`] because every digest of
    /// a key exchange is one (H, K of the hybrid, derived keys).
    pub fn finish(self) -> Secret {
        let mut out = Vec::with_capacity(64);
        self.finish_into(&mut out);
        Secret::new(out)
    }
}

/// The key exchange methods of this crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    /// `mlkem768x25519-sha256` (draft-ietf-sshm-mlkem-hybrid-kex).
    MlKem768X25519Sha256,
    /// `curve25519-sha256` (RFC 8731).
    Curve25519Sha256,
    /// `curve25519-sha256@libssh.org`: the same method under the name it
    /// had before RFC 8731 (OpenSSH `PROTOCOL`, section 1.8).
    Curve25519Sha256Libssh,
    /// `ecdh-sha2-nistp256` (RFC 5656).
    EcdhSha2Nistp256,
    /// `ecdh-sha2-nistp384` (RFC 5656).
    EcdhSha2Nistp384,
    /// `ecdh-sha2-nistp521` (RFC 5656).
    EcdhSha2Nistp521,
    /// `diffie-hellman-group-exchange-sha256` (RFC 4419).
    DhGroupExchangeSha256,
    /// `diffie-hellman-group18-sha512` (RFC 8268).
    DhGroup18Sha512,
    /// `diffie-hellman-group17-sha512` (RFC 8268).
    DhGroup17Sha512,
    /// `diffie-hellman-group16-sha512` (RFC 8268).
    DhGroup16Sha512,
    /// `diffie-hellman-group15-sha512` (RFC 8268).
    DhGroup15Sha512,
    /// `diffie-hellman-group14-sha256` (RFC 8268).
    DhGroup14Sha256,
    /// `diffie-hellman-group14-sha1` (RFC 4253, section 8.2).
    DhGroup14Sha1,
}

impl Method {
    /// Every method, the default ones first.
    pub const ALL: [Self; 13] = [
        Self::MlKem768X25519Sha256,
        Self::Curve25519Sha256,
        Self::Curve25519Sha256Libssh,
        Self::DhGroupExchangeSha256,
        Self::DhGroup18Sha512,
        Self::DhGroup17Sha512,
        Self::DhGroup16Sha512,
        Self::DhGroup15Sha512,
        Self::DhGroup14Sha256,
        Self::EcdhSha2Nistp256,
        Self::EcdhSha2Nistp384,
        Self::EcdhSha2Nistp521,
        Self::DhGroup14Sha1,
    ];

    /// The methods offered when the user chose none, most preferred first.
    ///
    /// This is russh 0.65.4's default (`Preferred::DEFAULT.kex`, which is
    /// `SAFE_KEX_ORDER` in its `negotiation.rs`) without the marker names
    /// `ext-info-c` and `kex-strict-c-v00@openssh.com`, which are not
    /// methods: replacing russh must not change what a connection
    /// negotiates. Like russh's default it has no `ecdh-sha2-nistp*` and no
    /// SHA-1 method; those are for a caller that asks for them.
    pub const DEFAULT_ORDER: [Self; 9] = [
        Self::MlKem768X25519Sha256,
        Self::Curve25519Sha256,
        Self::Curve25519Sha256Libssh,
        Self::DhGroupExchangeSha256,
        Self::DhGroup18Sha512,
        Self::DhGroup17Sha512,
        Self::DhGroup16Sha512,
        Self::DhGroup15Sha512,
        Self::DhGroup14Sha256,
    ];

    /// The name in `kex_algorithms` of `SSH_MSG_KEXINIT`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::MlKem768X25519Sha256 => "mlkem768x25519-sha256",
            Self::Curve25519Sha256 => "curve25519-sha256",
            Self::Curve25519Sha256Libssh => "curve25519-sha256@libssh.org",
            Self::EcdhSha2Nistp256 => "ecdh-sha2-nistp256",
            Self::EcdhSha2Nistp384 => "ecdh-sha2-nistp384",
            Self::EcdhSha2Nistp521 => "ecdh-sha2-nistp521",
            Self::DhGroupExchangeSha256 => "diffie-hellman-group-exchange-sha256",
            Self::DhGroup18Sha512 => "diffie-hellman-group18-sha512",
            Self::DhGroup17Sha512 => "diffie-hellman-group17-sha512",
            Self::DhGroup16Sha512 => "diffie-hellman-group16-sha512",
            Self::DhGroup15Sha512 => "diffie-hellman-group15-sha512",
            Self::DhGroup14Sha256 => "diffie-hellman-group14-sha256",
            Self::DhGroup14Sha1 => "diffie-hellman-group14-sha1",
        }
    }

    /// The method with exactly this name. Names are opaque: nothing is
    /// read out of a name, and case matters (RFC 4250, section 4.10;
    /// RFC 4251, section 6).
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|method| method.name() == name)
    }

    /// The hash of the exchange hash and of the key derivation.
    ///
    /// For `ecdh-sha2-*` it follows the curve size (RFC 5656, section
    /// 6.2.1); for the others the name says it.
    pub const fn hash(self) -> HashAlg {
        match self {
            Self::MlKem768X25519Sha256
            | Self::Curve25519Sha256
            | Self::Curve25519Sha256Libssh
            | Self::EcdhSha2Nistp256
            | Self::DhGroupExchangeSha256
            | Self::DhGroup14Sha256 => HashAlg::Sha256,
            Self::EcdhSha2Nistp384 => HashAlg::Sha384,
            Self::EcdhSha2Nistp521
            | Self::DhGroup18Sha512
            | Self::DhGroup17Sha512
            | Self::DhGroup16Sha512
            | Self::DhGroup15Sha512 => HashAlg::Sha512,
            Self::DhGroup14Sha1 => HashAlg::Sha1,
        }
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// `byte 30, string value`: `SSH_MSG_KEX_ECDH_INIT` with Q_C (RFC 5656,
/// section 4; RFC 8731, section 3) or `SSH_MSG_KEX_HYBRID_INIT` with
/// C_INIT. The payload of the packet, without padding.
pub fn encode_init(client_value: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(client_value.len().saturating_add(5));
    out.push(SSH_MSG_KEX_INIT_STRING);
    put_string(&mut out, client_value)?;
    Ok(out)
}

/// The fields of `SSH_MSG_KEX_ECDH_REPLY` (RFC 5656, section 4) and
/// `SSH_MSG_KEX_HYBRID_REPLY`, borrowed from the payload. All are public.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reply<'a> {
    /// K_S, the server's public host key blob, byte for byte as received:
    /// the exchange hash is over these bytes.
    pub host_key: &'a [u8],
    /// Q_S or S_REPLY, the server's ephemeral value. Its length is checked
    /// by the method, not here.
    pub server_value: &'a [u8],
    /// The signature on the exchange hash.
    pub signature: &'a [u8],
}

impl<'a> Reply<'a> {
    /// Parses the payload of the packet. A different message number, a
    /// field longer than the payload and bytes after the signature are
    /// errors. The lengths are bounded by the payload, which the packet
    /// layer has bounded.
    pub fn parse(payload: &'a [u8]) -> Result<Self> {
        let mut reader = Reader::new(payload);
        if reader.u8()? != SSH_MSG_KEX_REPLY_STRING {
            return Err(Error::new(
                ErrorKind::Malformed,
                "expected the key exchange reply (message 31)",
            ));
        }
        let host_key = reader.string()?;
        let server_value = reader.string()?;
        let signature = reader.string()?;
        if !reader.is_empty() {
            return Err(Error::new(
                ErrorKind::Malformed,
                "bytes after the signature of the key exchange reply",
            ));
        }
        Ok(Self {
            host_key,
            server_value,
            signature,
        })
    }
}

/// What both sides said before the method's own messages; the first five
/// inputs of every exchange hash (RFC 4253, section 8). All public.
#[derive(Debug, Clone, Copy)]
pub struct Transcript<'a> {
    /// V_C: the client's identification string, without CR and LF.
    pub client_id: &'a [u8],
    /// V_S: the server's identification string, without CR and LF.
    pub server_id: &'a [u8],
    /// I_C: the payload of the client's `SSH_MSG_KEXINIT`.
    pub client_kexinit: &'a [u8],
    /// I_S: the payload of the server's `SSH_MSG_KEXINIT`.
    pub server_kexinit: &'a [u8],
    /// K_S: the server's public host key blob as received.
    pub host_key: &'a [u8],
}

/// The exchange hash H of a method whose ephemeral values are `string`s:
///
/// ```text
/// string V_C, string V_S, string I_C, string I_S, string K_S,
/// string client_value, string server_value, K
/// ```
///
/// with Q_C and Q_S (RFC 5656, section 4; RFC 8731, section 3) or C_INIT
/// and S_REPLY (the hybrid) as the two values, and K in the encoding of
/// its method. H is returned as a [`Secret`]; the first H of a connection
/// is its session identifier.
pub fn exchange_hash(
    hash: HashAlg,
    transcript: &Transcript<'_>,
    client_value: &[u8],
    server_value: &[u8],
    k: &SharedSecret,
) -> Result<Secret> {
    // Fed to the hash piece by piece: K is never copied into a buffer.
    let mut hasher = hash.hasher();
    hasher.update_string(transcript.client_id)?;
    hasher.update_string(transcript.server_id)?;
    hasher.update_string(transcript.client_kexinit)?;
    hasher.update_string(transcript.server_kexinit)?;
    hasher.update_string(transcript.host_key)?;
    hasher.update_string(client_value)?;
    hasher.update_string(server_value)?;
    hasher.update(k.encoded());
    Ok(hasher.finish())
}

/// Which key of RFC 4253, section 7.2, to derive: the letter X of
/// `HASH(K || H || X || session_id)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyUse {
    /// "A": initial IV client to server.
    IvClientToServer,
    /// "B": initial IV server to client.
    IvServerToClient,
    /// "C": encryption key client to server.
    EncryptionClientToServer,
    /// "D": encryption key server to client.
    EncryptionServerToClient,
    /// "E": integrity key client to server.
    IntegrityClientToServer,
    /// "F": integrity key server to client.
    IntegrityServerToClient,
}

impl KeyUse {
    /// The letter, one byte.
    pub const fn letter(self) -> u8 {
        match self {
            Self::IvClientToServer => b'A',
            Self::IvServerToClient => b'B',
            Self::EncryptionClientToServer => b'C',
            Self::EncryptionServerToClient => b'D',
            Self::IntegrityClientToServer => b'E',
            Self::IntegrityServerToClient => b'F',
        }
    }
}

/// The key derivation of RFC 4253, section 7.2:
///
/// ```text
/// K1 = HASH(K || H || X || session_id)
/// K2 = HASH(K || H || K1)
/// K3 = HASH(K || H || K1 || K2)
/// key = K1 || K2 || K3 || ...   (the first `len` bytes)
/// ```
///
/// `k` is K already encoded as its method says ([`SharedSecret::encoded`]:
/// an `mpint`, or a `string` for the hybrid), `h` the exchange hash of
/// this key exchange, `session_id` the exchange hash of the first one,
/// without a length. `len` is 1 to [`MAX_DERIVED_KEY_LEN`].
///
/// The time taken depends on the lengths only.
///
/// A connection derives six keys from one K and H: [`KeyDeriver`] hashes
/// `K || H` once for all of them.
pub fn derive_key(
    hash: HashAlg,
    k: &[u8],
    h: &[u8],
    key_use: KeyUse,
    session_id: &[u8],
    len: usize,
) -> Result<Secret> {
    check_key_len(len)?;
    let mut start = hash.hasher();
    start.update(k);
    start.update(h);
    // One digest is enough for most keys; then nothing is copied.
    if len > hash.output_len() {
        let first = start.clone();
        Ok(finish_key(
            hash,
            first,
            Some(&start),
            key_use,
            session_id,
            len,
        ))
    } else {
        Ok(finish_key(hash, start, None, key_use, session_id, len))
    }
}

fn check_key_len(len: usize) -> Result<()> {
    if len == 0 || len > MAX_DERIVED_KEY_LEN {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!("a derived key has 1 to {MAX_DERIVED_KEY_LEN} bytes"),
        ));
    }
    Ok(())
}

/// K1 from `first`, a hash that has absorbed `K || H`, and K2, K3, ...
/// from copies of `prefix`, a hash in the same state. `prefix` may be
/// left out when one digest covers `len`.
fn finish_key(
    hash: HashAlg,
    mut first: Hasher,
    prefix: Option<&Hasher>,
    key_use: KeyUse,
    session_id: &[u8],
    len: usize,
) -> Secret {
    // Room for whole digests, so the vector never moves while it grows;
    // what lies past `len` is wiped with the rest when the key is dropped.
    let digest = hash.output_len();
    let mut key = Vec::with_capacity(len.div_ceil(digest).saturating_mul(digest));
    first.update(&[key_use.letter()]);
    first.update(session_id);
    first.finish_into(&mut key);
    if let Some(prefix) = prefix {
        while key.len() < len {
            let mut next = prefix.clone();
            next.update(&key);
            next.finish_into(&mut key);
        }
    }
    key.truncate(len);
    Secret::new(key)
}

/// The key derivation of RFC 4253, section 7.2, for one K and H: what
/// [`derive_key`] computes, for the six keys of a key exchange.
///
/// Every hash of the derivation starts with `K || H`. This value holds the
/// hash after those bytes and every key continues from a copy, so they are
/// compressed once and not once per hash: with SHA-256 and a K of 32 bytes
/// that is one block of two for each key of up to 32 bytes.
///
/// Secret: the state has absorbed K. It is wiped on drop, as every copy
/// made from it is.
#[derive(Debug)]
pub struct KeyDeriver {
    hash: HashAlg,
    prefix: Hasher,
}

impl KeyDeriver {
    /// For `k`, K as its method encoded it ([`SharedSecret::encoded`]),
    /// and `h`, the exchange hash of this key exchange.
    pub fn new(hash: HashAlg, k: &[u8], h: &[u8]) -> Self {
        let mut prefix = hash.hasher();
        prefix.update(k);
        prefix.update(h);
        Self { hash, prefix }
    }

    /// The key for `key_use`, `len` bytes (1 to [`MAX_DERIVED_KEY_LEN`]).
    /// `session_id` is the exchange hash of the first key exchange of the
    /// connection, without a length. The time taken depends on the
    /// lengths only.
    pub fn derive(&self, key_use: KeyUse, session_id: &[u8], len: usize) -> Result<Secret> {
        check_key_len(len)?;
        let first = self.prefix.clone();
        Ok(finish_key(
            self.hash,
            first,
            Some(&self.prefix),
            key_use,
            session_id,
            len,
        ))
    }
}
