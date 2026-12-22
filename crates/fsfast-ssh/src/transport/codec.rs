//! The binary packet protocol (RFC 4253, section 6) for one direction:
//! [`Sealer`] turns a payload into a packet on the wire, [`Opener`] turns
//! bytes from the wire back into a payload. Both work in place in the
//! caller's buffer and allocate nothing per packet.
//!
//! The forms a packet takes:
//!
//! * no cipher (before the first `SSH_MSG_NEWKEYS`): everything in clear,
//!   no MAC, padded to 8 bytes;
//! * `aes128-gcm@openssh.com`, `aes256-gcm@openssh.com` (RFC 5647 as
//!   OpenSSH's `PROTOCOL`, section 1.6, negotiates it): the length in
//!   clear as associated data, a 16-byte tag;
//! * `chacha20-poly1305@openssh.com` (OpenSSH's
//!   `PROTOCOL.chacha20poly1305`): the length encrypted with a key of its
//!   own, a 16-byte tag, the sequence number as nonce;
//! * `aes128-ctr`, `aes192-ctr`, `aes256-ctr` (RFC 4344) with
//!   `hmac-sha2-256` or `hmac-sha2-512` (RFC 6668): the whole packet
//!   encrypted, the MAC over the plaintext; or with the
//!   `-etm@openssh.com` forms (OpenSSH's `PROTOCOL`, section 1.5): the
//!   length in clear, the MAC over the ciphertext.
//!
//! What is secret: the keys, which live inside aws-lc (wiped when freed),
//! and the counters derived from the initial IV, which this module wipes
//! on drop. Packet lengths are public (they are visible on the wire or
//! follow from it). Tags are compared in constant time.
//!
//! The transport uses these types itself; they are public so that a test
//! or a benchmark can drive one direction with known keys.

use std::ops::Range;

use aws_lc_rs::aead::{self, Aad, LessSafeKey, Nonce, UnboundKey, chacha20_poly1305_openssh};
use aws_lc_rs::cipher::{self, EncryptingKey, EncryptionContext, UnboundCipherKey};
use aws_lc_rs::hmac;
use aws_lc_rs::iv::FixedLength;
use subtle::ConstantTimeEq;
use zeroize::Zeroize;

use super::error::{TransportResult, crypto, integrity, protocol, usage};

/// The bytes in front of the payload: `uint32 packet_length` and `byte
/// padding_length`.
pub const HEADER_LEN: usize = 5;

/// The most bytes [`Sealer::seal`] appends after the payload: padding of
/// at most one block and three bytes, and the longest MAC (64 bytes).
pub const MAX_TRAILER_LEN: usize = 19 + 64;

/// The tag of the AEAD ciphers, in bytes.
pub const AEAD_TAG_LEN: usize = 16;

/// The smallest `packet_length` a packet can have: the padding length
/// byte, one byte of payload and four bytes of padding.
pub const MIN_PACKET_LENGTH: u32 = 6;

/// An encryption algorithm of `SSH_MSG_KEXINIT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cipher {
    /// `aes128-gcm@openssh.com`.
    Aes128Gcm,
    /// `aes256-gcm@openssh.com`.
    Aes256Gcm,
    /// `chacha20-poly1305@openssh.com`.
    ChaCha20Poly1305,
    /// `aes128-ctr`.
    Aes128Ctr,
    /// `aes192-ctr`.
    Aes192Ctr,
    /// `aes256-ctr`.
    Aes256Ctr,
}

impl Cipher {
    /// Every cipher, in the order they are offered by default: the AEAD
    /// ciphers first (one pass for encryption and integrity), AES-GCM
    /// before ChaCha20-Poly1305 because aws-lc has AES in hardware on the
    /// machines we run on. This is the order of today's `fsfast-sftp`.
    pub const ALL: [Self; 6] = [
        Self::Aes128Gcm,
        Self::Aes256Gcm,
        Self::ChaCha20Poly1305,
        Self::Aes128Ctr,
        Self::Aes192Ctr,
        Self::Aes256Ctr,
    ];

