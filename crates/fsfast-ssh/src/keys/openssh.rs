//! OpenSSH's private key format (`PROTOCOL.key`): the decoded bytes between
//! the `-----BEGIN OPENSSH PRIVATE KEY-----` lines.

use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use super::{
    KeyAlgorithm, MAX_BCRYPT_ROUNDS, MAX_KDF_SALT_LEN, Material, PublicKey, crypt, der, printable,
};
use crate::wire::Reader;
use crate::{Error, ErrorKind, Result};

/// `AUTH_MAGIC`: the C string of the text with its terminating zero byte
/// (`sshkey.c` compares `sizeof(AUTH_MAGIC)` bytes).
const MAGIC: &[u8] = b"openssh-key-v1\0";

fn malformed(what: &str) -> Error {
    Error::new(ErrorKind::Malformed, format!("OpenSSH key file: {what}"))
}

/// How the private part is encrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    None,
    Ctr,
    Cbc,
    Gcm,
    ChaChaPoly,
}

/// A row of OpenSSH's cipher table (`cipher.c`): the lengths are public.
#[derive(Debug, Clone, Copy)]
struct Cipher {
    mode: Mode,
    /// The private part is padded to a multiple of this.
    block_len: usize,
    key_len: usize,
    /// Bytes of IV taken from the key derivation, after the key.
    iv_len: usize,
    /// Bytes of authentication tag that follow the encrypted string.
    tag_len: usize,
}

/// The cipher with this name, among those OpenSSH's `cipher_by_name` knows.
fn cipher_by_name(name: &[u8]) -> Result<Cipher> {
    let aes = |mode, key_len| Cipher {
        mode,
        block_len: crypt::AES_BLOCK_LEN,
        key_len,
        iv_len: if mode == Mode::Gcm {
            12
        } else {
            crypt::AES_BLOCK_LEN
        },
        tag_len: if mode == Mode::Gcm { crypt::TAG_LEN } else { 0 },
    };
    Ok(match name {
        b"none" => Cipher {
            mode: Mode::None,
            block_len: 8,
            key_len: 0,
            iv_len: 0,
            tag_len: 0,
        },
        b"aes128-ctr" => aes(Mode::Ctr, 16),
        b"aes192-ctr" => aes(Mode::Ctr, 24),
        b"aes256-ctr" => aes(Mode::Ctr, 32),
        b"aes128-cbc" => aes(Mode::Cbc, 16),
        b"aes192-cbc" => aes(Mode::Cbc, 24),
        b"aes256-cbc" => aes(Mode::Cbc, 32),
        b"aes128-gcm@openssh.com" => aes(Mode::Gcm, 16),
        b"aes256-gcm@openssh.com" => aes(Mode::Gcm, 32),
        b"chacha20-poly1305@openssh.com" => Cipher {
            mode: Mode::ChaChaPoly,
            block_len: 8,
            key_len: 64,
            iv_len: 0,
            tag_len: crypt::TAG_LEN,
        },
        // `3des-cbc` is the one name of OpenSSH's table that is missing:
        // aws-lc-rs has Triple DES only behind its `legacy-des` feature.
        other => {
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!(
                    "OpenSSH key file: the cipher {:?} is not supported",
                    printable(other)
                ),
            ));
        }
    })
}

/// The clear-text front of the file.
struct Header<'a> {
    cipher_name: &'a [u8],
    kdf_name: &'a [u8],
    kdf_options: &'a [u8],
    public: PublicKey,
    /// What follows the public key: the encrypted string and the tag.
    rest: Reader<'a>,
}

fn header(data: &[u8]) -> Result<Header<'_>> {
    let rest = data
        .strip_prefix(MAGIC)
        .ok_or_else(|| malformed("the data does not start with \"openssh-key-v1\""))?;
    let mut r = Reader::new(rest);
    let cipher_name = r.string()?;
    let kdf_name = r.string()?;
    let kdf_options = r.string()?;
    // OpenSSH refuses any other number of keys ("only one key supported at
    // present", sshkey.c), before reading a key.
    if r.u32()? != 1 {
        return Err(malformed("the number of keys is not 1"));
    }
    let public = PublicKey::from_blob(r.string()?)?;
    Ok(Header {
        cipher_name,
        kdf_name,
        kdf_options,
        public,
        rest: r,
    })
}

/// The public key, which is in clear text; nothing is decrypted and the
/// names of the cipher and the key derivation are not looked at (as in
/// OpenSSH's `sshkey_parse_private2_pubkey`).
pub(super) fn public_key(data: &[u8]) -> Result<PublicKey> {
    Ok(header(data)?.public)
}

