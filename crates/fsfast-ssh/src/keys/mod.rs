//! Private key files: reading them and signing with them.
//!
//! Nothing here opens a file: the input is the bytes of a key file and an
//! optional passphrase. The formats are
//!
//! * OpenSSH's own (`-----BEGIN OPENSSH PRIVATE KEY-----`, OpenSSH's
//!   `PROTOCOL.key`), unencrypted or encrypted with `bcrypt` and one of the
//!   AES-CTR, AES-CBC, AES-GCM ciphers or `chacha20-poly1305@openssh.com`;
//! * the PEM formats (RFC 7468): `RSA PRIVATE KEY` (PKCS#1), `EC PRIVATE
//!   KEY` (SEC1, RFC 5915), `PRIVATE KEY` (PKCS#8) and `ENCRYPTED PRIVATE
//!   KEY` (PKCS#8 with PBES2: PBKDF2 and AES-CBC), and the first two with
//!   the legacy encryption (`Proc-Type: 4,ENCRYPTED`, AES-CBC).
//!
//! The key types are `ssh-ed25519`, `ecdsa-sha2-nistp256`, `-nistp384`,
//! `-nistp521` and `ssh-rsa`.
//!
//! What is secret: the passphrase, the decoded text of a private key file,
//! everything derived from the passphrase, and the private parts of a key.
//! They live in buffers that are wiped on drop, and after loading only
//! inside aws-lc (which wipes what it frees). The one exception is an
//! `ssh-rsa` (SHA-1) signature, [`PrivateKey::sign_ssh_rsa_sha1`], which
//! aws-lc does not make: for the length of that call the numbers of the
//! RSA key are in buffers of ours, wiped when it returns. What is public: the kind of
//! file, the names of its cipher and key derivation, salts, IVs, round
//! counts, the public key, the comment and every length.

mod base64;
mod crypt;
mod der;
mod openssh;
mod pem;
mod pkcs;
mod rsa_sha1;
pub mod verify;

use std::fmt;

use aws_lc_rs::agreement;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::KeyPair as RsaKeyPair;
use aws_lc_rs::signature::{
    self, ECDSA_P256_SHA256_FIXED_SIGNING, ECDSA_P384_SHA384_FIXED_SIGNING,
    ECDSA_P521_SHA512_FIXED_SIGNING, EcdsaKeyPair, EcdsaSigningAlgorithm, Ed25519KeyPair,
    KeyPair as _,
};
use zeroize::Zeroizing;

use crate::wire::{self, Reader};
use crate::{Error, ErrorKind, Result};

/// The largest key file that is read, in bytes. OpenSSH refuses larger ones
/// too (`MAX_KEY_FILE_SIZE` in `authfile.c`). Every length inside a file is
/// checked against the bytes that are left, so this bounds them all.
pub const MAX_KEY_FILE_LEN: usize = 1024 * 1024;

/// The most `bcrypt_pbkdf` rounds a key file may ask for. `ssh-keygen`
/// writes 16 (24 since OpenSSH 9.4, `DEFAULT_ROUNDS` in `sshkey.c`) and
/// takes any number with `-a`; OpenSSH has no upper limit when reading. The
/// cost grows linearly with the number, and a file is not trusted to choose
/// how long we compute, so there is a limit: 64 times ssh-keygen's default
/// of 16.
pub const MAX_BCRYPT_ROUNDS: u32 = 1024;

/// The most PBKDF2 iterations an encrypted PKCS#8 file may ask for.
/// OpenSSL writes 2048 by default; current guidance for passwords is in the
/// hundreds of thousands.
pub const MAX_PBKDF2_ITERATIONS: u32 = 10_000_000;

/// The longest salt of a key derivation, in bytes. `ssh-keygen` writes 16
/// bytes, OpenSSL 8 or 16.
pub const MAX_KDF_SALT_LEN: usize = 64;