    /// The name in `SSH_MSG_KEXINIT`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Aes128Gcm => "aes128-gcm@openssh.com",
            Self::Aes256Gcm => "aes256-gcm@openssh.com",
            Self::ChaCha20Poly1305 => "chacha20-poly1305@openssh.com",
            Self::Aes128Ctr => "aes128-ctr",
            Self::Aes192Ctr => "aes192-ctr",
            Self::Aes256Ctr => "aes256-ctr",
        }
    }

    /// The cipher with exactly this name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.name() == name)
    }

    /// The length of the encryption key in bytes. For
    /// `chacha20-poly1305@openssh.com` it is 64: two ChaCha20 keys.
    pub const fn key_len(self) -> usize {
        match self {
            Self::Aes128Gcm | Self::Aes128Ctr => 16,
            Self::Aes192Ctr => 24,
            Self::Aes256Gcm | Self::Aes256Ctr => 32,
            Self::ChaCha20Poly1305 => 64,
        }
    }

    /// The length of the initial IV taken from the key exchange: 12 for
    /// AES-GCM (RFC 5647, section 5.1), 16 for AES-CTR, none for
    /// ChaCha20-Poly1305, whose nonce is the sequence number.
    pub const fn iv_len(self) -> usize {
        match self {
            Self::Aes128Gcm | Self::Aes256Gcm => 12,
            Self::ChaCha20Poly1305 => 0,
            Self::Aes128Ctr | Self::Aes192Ctr | Self::Aes256Ctr => 16,
        }
    }

    /// The size packets are padded to: 16 for AES, 8 for ChaCha20-Poly1305
    /// (RFC 4253, section 6: the padding rule holds for stream ciphers
    /// too).
    pub const fn block_len(self) -> usize {
        match self {
            Self::ChaCha20Poly1305 => 8,
            _ => 16,
        }
    }

    /// Whether the cipher authenticates by itself, so that no MAC is
    /// negotiated or used.
    pub const fn is_aead(self) -> bool {
        matches!(
            self,
            Self::Aes128Gcm | Self::Aes256Gcm | Self::ChaCha20Poly1305
        )
    }
}

/// A MAC algorithm of `SSH_MSG_KEXINIT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mac {
    /// `hmac-sha2-512-etm@openssh.com`.
    HmacSha512Etm,
    /// `hmac-sha2-256-etm@openssh.com`.
    HmacSha256Etm,
    /// `hmac-sha2-512`.
    HmacSha512,
    /// `hmac-sha2-256`.
    HmacSha256,
}

impl Mac {
    /// Every MAC, in the order they are offered by default (russh's
    /// default, which today's `fsfast-sftp` uses).
    pub const ALL: [Self; 4] = [
        Self::HmacSha512Etm,
        Self::HmacSha256Etm,
        Self::HmacSha512,
        Self::HmacSha256,
    ];

    /// The name in `SSH_MSG_KEXINIT`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::HmacSha512Etm => "hmac-sha2-512-etm@openssh.com",
            Self::HmacSha256Etm => "hmac-sha2-256-etm@openssh.com",
            Self::HmacSha512 => "hmac-sha2-512",
            Self::HmacSha256 => "hmac-sha2-256",
        }
    }

    /// The MAC with exactly this name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.name() == name)
    }

    /// The length of the key, which is also the length of the tag: 32 or
    /// 64 bytes (RFC 6668, section 2).
    pub const fn key_len(self) -> usize {
        match self {
            Self::HmacSha512Etm | Self::HmacSha512 => 64,
            Self::HmacSha256Etm | Self::HmacSha256 => 32,
        }
    }

    /// The length of the tag on each packet. Never truncated.
    pub const fn tag_len(self) -> usize {
        self.key_len()
    }

    /// Whether the MAC is computed over the ciphertext with the length in
    /// clear (OpenSSH's `PROTOCOL`, section 1.5).
    pub const fn is_etm(self) -> bool {
        matches!(self, Self::HmacSha512Etm | Self::HmacSha256Etm)
    }

    fn algorithm(self) -> hmac::Algorithm {
        match self {
            Self::HmacSha512Etm | Self::HmacSha512 => hmac::HMAC_SHA512,
            Self::HmacSha256Etm | Self::HmacSha256 => hmac::HMAC_SHA256,
        }
    }
}