/// Reads the key and its comment.
pub(super) fn parse(data: &[u8], passphrase: Option<&[u8]>) -> Result<(Material, String)> {
    let Header {
        cipher_name,
        kdf_name,
        kdf_options,
        public,
        rest: mut r,
    } = header(data)?;
    let cipher = cipher_by_name(cipher_name)?;
    let encrypted = r.string()?;
    let tag = r.take(cipher.tag_len)?;
    if !r.is_empty() {
        return Err(malformed("bytes after the private part"));
    }
    if encrypted.len() < cipher.block_len || encrypted.len() % cipher.block_len != 0 {
        return Err(malformed(
            "the private part is not a whole number of cipher blocks",
        ));
    }
    let mut plain = Zeroizing::new(encrypted.to_vec());
    match kdf_name {
        b"none" => {
            if cipher.mode != Mode::None {
                return Err(malformed("a cipher without a key derivation"));
            }
            if !kdf_options.is_empty() {
                return Err(malformed("options for the key derivation \"none\""));
            }
        }
        b"bcrypt" => {
            if cipher.mode == Mode::None {
                return Err(malformed("a key derivation without a cipher"));
            }
            let mut options = Reader::new(kdf_options);
            let salt = options.string()?;
            let rounds = options.u32()?;
            if !options.is_empty() {
                return Err(malformed("bytes after the bcrypt options"));
            }
            if salt.is_empty() || salt.len() > MAX_KDF_SALT_LEN {
                return Err(malformed("a bcrypt salt of an unreasonable length"));
            }
            if rounds == 0 {
                return Err(malformed("zero bcrypt rounds"));
            }
            if rounds > MAX_BCRYPT_ROUNDS {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    format!(
                        "OpenSSH key file: {rounds} bcrypt rounds, more than the {MAX_BCRYPT_ROUNDS} we are willing to compute"
                    ),
                ));
            }
            // OpenSSH treats an empty passphrase as none (and bcrypt_pbkdf
            // refuses one).
            let passphrase = passphrase.filter(|p| !p.is_empty()).ok_or_else(|| {
                Error::new(
                    ErrorKind::PassphraseRequired,
                    "the key file is encrypted and no passphrase was given",
                )
            })?;
            // The key, then the IV (sshkey.c: `key + keylen`).
            let mut key_iv = Zeroizing::new(vec![0u8; cipher.key_len + cipher.iv_len]);
            crate::bcrypt_pbkdf::bcrypt_pbkdf(passphrase, salt, rounds, &mut key_iv)?;
            let (key, iv) = key_iv
                .split_at_checked(cipher.key_len)
                .ok_or_else(|| malformed("key derivation output too short"))?;
            let wrong = |_| wrong_passphrase();
            match cipher.mode {
                Mode::None => {}
                Mode::Ctr => crypt::aes_ctr(key, iv, &mut plain)?,
                Mode::Cbc => crypt::aes_cbc(key, iv, &mut plain)?,
                // "an integrity error here indicates an incorrect
                // passphrase" (sshkey.c).
                Mode::Gcm => crypt::aes_gcm(key, iv, &mut plain, tag).map_err(wrong)?,
                Mode::ChaChaPoly => {
                    crypt::chacha20_poly1305(key, &mut plain, tag).map_err(wrong)?
                }
            }
        }
        other => {
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!(
                    "OpenSSH key file: the key derivation {:?} is not supported",
                    printable(other)
                ),
            ));
        }
    }
    private_part(&plain, &public, cipher.mode != Mode::None)
}

fn wrong_passphrase() -> Error {
    Error::new(
        ErrorKind::WrongPassphrase,
        "the passphrase does not decrypt the key file",
    )
}