/// The smallest RSA modulus that is accepted, in bits. This is the limit of
/// aws-lc-rs, which does the signing (`rsa::KeyPair` takes 2048 to 8192
/// bits). OpenSSH's own minimum is lower: 1024 bits
/// (`SSH_RSA_MINIMUM_MODULUS_SIZE` in `sshkey.h`).
pub const MIN_RSA_MODULUS_BITS: usize = 2048;

/// The largest RSA modulus that is accepted, in bits (the limit of
/// aws-lc-rs; OpenSSH reads up to 16384 bits, `SSHBUF_MAX_BIGNUM`).
pub const MAX_RSA_MODULUS_BITS: usize = 8192;

/// The type of a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum KeyAlgorithm {
    /// `ssh-ed25519` (RFC 8709).
    Ed25519,
    /// `ecdsa-sha2-nistp256` (RFC 5656).
    EcdsaP256,
    /// `ecdsa-sha2-nistp384` (RFC 5656).
    EcdsaP384,
    /// `ecdsa-sha2-nistp521` (RFC 5656).
    EcdsaP521,
    /// `ssh-rsa` (RFC 4253); it signs as `rsa-sha2-256` or `rsa-sha2-512`
    /// (RFC 8332), and as `ssh-rsa` with SHA-1 only through
    /// [`PrivateKey::sign_ssh_rsa_sha1`].
    Rsa,
}

impl KeyAlgorithm {
    /// The public key format name: the first string of the public key blob.
    pub fn name(self) -> &'static str {
        match self {
            Self::Ed25519 => "ssh-ed25519",
            Self::EcdsaP256 => "ecdsa-sha2-nistp256",
            Self::EcdsaP384 => "ecdsa-sha2-nistp384",
            Self::EcdsaP521 => "ecdsa-sha2-nistp521",
            Self::Rsa => "ssh-rsa",
        }
    }

    /// The signature algorithm names [`PrivateKey::sign`] takes for a key
    /// of this type, the preferred one first. `ssh-rsa` (SHA-1) is not
    /// among them.
    pub fn signature_algorithms(self) -> &'static [&'static str] {
        match self {
            Self::Rsa => &["rsa-sha2-512", "rsa-sha2-256"],
            Self::Ed25519 => &["ssh-ed25519"],
            Self::EcdsaP256 => &["ecdsa-sha2-nistp256"],
            Self::EcdsaP384 => &["ecdsa-sha2-nistp384"],
            Self::EcdsaP521 => &["ecdsa-sha2-nistp521"],
        }
    }

    fn curve(self) -> Option<Curve> {
        match self {
            Self::EcdsaP256 => Some(Curve::P256),
            Self::EcdsaP384 => Some(Curve::P384),
            Self::EcdsaP521 => Some(Curve::P521),
            Self::Ed25519 | Self::Rsa => None,
        }
    }
}

/// One of the three curves of RFC 5656 that every implementation has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Curve {
    P256,
    P384,
    P521,
}

impl Curve {
    pub(crate) const ALL: [Self; 3] = [Self::P256, Self::P384, Self::P521];

    pub(crate) fn algorithm(self) -> KeyAlgorithm {
        match self {
            Self::P256 => KeyAlgorithm::EcdsaP256,
            Self::P384 => KeyAlgorithm::EcdsaP384,
            Self::P521 => KeyAlgorithm::EcdsaP521,
        }
    }

