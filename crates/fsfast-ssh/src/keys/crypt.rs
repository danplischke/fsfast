//! The symmetric decryption of key files, on top of aws-lc-rs, and the two
//! key derivations that are a few lines each (OpenSSL's `EVP_BytesToKey`
//! and PBKDF2 through aws-lc-rs).
//!
//! Keys, IVs taken from a key derivation and plaintexts are secret and are
//! held in buffers that are wiped on drop. Ciphertexts, salts, IVs written
//! in the file and all lengths are public.

use std::num::NonZeroU32;

use aws_lc_rs::aead::{
    self, AES_128_GCM, AES_256_GCM, Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey,
    chacha20_poly1305_openssh,
};
use aws_lc_rs::cipher::{
    AES_128, AES_192, AES_256, DecryptingKey, DecryptionContext, PaddedBlockDecryptingKey,
    UnboundCipherKey,
};
use aws_lc_rs::iv::FixedLength;
use aws_lc_rs::pbkdf2;
use md5::{Digest, Md5};
use zeroize::{Zeroize, Zeroizing};

use crate::{Error, ErrorKind, Result};

/// The block length of AES, and the length of its IV in CBC and CTR mode.
pub(crate) const AES_BLOCK_LEN: usize = 16;

/// The length of the tag of AES-GCM and of chacha20-poly1305.
pub(crate) const TAG_LEN: usize = 16;

fn crypto(what: &str) -> Error {
    Error::new(ErrorKind::Crypto, what)
}

/// The AES key of this length (16, 24 or 32 bytes).
fn aes_key(key: &[u8]) -> Result<UnboundCipherKey> {
    let algorithm = match key.len() {
        16 => &AES_128,
        24 => &AES_192,
        32 => &AES_256,
        _ => return Err(crypto("an AES key of an unknown length")),
    };
    UnboundCipherKey::new(algorithm, key).map_err(|_| crypto("the AES key was refused"))
}

fn iv_context(iv: &[u8]) -> Result<DecryptionContext> {
    let iv: &[u8; AES_BLOCK_LEN] = iv
        .try_into()
        .map_err(|_| crypto("an AES IV that is not 16 bytes"))?;
    Ok(DecryptionContext::Iv128(FixedLength::from(iv)))
}

/// AES in counter mode, in place. The counter is the whole IV, big-endian,
/// as in RFC 4344 and OpenSSH.
pub(crate) fn aes_ctr(key: &[u8], iv: &[u8], data: &mut [u8]) -> Result<()> {
    let key = DecryptingKey::ctr(aes_key(key)?).map_err(|_| crypto("AES-CTR setup failed"))?;
    key.decrypt(data, iv_context(iv)?)
        .map_err(|_| crypto("AES-CTR decryption failed"))?;
    Ok(())
}

/// AES in CBC mode without padding, in place: the data is whole blocks.
pub(crate) fn aes_cbc(key: &[u8], iv: &[u8], data: &mut [u8]) -> Result<()> {
    let key = DecryptingKey::cbc(aes_key(key)?).map_err(|_| crypto("AES-CBC setup failed"))?;
    key.decrypt(data, iv_context(iv)?)
        .map_err(|_| crypto("AES-CBC decryption failed"))?;
    Ok(())
}

/// AES in CBC mode with the padding of RFC 1423, 1.1, and PKCS#5 (each pad
/// byte is the number of pad bytes). An error means the data is not whole
/// blocks or the padding is wrong, which is what a wrong key gives; the
/// caller reports it as a wrong passphrase.
pub(crate) fn aes_cbc_padded(key: &[u8], iv: &[u8], data: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let key = PaddedBlockDecryptingKey::cbc_pkcs7(aes_key(key)?)
        .map_err(|_| crypto("AES-CBC setup failed"))?;
    let mut buffer = Zeroizing::new(data.to_vec());
    let len = key
        .decrypt(&mut buffer, iv_context(iv)?)
        .map_err(|_| crypto("AES-CBC decryption or padding check failed"))?
        .len();
    // The plaintext is the front of the buffer; the rest (the padding) is
    // wiped with it on drop.
    let mut plain = Zeroizing::new(Vec::with_capacity(len));
    plain.extend(buffer.iter().take(len));
    Ok(plain)
}