/// AES in counter mode with the counter X of RFC 4344, section 4: a
/// 128-bit big-endian number that starts as the initial IV and goes up by
/// one per block, from packet to packet, wrapping at 2^128.
struct Ctr {
    key: EncryptingKey,
    /// X. Derived from the key exchange; wiped on drop.
    counter: u128,
}

impl Ctr {
    fn new(cipher: Cipher, key: &[u8], iv: &[u8]) -> TransportResult<Self> {
        let algorithm = match cipher {
            Cipher::Aes128Ctr => &cipher::AES_128,
            Cipher::Aes192Ctr => &cipher::AES_192,
            _ => &cipher::AES_256,
        };
        let key = UnboundCipherKey::new(algorithm, key)
            .and_then(EncryptingKey::ctr)
            .map_err(|_| usage("the AES-CTR key has the wrong length"))?;
        let iv: [u8; 16] = iv
            .try_into()
            .map_err(|_| usage("the AES-CTR initial IV has 16 bytes"))?;
        Ok(Self {
            key,
            counter: u128::from_be_bytes(iv),
        })
    }

    /// XORs the keystream onto `data`, whose length is a multiple of 16
    /// (every caller has checked the packet length against the block
    /// size). Encryption and decryption are the same operation.
    fn apply(&mut self, data: &mut [u8]) -> TransportResult<()> {
        if !data.len().is_multiple_of(16) {
            return Err(crypto("AES-CTR input is not a whole number of blocks"));
        }
        let context = EncryptionContext::Iv128(FixedLength::from(self.counter.to_be_bytes()));
        self.key
            .less_safe_encrypt(data, context)
            .map_err(|_| crypto("AES-CTR failed"))?;
        // usize to u128 never truncates.
        self.counter = self.counter.wrapping_add((data.len() / 16) as u128);
        Ok(())
    }
}

impl Drop for Ctr {
    fn drop(&mut self) {
        self.counter.zeroize();
    }
}

/// AES-GCM with the nonce of RFC 5647, section 7.1: four fixed bytes and
/// an invocation counter of eight bytes that goes up by one per packet
/// without carrying into the fixed bytes.
struct Gcm {
    key: LessSafeKey,
    fixed: [u8; 4],
    invocation: u64,
}

impl Gcm {
    fn new(cipher: Cipher, key: &[u8], iv: &[u8]) -> TransportResult<Self> {
        let algorithm = match cipher {
            Cipher::Aes128Gcm => &aead::AES_128_GCM,
            _ => &aead::AES_256_GCM,
        };
        let key = UnboundKey::new(algorithm, key)
            .map_err(|_| usage("the AES-GCM key has the wrong length"))?;
        let (fixed, invocation) = iv
            .split_first_chunk::<4>()
            .and_then(|(fixed, rest)| Some((*fixed, <[u8; 8]>::try_from(rest).ok()?)))
            .ok_or_else(|| usage("the AES-GCM initial IV has 12 bytes"))?;
        Ok(Self {
            key: LessSafeKey::new(key),
            fixed,
            invocation: u64::from_be_bytes(invocation),
        })
    }

    /// The nonce of this packet; the counter moves on.
    fn next_nonce(&mut self) -> Nonce {
        let mut nonce = [0u8; 12];
        let (fixed, counter) = nonce.split_at_mut(4);
        fixed.copy_from_slice(&self.fixed);
        counter.copy_from_slice(&self.invocation.to_be_bytes());
        self.invocation = self.invocation.wrapping_add(1);
        Nonce::assume_unique_for_key(nonce)
    }
}

impl Drop for Gcm {
    fn drop(&mut self) {
        self.fixed.zeroize();
        self.invocation.zeroize();
    }
}

fn check_keys(
    cipher: Cipher,
    mac: Option<Mac>,
    key: &[u8],
    iv: &[u8],
    mac_key: &[u8],
) -> TransportResult<()> {
    if key.len() != cipher.key_len() || iv.len() != cipher.iv_len() {
        return Err(usage("the key or the IV has the wrong length"));
    }
    match (cipher.is_aead(), mac) {
        (true, _) => Ok(()),
        (false, Some(mac)) if mac_key.len() == mac.key_len() => Ok(()),
        (false, Some(_)) => Err(usage("the MAC key has the wrong length")),
        (false, None) => Err(usage("an AES-CTR cipher needs a MAC")),
    }
}