    /// The curve's identifier in RFC 5656, section 6.1.
    pub(crate) fn identifier(self) -> &'static str {
        match self {
            Self::P256 => "nistp256",
            Self::P384 => "nistp384",
            Self::P521 => "nistp521",
        }
    }

    /// The length of a field element and of a private scalar, in bytes.
    pub(crate) fn field_len(self) -> usize {
        match self {
            Self::P256 => 32,
            Self::P384 => 48,
            Self::P521 => 66,
        }
    }

    /// The signature algorithm: the hash is the one RFC 5656, section
    /// 6.2.1, gives the curve, and the output is r and s at fixed length.
    fn signing(self) -> &'static EcdsaSigningAlgorithm {
        match self {
            Self::P256 => &ECDSA_P256_SHA256_FIXED_SIGNING,
            Self::P384 => &ECDSA_P384_SHA384_FIXED_SIGNING,
            Self::P521 => &ECDSA_P521_SHA512_FIXED_SIGNING,
        }
    }

    fn agreement(self) -> &'static agreement::Algorithm {
        match self {
            Self::P256 => &agreement::ECDH_P256,
            Self::P384 => &agreement::ECDH_P384,
            Self::P521 => &agreement::ECDH_P521,
        }
    }
}

/// A byte string of a file, made safe to put in an error message: at most
/// 64 characters, anything but printable ASCII replaced.
pub(crate) fn printable(bytes: &[u8]) -> String {
    bytes
        .iter()
        .take(64)
        .map(|b| {
            if b.is_ascii_graphic() || *b == b' ' {
                char::from(*b)
            } else {
                '?'
            }
        })
        .collect()
}

fn malformed(what: &str) -> Error {
    Error::new(ErrorKind::Malformed, what)
}

/// The number of bits of a big-endian magnitude without leading zero bytes.
fn bit_len(magnitude: &[u8]) -> usize {
    let zeros = magnitude.iter().take_while(|b| **b == 0).count();
    let digits = magnitude.get(zeros..).unwrap_or_default();
    match digits.first() {
        // `leading_zeros` of a non-zero byte is at most 7.
        Some(first) => digits.len() * 8 - usize::try_from(first.leading_zeros()).unwrap_or(0),
        None => 0,
    }
}

/// Refuses an RSA modulus (public) outside the sizes we can sign with.
pub(crate) fn check_rsa_modulus(n: &[u8]) -> Result<()> {
    let bits = bit_len(n);
    if bits < MIN_RSA_MODULUS_BITS {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!(
                "RSA key of {bits} bits: keys below {MIN_RSA_MODULUS_BITS} bits are not supported"
            ),
        ));
    }
    if bits > MAX_RSA_MODULUS_BITS {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!(
                "RSA key of {bits} bits: keys above {MAX_RSA_MODULUS_BITS} bits are not supported"
            ),
        ));
    }
    Ok(())
}

/// A public key: its type and its blob in SSH wire form.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct PublicKey {
    algorithm: KeyAlgorithm,
    blob: Vec<u8>,
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PublicKey")
            .field("algorithm", &self.algorithm.name())
            .field("blob_len", &self.blob.len())
            .finish()
    }
}

impl PublicKey {
    /// Reads a public key blob: `string "ssh-ed25519", string key` (RFC
    /// 8709, section 4), `string "ecdsa-sha2-[identifier]", string
    /// [identifier], string Q` (RFC 5656, section 3.1) or `string
    /// "ssh-rsa", mpint e, mpint n` (RFC 4253, section 6.6). Other key
    /// types, certificates included, are `Unsupported`.
    pub fn from_blob(blob: &[u8]) -> Result<Self> {
        let mut r = Reader::new(blob);
        let name = r.string()?;
        let algorithm = [
            KeyAlgorithm::Ed25519,
            KeyAlgorithm::EcdsaP256,
            KeyAlgorithm::EcdsaP384,
            KeyAlgorithm::EcdsaP521,
            KeyAlgorithm::Rsa,
        ]
        .into_iter()
        .find(|a| a.name().as_bytes() == name)
        .ok_or_else(|| {
            Error::new(
                ErrorKind::Unsupported,
                format!("key type {:?} is not supported", printable(name)),
            )
        })?;
        match (algorithm, algorithm.curve()) {
            (_, Some(curve)) => {
                if r.string()? != curve.identifier().as_bytes() {
                    return Err(malformed(
                        "ECDSA public key: the curve does not match the key type",
                    ));
                }
                check_point(curve, r.string()?)?;
            }
            (KeyAlgorithm::Rsa, _) => {
                let e = r.mpint()?;
                let n = r.mpint()?;
                if e.is_empty() || n.is_empty() {
                    return Err(malformed("RSA public key: a number is zero"));
                }
            }
            _ => {
                if r.string()?.len() != 32 {
                    return Err(malformed("Ed25519 public key: not 32 bytes"));
                }
            }
        }
        if !r.is_empty() {
            return Err(malformed("public key: bytes after the last field"));
        }
        Ok(Self {
            algorithm,
            blob: blob.to_vec(),
        })
    }