/// AES-GCM without associated data, in place. An error means the tag does
/// not verify.
pub(crate) fn aes_gcm(key: &[u8], nonce: &[u8], data: &mut [u8], tag: &[u8]) -> Result<()> {
    let algorithm = match key.len() {
        16 => &AES_128_GCM,
        32 => &AES_256_GCM,
        _ => return Err(crypto("an AES-GCM key of an unknown length")),
    };
    let key = LessSafeKey::new(
        UnboundKey::new(algorithm, key).map_err(|_| crypto("the AES-GCM key was refused"))?,
    );
    let nonce = Nonce::try_assume_unique_for_key(nonce)
        .map_err(|_| crypto("an AES-GCM nonce that is not 12 bytes"))?;
    key.open_in_place_separate_tag(nonce, Aad::empty(), tag, data)
        .map_err(|_| crypto("the AES-GCM tag does not verify"))?;
    Ok(())
}

/// `chacha20-poly1305@openssh.com` as OpenSSH applies it to a key file
/// (`sshkey.c` calls `cipher_crypt` with sequence number 0 and no
/// associated data), in place. `key` is 64 bytes: the first 32 are the key
/// of the data and of the tag; the other 32 (in the transport, the key of
/// the packet length) are unused. An error means the tag does not verify.
///
/// aws-lc-rs has no bare ChaCha20 and no bare Poly1305, so the two halves
/// are done with what it has:
///
/// * The tag is Poly1305 over the ciphertext, with the key taken from the
///   ChaCha20 block with counter 0. That is what
///   `chacha20_poly1305_openssh::OpeningKey::open_in_place` verifies over
///   everything it is given, so it is called on a copy for its verdict. Its
///   output is thrown away: it treats the first four bytes as a packet
///   length and decrypts the rest from the start of the key stream, which
///   is four bytes off for us.
/// * The data is XORed with the ChaCha20 key stream from the block with
///   counter 1, with the sequence number as nonce. For sequence number 0
///   the cipher state is the same as that of the ChaCha20 of RFC 8439 with
///   an all-zero nonce (the 64-bit counter and 64-bit nonce of the original
///   cipher, and the 32-bit counter and 96-bit nonce of the RFC, both fill
///   the last four words with 1, 0, 0, 0), and the AEAD of RFC 8439 encrypts
///   from that same block. So sealing the ciphertext with
///   `CHACHA20_POLY1305` and a zero nonce XORs it with the right key
///   stream, and the tag that sealing computes is ignored.
pub(crate) fn chacha20_poly1305(key: &[u8], data: &mut [u8], tag: &[u8]) -> Result<()> {
    let key: &[u8; chacha20_poly1305_openssh::KEY_LEN] = key
        .try_into()
        .map_err(|_| crypto("a chacha20-poly1305 key that is not 64 bytes"))?;
    let tag: &[u8; chacha20_poly1305_openssh::TAG_LEN] = tag
        .try_into()
        .map_err(|_| crypto("a chacha20-poly1305 tag that is not 16 bytes"))?;
    if data.len() < chacha20_poly1305_openssh::PACKET_LENGTH_LEN {
        // `open_in_place` needs the four bytes it takes for a length. Key
        // files are whole blocks of eight bytes, at least one.
        return Err(crypto("chacha20-poly1305 data shorter than four bytes"));
    }
    let mut scratch = Zeroizing::new(data.to_vec());
    chacha20_poly1305_openssh::OpeningKey::new(key)
        .open_in_place(0, &mut scratch, tag)
        .map_err(|_| crypto("the chacha20-poly1305 tag does not verify"))?;
    let (data_key, _) = key.split_at(32);
    let stream = LessSafeKey::new(
        UnboundKey::new(&CHACHA20_POLY1305, data_key)
            .map_err(|_| crypto("the chacha20 key was refused"))?,
    );
    // The tag of this sealing is not OpenSSH's tag; see above.
    let _unused_tag = stream
        .seal_in_place_separate_tag(
            Nonce::assume_unique_for_key([0; aead::NONCE_LEN]),
            Aad::empty(),
            data,
        )
        .map_err(|_| crypto("chacha20 decryption failed"))?;
    Ok(())
}

/// OpenSSL's `EVP_BytesToKey` with MD5 and one iteration: the key of a
/// legacy encrypted PEM file. The output is MD5(passphrase, salt), then
/// MD5(previous digest, passphrase, salt), and so on, cut to the length of
/// `out`. The behaviour is OpenSSL's (`crypto/evp/evp_key.c`); no
/// specification in the tree defines it.
pub(crate) fn bytes_to_key(passphrase: &[u8], salt: &[u8], out: &mut [u8]) {
    let mut previous = Zeroizing::new([0u8; 16]);
    for (i, chunk) in out.chunks_mut(16).enumerate() {
        let mut md5 = Md5::new();
        if i > 0 {
            md5.update(previous.as_slice());
        }
        md5.update(passphrase);
        md5.update(salt);
        let mut digest = md5.finalize();
        previous.copy_from_slice(&digest);
        digest.zeroize();
        for (o, d) in chunk.iter_mut().zip(previous.iter()) {
            *o = *d;
        }
    }
}