/// HMAC over the sequence number and up to two more pieces, without
/// joining them in a buffer.
fn hmac_tag(key: &hmac::Key, sequence: u32, first: &[u8], second: &[u8]) -> hmac::Tag {
    let mut context = hmac::Context::with_key(key);
    context.update(&sequence.to_be_bytes());
    context.update(first);
    context.update(second);
    context.sign()
}

enum SealState {
    Clear,
    Gcm(Gcm),
    ChaCha(chacha20_poly1305_openssh::SealingKey),
    Ctr {
        ctr: Box<Ctr>,
        // Boxed, both: the AES key schedule and the two hash states of
        // an HMAC key are far larger than the other variants.
        mac: Box<hmac::Key>,
        etm: bool,
    },
}

/// The sending side of one direction: pads, authenticates and encrypts
/// packets in place.
pub struct Sealer {
    state: SealState,
}

impl std::fmt::Debug for Sealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sealer")
    }
}

impl Sealer {
    /// The form before the first `SSH_MSG_NEWKEYS`: no cipher, no MAC.
    pub fn clear() -> Self {
        Self {
            state: SealState::Clear,
        }
    }

    /// For `cipher` with the encryption key `key` and the initial IV `iv`
    /// (their lengths are [`Cipher::key_len`] and [`Cipher::iv_len`]). An
    /// AES-CTR cipher needs `mac` and `mac_key` ([`Mac::key_len`] bytes);
    /// an AEAD cipher ignores both.
    pub fn new(
        cipher: Cipher,
        mac: Option<Mac>,
        key: &[u8],
        iv: &[u8],
        mac_key: &[u8],
    ) -> TransportResult<Self> {
        check_keys(cipher, mac, key, iv, mac_key)?;
        let state = match (cipher, mac) {
            (Cipher::Aes128Gcm | Cipher::Aes256Gcm, _) => {
                SealState::Gcm(Gcm::new(cipher, key, iv)?)
            }
            (Cipher::ChaCha20Poly1305, _) => {
                let key: &[u8; 64] = key
                    .try_into()
                    .map_err(|_| usage("the ChaCha20-Poly1305 key has 64 bytes"))?;
                SealState::ChaCha(chacha20_poly1305_openssh::SealingKey::new(key))
            }
            (_, Some(mac)) => SealState::Ctr {
                ctr: Box::new(Ctr::new(cipher, key, iv)?),
                mac: Box::new(hmac::Key::new(mac.algorithm(), mac_key)),
                etm: mac.is_etm(),
            },
            (_, None) => return Err(usage("an AES-CTR cipher needs a MAC")),
        };
        Ok(Self { state })
    }

    /// Whether packets are encrypted (false only before the first
    /// `SSH_MSG_NEWKEYS`).
    pub fn is_encrypted(&self) -> bool {
        !matches!(self.state, SealState::Clear)
    }

    fn block_len(&self) -> usize {
        match self.state {
            SealState::Clear | SealState::ChaCha(_) => 8,
            SealState::Gcm(_) | SealState::Ctr { .. } => 16,
        }
    }

    /// Whether the length field is outside the padded and encrypted part
    /// (AES-GCM, ChaCha20-Poly1305 and the encrypt-then-MAC forms).
    fn length_outside(&self) -> bool {
        match self.state {
            SealState::Clear => false,
            SealState::Gcm(_) | SealState::ChaCha(_) => true,
            SealState::Ctr { etm, .. } => etm,
        }
    }

    /// The number of padding bytes a payload of `payload_len` bytes gets:
    /// the fewest, at least four, that fill the block (RFC 4253, section
    /// 6). 4 to 19 with a block of 16, 4 to 11 with a block of 8.
    pub fn padding_len(&self, payload_len: usize) -> usize {
        let block = self.block_len();
        let counted = if self.length_outside() { 1 } else { HEADER_LEN };
        let partial = counted.wrapping_add(payload_len) % block;
        let padding = block - partial;
        if padding < 4 {
            padding + block
        } else {
            padding
        }
    }