    /// Reads one line of a `.pub` file: the key type, the base64 text of
    /// the blob and an optional comment, separated by spaces. Returns the
    /// key and the comment. Options in front of the key type (as in
    /// `authorized_keys`) are not read.
    pub fn from_openssh_line(line: &str) -> Result<(Self, String)> {
        let line = line.trim();
        let (name, rest) = line.split_once([' ', '\t']).unwrap_or((line, ""));
        let rest = rest.trim_start();
        let (encoded, comment) = rest.split_once([' ', '\t']).unwrap_or((rest, ""));
        if encoded.is_empty() {
            return Err(malformed("public key line: no key after the key type"));
        }
        let blob = base64::decode(encoded.as_bytes())?;
        let key = Self::from_blob(&blob)?;
        if key.algorithm.name() != name {
            return Err(malformed(
                "public key line: the key type does not match the key",
            ));
        }
        Ok((key, comment.trim().to_owned()))
    }

    /// The type of the key.
    pub fn algorithm(&self) -> KeyAlgorithm {
        self.algorithm
    }

    /// The blob in SSH wire form, as sent in `SSH_MSG_USERAUTH_REQUEST`
    /// and to an agent.
    pub fn blob(&self) -> &[u8] {
        &self.blob
    }

    /// The fingerprint as OpenSSH prints it: `SHA256:` and the base64 of
    /// the SHA-256 of the blob, without padding (`ssh-keygen -l`).
    pub fn fingerprint(&self) -> String {
        use sha2::Digest as _;
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let digest = sha2::Sha256::digest(&self.blob);
        let mut text = String::from("SHA256:");
        // The key is public: a table lookup is fine here.
        for chunk in digest.chunks(3) {
            let mut group = [0u8; 3];
            for (to, from) in group.iter_mut().zip(chunk) {
                *to = *from;
            }
            let [a, b, c] = group;
            let sextets = [
                a >> 2,
                (a & 3) << 4 | b >> 4,
                (b & 15) << 2 | c >> 6,
                c & 63,
            ];
            for sextet in sextets.iter().take(chunk.len() + 1) {
                if let Some(&character) = ALPHABET.get(usize::from(*sextet)) {
                    text.push(char::from(character));
                }
            }
        }
        text
    }
}

/// An uncompressed point: 0x04 and two field elements. Whether it is on
/// the curve is checked by aws-lc when the key is loaded.
fn check_point(curve: Curve, point: &[u8]) -> Result<()> {
    if point.len() == 1 + 2 * curve.field_len() && point.first() == Some(&0x04) {
        Ok(())
    } else {
        Err(malformed(
            "ECDSA public key: not an uncompressed point of the curve",
        ))
    }
}

fn ed25519_blob(public: &[u8]) -> Result<Vec<u8>> {
    let mut blob = Vec::with_capacity(51);
    wire::put_string(&mut blob, KeyAlgorithm::Ed25519.name().as_bytes())?;
    wire::put_string(&mut blob, public)?;
    Ok(blob)
}