/// Reads the decrypted list of private keys, which has one key.
fn private_part(plain: &[u8], public: &PublicKey, encrypted: bool) -> Result<(Material, String)> {
    let mut r = Reader::new(plain);
    let check1 = r.take(4)?;
    let check2 = r.take(4)?;
    // Compared without a branch on their bytes: after a wrong passphrase
    // they are still derived from the key.
    if !bool::from(check1.ct_eq(check2)) {
        return Err(if encrypted {
            wrong_passphrase()
        } else {
            malformed("the check integers differ")
        });
    }
    // The key type and the public parts are public: they are compared with
    // the clear-text public key below.
    let algorithm = public.algorithm();
    if r.string()? != algorithm.name().as_bytes() {
        return Err(malformed(
            "the private key is of another type than the public key",
        ));
    }
    let mismatch = || malformed("the private key does not match the public key");
    let (material, blob) = match (algorithm, algorithm.curve()) {
        (_, Some(curve)) => {
            if r.string()? != curve.identifier().as_bytes() {
                return Err(malformed("the curve does not match the key type"));
            }
            let point = r.string()?;
            let scalar = Zeroizing::new(r.mpint()?.to_vec());
            let blob = super::ecdsa_blob(curve, point)?;
            let material = Material::Ecdsa {
                curve,
                scalar,
                point: Some(point.to_vec()),
            };
            (material, blob)
        }
        (KeyAlgorithm::Rsa, _) => {
            let n = r.mpint()?;
            let e = r.mpint()?;
            let d = r.mpint()?;
            let iqmp = r.mpint()?;
            let p = r.mpint()?;
            let q = r.mpint()?;
            let blob = super::rsa_blob(e, n)?;
            if blob != public.blob() {
                return Err(mismatch());
            }
            // Before any arithmetic on the secret numbers.
            super::check_rsa_modulus(n)?;
            let der = rsa_private_key_der(n, e, d, p, q, iqmp)?;
            let material = Material::Rsa {
                der,
                n: n.to_vec(),
                e: e.to_vec(),
            };
            (material, blob)
        }
        _ => {
            let public_bytes: [u8; 32] = r
                .string()?
                .try_into()
                .map_err(|_| malformed("an Ed25519 public key that is not 32 bytes"))?;
            // The private key is the seed followed by the public key
            // (SSH-AGENT, 3.2.3: "the 64 byte private key ... the 32 byte
            // seed followed by the 32 byte public key").
            let (seed, copy) = r
                .string()?
                .split_first_chunk::<32>()
                .ok_or_else(|| malformed("an Ed25519 private key that is not 64 bytes"))?;
            if copy.len() != 32 || !bool::from(copy.ct_eq(&public_bytes)) {
                return Err(mismatch());
            }
            let material = Material::Ed25519 {
                seed: Zeroizing::new(*seed),
                public: Some(public_bytes),
            };
            (material, super::ed25519_blob(&public_bytes)?)
        }
    };
    let comment = String::from_utf8_lossy(r.string()?).into_owned();
    // The padding is the bytes 1, 2, 3, ... (OpenSSH's
    // private2_check_padding compares with `i & 0xff`). Every byte is
    // looked at before the verdict.
    let mut difference = 0u8;
    let mut expected = 0u8;
    for byte in r.rest() {
        expected = expected.wrapping_add(1);
        difference |= byte ^ expected;
    }
    if difference != 0 {
        return Err(malformed("the padding is not the bytes 1, 2, 3, ..."));
    }
    if blob != public.blob() {
        return Err(mismatch());
    }
    Ok((material, comment))
}

/// The DER of PKCS#1's `RSAPrivateKey` (RFC 8017, appendix A.1.2), which is
/// what aws-lc-rs loads, from the numbers OpenSSH's format has. Its two
/// exponents d mod (p-1) and d mod (q-1) are not in the file and are
/// computed here; OpenSSH's `iqmp` is the coefficient q^-1 mod p. All but
/// `n` and `e` are secret.
fn rsa_private_key_der(
    n: &[u8],
    e: &[u8],
    d: &[u8],
    p: &[u8],
    q: &[u8],
    iqmp: &[u8],
) -> Result<Zeroizing<Vec<u8>>> {
    // The division refuses a prime that is not greater than 1 and operands
    // over 2048 bytes as invalid input; here they come from the file, so
    // the file is malformed. (For an encrypted file too: the check
    // integers agreed, so the passphrase was the right one.) Which of the
    // two it was is all the error tells about the numbers.
    let reduce = |prime: &[u8]| {
        crate::bignum::reduce_mod_minus_one(d, prime)
            .map(Zeroizing::new)
            .map_err(|_| malformed("an RSA private key with numbers that cannot be a key's"))
    };
    let exponent1 = reduce(p)?;
    let exponent2 = reduce(q)?;
    let mut fields = Zeroizing::new(Vec::with_capacity(n.len() * 5 + 64));
    der::put_unsigned(&mut fields, &[0]);
    for number in [n, e, d, p, q, &exponent1, &exponent2, iqmp] {
        der::put_unsigned(&mut fields, number);
    }
    let mut out = Zeroizing::new(Vec::with_capacity(fields.len() + 8));
    der::put(&mut out, der::SEQUENCE, &fields);
    Ok(out)
}