/// The pseudorandom function of PBKDF2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Prf {
    /// HMAC-SHA-1, the default of RFC 8018.
    HmacSha1,
    /// HMAC-SHA-256.
    HmacSha256,
}

/// PBKDF2 (RFC 8018, section 5.2).
pub(crate) fn pbkdf2(
    prf: Prf,
    passphrase: &[u8],
    salt: &[u8],
    iterations: NonZeroU32,
    out: &mut [u8],
) {
    let algorithm = match prf {
        Prf::HmacSha1 => pbkdf2::PBKDF2_HMAC_SHA1,
        Prf::HmacSha256 => pbkdf2::PBKDF2_HMAC_SHA256,
    };
    pbkdf2::derive(algorithm, iterations, salt, passphrase, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        super::super::pem::decode_hex(text).unwrap()
    }

    // spec: none
    // OpenSSL's EVP_BytesToKey; the expected key is what `openssl enc
    // -aes-256-cbc -md md5 -pass pass:fsfast-test -S 0102030405060708 -P`
    // prints (OpenSSL 4.1.1; tests/data/keys/README.md).
    #[test]
    fn bytes_to_key_matches_openssl() {
        let salt = hex("0102030405060708");
        let mut key = [0u8; 32];
        bytes_to_key(b"fsfast-test", &salt, &mut key);
        assert_eq!(key.to_vec(), hex(BYTES_TO_KEY_32));
        let mut key = [0u8; 16];
        bytes_to_key(b"fsfast-test", &salt, &mut key);
        assert_eq!(key.to_vec(), hex(BYTES_TO_KEY_32)[..16]);
    }
    const BYTES_TO_KEY_32: &str =
        "d7f8b4ad316600b499b2668fb43a8354b54db9706fde43a91f448991882a1f19";

    // spec: RFC8018:5.2:1
    // RFC 8018, 5.2 "PBKDF2"; the vectors are those of RFC 6070 (PBKDF2
    // with HMAC-SHA-1; that text is not in the tree) and, for HMAC-SHA-256,
    // the value `openssl kdf -keylen 32 -kdfopt digest:SHA256 -kdfopt
    // pass:fsfast-test -kdfopt hexsalt:0102030405060708 -kdfopt iter:2048
    // PBKDF2` prints (OpenSSL 4.1.1).
    #[test]
    fn pbkdf2_vectors() {
        let mut out = [0u8; 20];
        pbkdf2(
            Prf::HmacSha1,
            b"password",
            b"salt",
            NonZeroU32::new(2).unwrap(),
            &mut out,
        );
        assert_eq!(
            out.to_vec(),
            hex("ea6c014dc72d6f8ccd1ed92ace1d41f0d8de8957")
        );
        let mut out = [0u8; 32];
        pbkdf2(
            Prf::HmacSha256,
            b"fsfast-test",
            &hex("0102030405060708"),
            NonZeroU32::new(2048).unwrap(),
            &mut out,
        );
        assert_eq!(out.to_vec(), hex(PBKDF2_SHA256));
    }
    const PBKDF2_SHA256: &str = "61421edf7934e69db499eb3d8d4e864c398ef58b3c4cf13b226d9c238eb711b7";

    // spec: none
    // OpenSSH's use of chacha20-poly1305@openssh.com on a key file
    // (PROTOCOL.chacha20poly1305 with sequence number 0, no associated
    // data): a wrong tag and wrong lengths are errors. That the right tag
    // verifies and the data decrypts is proven against OpenSSH itself, by
    // the key file ssh-keygen encrypted with this cipher
    // (tests/keys_openssh.rs).
    #[test]
    fn chacha20_poly1305_tag_failures_are_errors() {
        let key = [7u8; 64];
        let mut data = [0u8; 16];
        let err = chacha20_poly1305(&key, &mut data, &[0u8; 16]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Crypto);
        assert!(chacha20_poly1305(&key[..32], &mut data, &[0u8; 16]).is_err());
        assert!(chacha20_poly1305(&key, &mut data[..3], &[0u8; 16]).is_err());
    }
}