fn ecdsa_blob(curve: Curve, point: &[u8]) -> Result<Vec<u8>> {
    let mut blob = Vec::with_capacity(40 + point.len());
    wire::put_string(&mut blob, curve.algorithm().name().as_bytes())?;
    wire::put_string(&mut blob, curve.identifier().as_bytes())?;
    wire::put_string(&mut blob, point)?;
    Ok(blob)
}

fn rsa_blob(e: &[u8], n: &[u8]) -> Result<Vec<u8>> {
    let mut blob = Vec::with_capacity(24 + e.len() + n.len());
    wire::put_string(&mut blob, KeyAlgorithm::Rsa.name().as_bytes())?;
    wire::put_mpint(&mut blob, e)?;
    wire::put_mpint(&mut blob, n)?;
    Ok(blob)
}

/// The parts of a private key as a file gives them, before aws-lc has
/// checked and taken them.
pub(crate) enum Material {
    /// An Ed25519 seed (secret) and, if the file has it, the public key.
    Ed25519 {
        seed: Zeroizing<[u8; 32]>,
        public: Option<[u8; 32]>,
    },
    /// An ECDSA private scalar (secret, big-endian, any length up to the
    /// field's) and, if the file has it, the public point.
    Ecdsa {
        curve: Curve,
        scalar: Zeroizing<Vec<u8>>,
        point: Option<Vec<u8>>,
    },
    /// An RSA key as the DER of PKCS#1's `RSAPrivateKey` (secret), and its
    /// public numbers.
    Rsa {
        der: Zeroizing<Vec<u8>>,
        n: Vec<u8>,
        e: Vec<u8>,
    },
}

enum Signer {
    Ed25519(Ed25519KeyPair),
    Ecdsa(Curve, EcdsaKeyPair),
    Rsa(RsaKeyPair),
}

/// A private key that can sign.
///
/// The private parts are held by aws-lc, which wipes them when the key is
/// dropped; this type keeps no copy ([`Self::sign_ssh_rsa_sha1`] takes one
/// out for the length of the call). `Debug` prints the type and the
/// comment only.
pub struct PrivateKey {
    public: PublicKey,
    comment: String,
    signer: Signer,
}

impl fmt::Debug for PrivateKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrivateKey")
            .field("algorithm", &self.public.algorithm.name())
            .field("comment", &self.comment)
            .finish_non_exhaustive()
    }
}