    /// Finishes one packet in place.
    ///
    /// On entry `out[start..]` holds [`HEADER_LEN`] bytes of any value
    /// and then the payload (compressed already, if compression is on).
    /// `padding` is what goes after the payload: exactly
    /// [`Self::padding_len`] bytes, random once encryption is on. On
    /// return `out[start..]` is the packet as it goes on the wire, MAC or
    /// tag included. `sequence` is the sequence number of this packet in
    /// its direction.
    ///
    /// The payload is touched once: encrypted where it lies. One
    /// allocation happens only if `out` has to grow; reserve
    /// [`MAX_TRAILER_LEN`] bytes after the payload to avoid it.
    pub fn seal(
        &mut self,
        out: &mut Vec<u8>,
        start: usize,
        sequence: u32,
        padding: &[u8],
    ) -> TransportResult<()> {
        let payload_len = out
            .len()
            .checked_sub(start)
            .and_then(|n| n.checked_sub(HEADER_LEN))
            .filter(|n| *n > 0)
            .ok_or_else(|| usage("a packet needs a header and a payload"))?;
        if padding.len() != self.padding_len(payload_len) {
            return Err(usage("wrong number of padding bytes"));
        }
        let packet_length = u32::try_from(1 + payload_len + padding.len())
            .map_err(|_| usage("the payload is too long for a packet"))?;
        // u8: padding_len() is at most 19.
        let padding_length = padding.len() as u8;
        out.extend_from_slice(padding);
        let internal = || crypto("packet buffer has an unexpected shape");
        let packet = out.get_mut(start..).ok_or_else(internal)?;
        {
            let (length, body) = packet.split_first_chunk_mut::<4>().ok_or_else(internal)?;
            *length = packet_length.to_be_bytes();
            *body.first_mut().ok_or_else(internal)? = padding_length;
        }
        match &mut self.state {
            SealState::Clear => {}
            SealState::Gcm(gcm) => {
                let (length, body) = packet.split_first_chunk_mut::<4>().ok_or_else(internal)?;
                let nonce = gcm.next_nonce();
                let tag = gcm
                    .key
                    .seal_in_place_separate_tag(nonce, Aad::from(*length), body)
                    .map_err(|_| crypto("AES-GCM sealing failed"))?;
                out.extend_from_slice(tag.as_ref());
            }
            SealState::ChaCha(key) => {
                let mut tag = [0u8; AEAD_TAG_LEN];
                key.seal_in_place(sequence, packet, &mut tag);
                out.extend_from_slice(&tag);
            }
            SealState::Ctr {
                ctr,
                mac,
                etm: false,
            } => {
                // RFC 4253, 6.4: MAC over the unencrypted packet, then
                // the whole packet is encrypted.
                let tag = hmac_tag(mac, sequence, packet, &[]);
                ctr.apply(packet)?;
                out.extend_from_slice(tag.as_ref());
            }
            SealState::Ctr {
                ctr,
                mac,
                etm: true,
            } => {
                // OpenSSH PROTOCOL 1.5: the length stays in clear, the
                // MAC is over the length and the ciphertext.
                let (length, body) = packet.split_first_chunk_mut::<4>().ok_or_else(internal)?;
                ctr.apply(body)?;
                let tag = hmac_tag(mac, sequence, length, body);
                out.extend_from_slice(tag.as_ref());
            }
        }
        Ok(())
    }
}

enum OpenState {
    Clear,
    Gcm(Gcm),
    ChaCha(chacha20_poly1305_openssh::OpeningKey),
    Ctr {
        ctr: Box<Ctr>,
        mac: Box<hmac::Key>,
        tag_len: usize,
        etm: bool,
    },
}

/// What [`Opener::open`] found at the front of the buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opened {
    /// The packet is not complete: this many bytes are needed in all,
    /// counted from the front of the buffer (always more than it holds).
    NeedMore(usize),
    /// One packet was authenticated and decrypted where it lay.
    Packet {
        /// The bytes the packet took on the wire, MAC included: the next
        /// packet starts here.
        wire_len: usize,
        /// Where the payload is, as a range of the buffer.
        payload: Range<usize>,
    },
}