impl PrivateKey {
    /// Reads a private key file: any of the formats in the module's
    /// documentation.
    ///
    /// An encrypted file without a passphrase is `PassphraseRequired`; a
    /// passphrase that does not decrypt it is `WrongPassphrase`. A
    /// passphrase given for an unencrypted file is ignored. The key is the
    /// first block of the file; only `EC PARAMETERS` blocks, which
    /// `openssl ecparam -genkey` writes in front of an EC key, are passed
    /// over on the way to it. A file that asks for something we do not
    /// have (a cipher, a key type, a PuTTY file) is `Unsupported` and the
    /// message names it.
    pub fn from_bytes(file: &[u8], passphrase: Option<&[u8]>) -> Result<Self> {
        check_file_len(file)?;
        if file.trim_ascii_start().starts_with(b"PuTTY-User-Key-File-") {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "PuTTY key files (.ppk) are not supported; convert the key with `puttygen key.ppk -O private-openssh-new`",
            ));
        }
        let block = pem::parse_key(file)?;
        let (material, comment) = match block.label.as_str() {
            "OPENSSH PRIVATE KEY" => {
                no_headers(&block)?;
                openssh::parse(&block.data, passphrase)?
            }
            "RSA PRIVATE KEY" => {
                let der = pkcs::legacy_plaintext(&block, passphrase)?;
                let material = pkcs::after_decryption(
                    block.headers.is_empty(),
                    pkcs::parse_rsa_private_key(&der),
                )?;
                (material, String::new())
            }
            "EC PRIVATE KEY" => {
                let der = pkcs::legacy_plaintext(&block, passphrase)?;
                let material = pkcs::after_decryption(
                    block.headers.is_empty(),
                    pkcs::parse_ec_private_key(&der, None),
                )?;
                (material, String::new())
            }
            "PRIVATE KEY" => {
                no_headers(&block)?;
                (pkcs::parse_pkcs8(&block.data)?, String::new())
            }
            "ENCRYPTED PRIVATE KEY" => {
                no_headers(&block)?;
                let der = pkcs::pkcs8_plaintext(&block.data, passphrase)?;
                let material = pkcs::after_decryption(false, pkcs::parse_pkcs8(&der))?;
                (material, String::new())
            }
            other => {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    format!(
                        "key file with the label {:?} is not supported",
                        printable(other.as_bytes())
                    ),
                ));
            }
        };
        Self::from_material(material, comment)
    }

    /// Hands the parts to aws-lc, which checks them: an Ed25519 public key
    /// that is not the seed's, a point that is not the scalar's, RSA
    /// numbers that do not belong together are all refused here.
    fn from_material(material: Material, comment: String) -> Result<Self> {
        let mismatch =
            || malformed("the private key is not valid or does not match its public key");
        let (blob, algorithm, signer) = match material {
            Material::Ed25519 { seed, public } => {
                let pair = match public {
                    Some(public) => Ed25519KeyPair::from_seed_and_public_key(&*seed, &public),
                    None => Ed25519KeyPair::from_seed_unchecked(&*seed),
                }
                .map_err(|_| mismatch())?;
                let blob = ed25519_blob(pair.public_key().as_ref())?;
                (blob, KeyAlgorithm::Ed25519, Signer::Ed25519(pair))
            }
            Material::Ecdsa {
                curve,
                scalar,
                point,
            } => {
                // aws-lc takes the scalar at the field's length; the file
                // may have left leading zero bytes out. The number of them
                // is all this shows.
                let width = curve.field_len();
                let pad = width
                    .checked_sub(scalar.len())
                    .ok_or_else(|| malformed("ECDSA private key: longer than the curve's order"))?;
                let mut fixed = Zeroizing::new(vec![0u8; width]);
                for (to, from) in fixed.iter_mut().skip(pad).zip(scalar.iter()) {
                    *to = *from;
                }
                let point = match point {
                    Some(point) => point,
                    // SEC1 lets a file leave the public key out (RFC 5915,
                    // section 3): it is the scalar times the base point.
                    None => agreement::PrivateKey::from_private_key(curve.agreement(), &fixed)
                        .map_err(|_| mismatch())?
                        .compute_public_key()
                        .map_err(|_| mismatch())?
                        .as_ref()
                        .to_vec(),
                };
                check_point(curve, &point)?;
                let pair =
                    EcdsaKeyPair::from_private_key_and_public_key(curve.signing(), &fixed, &point)
                        .map_err(|_| mismatch())?;
                let blob = ecdsa_blob(curve, &point)?;
                (blob, curve.algorithm(), Signer::Ecdsa(curve, pair))
            }
            Material::Rsa { der, n, e } => {
                check_rsa_modulus(&n)?;
                let pair = RsaKeyPair::from_der(&der).map_err(|_| mismatch())?;
                (rsa_blob(&e, &n)?, KeyAlgorithm::Rsa, Signer::Rsa(pair))
            }
        };
        Ok(Self {
            public: PublicKey { algorithm, blob },
            comment,
            signer,
        })
    }

    /// The type of the key.
    pub fn algorithm(&self) -> KeyAlgorithm {
        self.public.algorithm
    }

    /// The comment stored with the key. Only the OpenSSH format has one;
    /// bytes that are not UTF-8 are replaced.
    pub fn comment(&self) -> &str {
        &self.comment
    }

    /// The public key.
    pub fn public_key(&self) -> &PublicKey {
        &self.public
    }

    /// Signs `data` and returns the signature in SSH wire form: `string
    /// algorithm, string signature`.
    ///
    /// `algorithm` is the signature algorithm's name: `ssh-ed25519` (RFC
    /// 8709, section 6), `ecdsa-sha2-nistp256`, `-nistp384`, `-nistp521`
    /// (RFC 5656, section 3.1.2: the signature is `mpint r, mpint s`), or
    /// for an RSA key `rsa-sha2-256` or `rsa-sha2-512` (RFC 8332, section
    /// 3). `ssh-rsa`, RSA with SHA-1, is `Unsupported` here, so that no
    /// caller gets a SHA-1 signature by passing a name on: it has its own
    /// method, [`Self::sign_ssh_rsa_sha1`]. A name that does not fit the
    /// key is `InvalidInput`.
    pub fn sign(&self, algorithm: &str, data: &[u8]) -> Result<Vec<u8>> {
        let failed = || Error::new(ErrorKind::Crypto, "signing failed");
        let mut signature = Vec::new();
        match &self.signer {
            Signer::Ed25519(pair) if algorithm == KeyAlgorithm::Ed25519.name() => {
                let raw = pair.try_sign(data).map_err(|_| failed())?;
                signature.extend_from_slice(raw.as_ref());
            }
            Signer::Ecdsa(curve, pair) if algorithm == curve.algorithm().name() => {
                let raw = pair
                    .sign(&SystemRandom::new(), data)
                    .map_err(|_| failed())?;
                // r and s, each as long as the field.
                let (r, s) = raw
                    .as_ref()
                    .split_at_checked(curve.field_len())
                    .ok_or_else(failed)?;
                wire::put_mpint(&mut signature, r)?;
                wire::put_mpint(&mut signature, s)?;
            }
            Signer::Rsa(pair) => {
                let encoding = match algorithm {
                    "rsa-sha2-256" => &signature::RSA_PKCS1_SHA256,
                    "rsa-sha2-512" => &signature::RSA_PKCS1_SHA512,
                    "ssh-rsa" => {
                        return Err(Error::new(
                            ErrorKind::Unsupported,
                            "sign() does not make ssh-rsa signatures (RSA with SHA-1); use rsa-sha2-256 or rsa-sha2-512, or sign_ssh_rsa_sha1() where the weak algorithm is allowed",
                        ));
                    }
                    _ => return Err(wrong_algorithm(algorithm, self.public.algorithm)),
                };
                // RFC 8332, section 3: the signature is as long as the
                // modulus.
                signature.resize(pair.public_modulus_len(), 0);
                pair.sign(encoding, &SystemRandom::new(), data, &mut signature)
                    .map_err(|_| failed())?;
            }
            _ => return Err(wrong_algorithm(algorithm, self.public.algorithm)),
        }
        let mut blob = Vec::with_capacity(signature.len() + algorithm.len() + 8);
        wire::put_string(&mut blob, algorithm.as_bytes())?;
        wire::put_string(&mut blob, &signature)?;
        Ok(blob)
    }

    /// Signs `data` as `ssh-rsa`: RSASSA-PKCS1-v1_5 with **SHA-1** (RFC
    /// 4253, section 6.6), in SSH wire form (`string "ssh-rsa", string s`,
    /// `s` as long as the modulus). Only an RSA key can; another key is
    /// `InvalidInput`.
    ///
    /// SHA-1 is weak (chosen-prefix collisions have been computed) and RFC
    /// 8332 replaced this algorithm. It exists for servers that take an
    /// RSA key in no other way (OpenSSH before 7.2, some appliances), and
    /// a caller uses it only where its user allowed that (the client's
    /// `allow_ssh_rsa_sha1`).
    ///
    /// aws-lc-rs has no such signature, so the private operation is our
    /// own, on [`crate::bignum`], with blinding and a check of the result
    /// before it is returned. For the length of the call the numbers of
    /// the key are in buffers of ours, which are wiped. It takes two to
    /// three times as long as an `rsa-sha2` signature of aws-lc with the
    /// same key (measured by `tests/rsa_sha1_timing.rs`: about 1.5 ms for
    /// a 2048-bit and 7 ms for a 4096-bit key on an Apple M1 Max).
    pub fn sign_ssh_rsa_sha1(&self, data: &[u8]) -> Result<Vec<u8>> {
        const NAME: &str = "ssh-rsa";
        let Signer::Rsa(pair) = &self.signer else {
            return Err(wrong_algorithm(NAME, self.public.algorithm));
        };
        let signature = rsa_sha1::sign(&rsa_sha1::Components::from_key_pair(pair)?, data)?;
        let mut blob = Vec::with_capacity(signature.len() + NAME.len() + 8);
        wire::put_string(&mut blob, NAME.as_bytes())?;
        wire::put_string(&mut blob, &signature)?;
        Ok(blob)
    }
}

fn wrong_algorithm(algorithm: &str, key: KeyAlgorithm) -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        format!(
            "a {} key cannot sign as {:?}",
            key.name(),
            printable(algorithm.as_bytes())
        ),
    )
}

fn check_file_len(file: &[u8]) -> Result<()> {
    if file.len() > MAX_KEY_FILE_LEN {
        return Err(malformed("key file larger than 1 MiB"));
    }
    Ok(())
}

fn no_headers(block: &pem::Block) -> Result<()> {
    if block.headers.is_empty() {
        Ok(())
    } else {
        Err(malformed("header fields in a key file that has none"))
    }
}

/// Reads the public key of a file in OpenSSH's format without decrypting
/// it: the public key is stored in clear text in front of the private
/// part, so no passphrase is needed. This is what choosing among agent
/// keys (`IdentitiesOnly`) needs.
///
/// The PEM formats do not have a separate public key (and encrypt
/// everything), so for them this is `Unsupported`; read the `.pub` file
/// next to the key with [`PublicKey::from_openssh_line`] instead.
pub fn public_key_from_openssh_file(file: &[u8]) -> Result<PublicKey> {
    check_file_len(file)?;
    let block = pem::parse(file)?;
    if block.label != "OPENSSH PRIVATE KEY" {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "only the OpenSSH private key format stores the public key in clear text",
        ));
    }
    no_headers(&block)?;
    openssh::public_key(&block.data)
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: none
    // Our own helper: the bit length of a magnitude decides whether an RSA
    // key is within MIN_RSA_MODULUS_BITS and MAX_RSA_MODULUS_BITS.
    #[test]
    fn rsa_modulus_limits_are_exact() {
        assert_eq!(bit_len(&[]), 0);
        assert_eq!(bit_len(&[0, 0]), 0);
        assert_eq!(bit_len(&[1]), 1);
        assert_eq!(bit_len(&[0, 0x80, 0]), 16);
        let modulus = |bits: usize| {
            let mut n = vec![0xffu8; bits.div_ceil(8)];
            n[0] = 0xff >> ((8 - bits % 8) % 8);
            n
        };
        assert_eq!(bit_len(&modulus(2047)), 2047);
        let err = check_rsa_modulus(&modulus(2047)).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Unsupported);
        assert!(err.message().contains("2048"), "{err}");
        assert!(check_rsa_modulus(&modulus(2048)).is_ok());
        assert!(check_rsa_modulus(&modulus(8192)).is_ok());
        let err = check_rsa_modulus(&modulus(8193)).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Unsupported);
    }

    // spec: none
    // Our own rule: text from a file is cut and made printable before it
    // goes into an error message.
    #[test]
    fn names_in_messages_are_made_printable() {
        assert_eq!(printable(b"aes256-ctr"), "aes256-ctr");
        assert_eq!(printable(b"a\n\x1b[31m\xff"), "a??[31m?");
        assert_eq!(printable(&[b'x'; 200]).len(), 64);
    }
}