/// The receiving side of one direction: checks the length, authenticates
/// and decrypts packets in place.
pub struct Opener {
    state: OpenState,
    /// The `packet_length` of the packet at the front of the buffer, once
    /// it has been read. For AES-CTR without encrypt-then-MAC it also
    /// says that the first block is decrypted already.
    pending: Option<u32>,
}

impl std::fmt::Debug for Opener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Opener")
    }
}

impl Opener {
    /// The form before the first `SSH_MSG_NEWKEYS`: no cipher, no MAC.
    pub fn clear() -> Self {
        Self {
            state: OpenState::Clear,
            pending: None,
        }
    }

    /// As [`Sealer::new`], for the receiving side.
    pub fn new(
        cipher: Cipher,
        mac: Option<Mac>,
        key: &[u8],
        iv: &[u8],
        mac_key: &[u8],
    ) -> TransportResult<Self> {
        check_keys(cipher, mac, key, iv, mac_key)?;
        let state = match (cipher, mac) {
            (Cipher::Aes128Gcm | Cipher::Aes256Gcm, _) => {
                OpenState::Gcm(Gcm::new(cipher, key, iv)?)
            }
            (Cipher::ChaCha20Poly1305, _) => {
                let key: &[u8; 64] = key
                    .try_into()
                    .map_err(|_| usage("the ChaCha20-Poly1305 key has 64 bytes"))?;
                OpenState::ChaCha(chacha20_poly1305_openssh::OpeningKey::new(key))
            }
            (_, Some(mac)) => OpenState::Ctr {
                ctr: Box::new(Ctr::new(cipher, key, iv)?),
                mac: Box::new(hmac::Key::new(mac.algorithm(), mac_key)),
                tag_len: mac.tag_len(),
                etm: mac.is_etm(),
            },
            (_, None) => return Err(usage("an AES-CTR cipher needs a MAC")),
        };
        Ok(Self {
            state,
            pending: None,
        })
    }

    /// Whether packets are encrypted.
    pub fn is_encrypted(&self) -> bool {
        !matches!(self.state, OpenState::Clear)
    }

    fn block_len(&self) -> u32 {
        match self.state {
            OpenState::Clear | OpenState::ChaCha(_) => 8,
            OpenState::Gcm(_) | OpenState::Ctr { .. } => 16,
        }
    }

    fn length_outside(&self) -> bool {
        match self.state {
            OpenState::Clear => false,
            OpenState::Gcm(_) | OpenState::ChaCha(_) => true,
            OpenState::Ctr { etm, .. } => etm,
        }
    }

    fn tag_len(&self) -> usize {
        match self.state {
            OpenState::Clear => 0,
            OpenState::Gcm(_) | OpenState::ChaCha(_) => AEAD_TAG_LEN,
            OpenState::Ctr { tag_len, .. } => tag_len,
        }
    }

    /// The bytes that must be present before the length can be read: one
    /// block when the length is encrypted with the packet, else four.
    fn length_needs(&self) -> usize {
        match self.state {
            OpenState::Ctr { etm: false, .. } => 16,
            _ => 4,
        }
    }

    /// The length is refused before anything is buffered or allocated for
    /// the packet (RFC 4253, section 6.1: "check that the packet length
    /// is reasonable"): at least [`MIN_PACKET_LENGTH`], at most
    /// `max_packet_length`, and the padded part a whole number of blocks.
    fn check_length(&self, packet_length: u32, max_packet_length: u32) -> TransportResult<()> {
        if packet_length < MIN_PACKET_LENGTH || packet_length > max_packet_length {
            return Err(protocol(format!(
                "packet length {packet_length} is outside {MIN_PACKET_LENGTH} to {max_packet_length}"
            )));
        }
        let padded = if self.length_outside() {
            packet_length
        } else {
            packet_length.wrapping_add(4)
        };
        if padded % self.block_len() != 0 {
            return Err(protocol(format!(
                "packet length {packet_length} is not a multiple of the block size"
            )));
        }
        Ok(())
    }

    /// Looks at the front of `buf`, the bytes received and not yet
    /// consumed. `sequence` is the sequence number the next packet of
    /// this direction has; `max_packet_length` bounds `packet_length`.
    ///
    /// Returns [`Opened::NeedMore`] until the whole packet is there. The
    /// call may decrypt the first block in place while it waits (AES-CTR
    /// without encrypt-then-MAC), so the caller must keep the bytes where
    /// they are between calls, or move them as a whole.
    ///
    /// An error is final: a bad length or padding is
    /// [`TransportErrorKind::Protocol`](super::TransportErrorKind::Protocol),
    /// a wrong MAC or tag
    /// [`TransportErrorKind::Integrity`](super::TransportErrorKind::Integrity).
    /// No payload byte is handed out before the MAC or tag has verified.
    pub fn open(
        &mut self,
        buf: &mut [u8],
        sequence: u32,
        max_packet_length: u32,
    ) -> TransportResult<Opened> {
        let internal = || crypto("packet buffer has an unexpected shape");
        let packet_length = match self.pending {
            Some(length) => length,
            None => {
                let needs = self.length_needs();
                let Some(front) = buf.get_mut(..needs) else {
                    return Ok(Opened::NeedMore(needs));
                };
                let length = match &mut self.state {
                    OpenState::ChaCha(key) => {
                        let encrypted: [u8; 4] = (&*front).try_into().map_err(|_| internal())?;
                        key.decrypt_packet_length(sequence, encrypted)
                    }
                    OpenState::Ctr {
                        ctr, etm: false, ..
                    } => {
                        ctr.apply(front)?;
                        *front.first_chunk::<4>().ok_or_else(internal)?
                    }
                    _ => *front.first_chunk::<4>().ok_or_else(internal)?,
                };
                let length = u32::from_be_bytes(length);
                self.check_length(length, max_packet_length)?;
                self.pending = Some(length);
                length
            }
        };
        // u32 to usize: the length is at most max_packet_length.
        let body_end = 4 + packet_length as usize;
        let wire_len = body_end + self.tag_len();
        let Some(packet) = buf.get_mut(..wire_len) else {
            return Ok(Opened::NeedMore(wire_len));
        };
        self.pending = None;
        let (packet, tag) = packet.split_at_mut_checked(body_end).ok_or_else(internal)?;
        let bad_tag = || integrity("a packet failed its integrity check");
        match &mut self.state {
            OpenState::Clear => {}
            OpenState::Gcm(gcm) => {
                let (length, body) = packet.split_first_chunk_mut::<4>().ok_or_else(internal)?;
                let nonce = gcm.next_nonce();
                gcm.key
                    .open_in_place_separate_tag(nonce, Aad::from(*length), tag, body)
                    .map_err(|_| bad_tag())?;
            }
            OpenState::ChaCha(key) => {
                let tag: &[u8; AEAD_TAG_LEN] = (&*tag).try_into().map_err(|_| internal())?;
                key.open_in_place(sequence, packet, tag)
                    .map_err(|_| bad_tag())?;
            }
            OpenState::Ctr {
                ctr,
                mac,
                etm: false,
                ..
            } => {
                // The first block was decrypted to learn the length.
                let rest = packet.get_mut(16..).ok_or_else(internal)?;
                ctr.apply(rest)?;
                let expected = hmac_tag(mac, sequence, packet, &[]);
                if !bool::from(expected.as_ref().ct_eq(tag)) {
                    return Err(bad_tag());
                }
            }
            OpenState::Ctr {
                ctr,
                mac,
                etm: true,
                ..
            } => {
                // Verified before anything is decrypted.
                let (length, body) = packet.split_first_chunk_mut::<4>().ok_or_else(internal)?;
                let expected = hmac_tag(mac, sequence, length, body);
                if !bool::from(expected.as_ref().ct_eq(tag)) {
                    return Err(bad_tag());
                }
                ctr.apply(body)?;
            }
        }
        let padding_length = usize::from(*packet.get(4).ok_or_else(internal)?);
        // packet_length = 1 + payload + padding, with at least one byte
        // of payload and four of padding.
        let payload_len = (packet_length as usize)
            .checked_sub(1 + padding_length)
            .filter(|n| *n > 0 && padding_length >= 4)
            .ok_or_else(|| protocol("padding length does not fit the packet"))?;
        Ok(Opened::Packet {
            wire_len,
            payload: HEADER_LEN..HEADER_LEN + payload_len,
        })
    }
}
