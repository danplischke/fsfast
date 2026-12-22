//! Shared by the `keys_*` tests: the test keys of `tests/data/keys`
//! (`generate.sh` there made them) and an in-test signature verifier.
// Each test binary uses a part of this module.
#![allow(dead_code)]

use std::path::PathBuf;

use aws_lc_rs::signature::{
    self, ECDSA_P256_SHA256_FIXED, ECDSA_P384_SHA384_FIXED, ECDSA_P521_SHA512_FIXED,
    RsaPublicKeyComponents, UnparsedPublicKey,
};
use fsfast_ssh::keys::{KeyAlgorithm, PrivateKey, PublicKey};
use fsfast_ssh::wire::{self, Reader};
use sha2::{Digest, Sha512};

/// The passphrase of every encrypted test key.
pub const PASSPHRASE: &[u8] = b"fsfast-test";

/// The namespace of the `ssh-keygen -Y sign` signatures.
pub const NAMESPACE: &[u8] = b"fsfast-test";

pub fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/keys")
}

pub fn data(name: &str) -> Vec<u8> {
    std::fs::read(dir().join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// Whether the test key of this name is encrypted.
pub fn is_encrypted(name: &str) -> bool {
    name.contains("_enc") || name.contains("legacy") || name.contains("rounds")
}

pub fn passphrase(name: &str) -> Option<&'static [u8]> {
    is_encrypted(name).then_some(PASSPHRASE)
}

pub fn load(name: &str) -> PrivateKey {
    PrivateKey::from_bytes(&data(name), passphrase(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// The public key line next to a key, written by `ssh-keygen` (or, for
/// Ed25519 in PKCS#8, put together from openssl's output).
pub fn public(name: &str) -> (PublicKey, String) {
    let line = String::from_utf8(data(&format!("{name}.pub"))).unwrap();
    PublicKey::from_openssh_line(&line).unwrap_or_else(|e| panic!("{name}.pub: {e}"))
}

/// A signature file of `ssh-keygen -Y sign` without its armour
/// (OpenSSH's PROTOCOL.sshsig).
pub struct SshSig {
    pub public_key: Vec<u8>,
    pub hash_algorithm: Vec<u8>,
    /// `string algorithm, string signature`.
    pub signature: Vec<u8>,
}

pub fn sshsig(name: &str) -> SshSig {
    let bytes = data(&format!("{name}.sshsig"));
    let mut r = Reader::new(&bytes);
    assert_eq!(r.take(6).unwrap(), b"SSHSIG");
    assert_eq!(r.u32().unwrap(), 1);
    let public_key = r.string().unwrap().to_vec();
    assert_eq!(r.string().unwrap(), NAMESPACE);
    assert_eq!(r.string().unwrap(), b"");
    let hash_algorithm = r.string().unwrap().to_vec();
    let signature = r.string().unwrap().to_vec();
    assert!(r.is_empty());
    SshSig {
        public_key,
        hash_algorithm,
        signature,
    }
}

/// What `ssh-keygen -Y sign` signs for `message.txt` (PROTOCOL.sshsig,
/// "the signed data").
pub fn sshsig_signed_data() -> Vec<u8> {
    let mut out = b"SSHSIG".to_vec();
    wire::put_string(&mut out, NAMESPACE).unwrap();
    wire::put_string(&mut out, b"").unwrap();
    wire::put_string(&mut out, b"sha512").unwrap();
    wire::put_string(&mut out, &Sha512::digest(data("message.txt"))).unwrap();
    out
}

fn fixed(magnitude: &[u8], len: usize) -> Vec<u8> {
    assert!(magnitude.len() <= len);
    let mut out = vec![0; len - magnitude.len()];
    out.extend_from_slice(magnitude);
    out
}

/// Verifies a signature blob (`string algorithm, string signature`) with
/// aws-lc-rs's verifiers, taking the public numbers from `public`'s blob.
/// Returns an error text instead of panicking so tests can assert both ways.
pub fn verify(
    public: &PublicKey,
    algorithm: &str,
    message: &[u8],
    blob: &[u8],
) -> Result<(), String> {
    let mut r = Reader::new(blob);
    let name = r.string().map_err(|e| e.to_string())?;
    if name != algorithm.as_bytes() {
        return Err(format!(
            "signature names {:?}",
            String::from_utf8_lossy(name)
        ));
    }
    let sig = r.string().map_err(|e| e.to_string())?;
    if !r.is_empty() {
        return Err("bytes after the signature".into());
    }
    let mut key = Reader::new(public.blob());
    key.string().unwrap();
    let ok = match public.algorithm() {
        KeyAlgorithm::Ed25519 => {
            UnparsedPublicKey::new(&signature::ED25519, key.string().unwrap()).verify(message, sig)
        }
        KeyAlgorithm::Rsa => {
            let e = key.mpint().unwrap();
            let n = key.mpint().unwrap();
            let params = match algorithm {
                "rsa-sha2-256" => &signature::RSA_PKCS1_2048_8192_SHA256,
                "rsa-sha2-512" => &signature::RSA_PKCS1_2048_8192_SHA512,
                other => return Err(format!("no verifier for {other}")),
            };
            if sig.len() != n.len() {
                return Err("RSA signature is not as long as the modulus".into());
            }
            RsaPublicKeyComponents { n, e }.verify(params, message, sig)
        }
        ecdsa => {
            let (len, alg) = match ecdsa {
                KeyAlgorithm::EcdsaP256 => (32, &ECDSA_P256_SHA256_FIXED),
                KeyAlgorithm::EcdsaP384 => (48, &ECDSA_P384_SHA384_FIXED),
                _ => (66, &ECDSA_P521_SHA512_FIXED),
            };
            key.string().unwrap();
            let point = key.string().unwrap();
            let mut inner = Reader::new(sig);
            let r_value = inner.mpint().map_err(|e| e.to_string())?;
            let s_value = inner.mpint().map_err(|e| e.to_string())?;
            if !inner.is_empty() {
                return Err("bytes after s".into());
            }
            let mut rs = fixed(r_value, len);
            rs.extend_from_slice(&fixed(s_value, len));
            UnparsedPublicKey::new(alg, point).verify(message, &rs)
        }
    };
    ok.map_err(|_| "the signature does not verify".to_owned())
}

/// Every test key we can load, by file name.
pub const LOADABLE: &[&str] = &[
    "openssh_ed25519",
    "openssh_ecdsa_p256",
    "openssh_ecdsa_p384",
    "openssh_ecdsa_p521",
    "openssh_rsa_2048",
    "openssh_rsa_3072",
    "openssh_rsa_4096",
    "openssh_ed25519_enc_aes256-ctr",
    "openssh_ed25519_enc_aes128-ctr",
    "openssh_ed25519_enc_aes192-ctr",
    "openssh_ed25519_enc_aes128-cbc",
    "openssh_ed25519_enc_aes192-cbc",
    "openssh_ed25519_enc_aes256-cbc",
    "openssh_ed25519_enc_aes128-gcm",
    "openssh_ed25519_enc_aes256-gcm",
    "openssh_ed25519_enc_chacha20-poly1305",
    "openssh_ecdsa_p256_enc",
    "openssh_ecdsa_p384_enc",
    "openssh_ecdsa_p521_enc",
    "openssh_rsa_2048_enc",
    "openssh_ed25519_rounds16",
    "pem_rsa_2048",
    "pem_rsa_2048_enc",
    "pem_ecdsa_p256",
    "pem_ecdsa_p384",
    "pem_ecdsa_p521",
    "pem_ecdsa_p256_enc",
    "pkcs8_rsa_2048",
    "pkcs8_rsa_2048_enc",
    "pkcs8_ecdsa_p256",
    "pkcs8_ecdsa_p384",
    "pkcs8_ecdsa_p521",
    "pkcs8_ecdsa_p256_enc",
    "openssl_pkcs8_ed25519",
    "openssl_pkcs8_ed25519_enc_aes256_sha256",
    "openssl_pkcs8_rsa_enc_aes256_sha256",
    "openssl_pkcs8_rsa_enc_aes128_sha1",
    "openssl_pkcs8_ecdsa_p384_enc_aes192_sha256",
    "openssl_legacy_rsa_aes128",
    "openssl_legacy_rsa_aes192",
    "openssl_legacy_rsa_aes256",
    "openssl_legacy_ecdsa_p521_aes256",
    "openssl_sec1_p256_no_public",
    "openssl_sec1_p256_explicit_params",
    "openssl_sec1_p384",
    "openssl_sec1_p521",
    "openssl_pkcs8_ecdsa_p256",
    "openssl_pkcs8_ecdsa_p384",
    "openssl_pkcs8_ecdsa_p521",
    "openssl_pkcs8_rsa_2048",
    "pem_rsa_2048_p_lt_q",
    "openssh_rsa_2048_p_lt_q",
    "openssl_pkcs8_rsa_2048_e3",
    "openssh_rsa_2048_e3",
];

/// RSA test keys of shapes the two programs do not write by default
/// (generate.sh, section 4b): the smaller prime first, and the public
/// exponent 3. Each in a format whose CRT exponents are in the file and in
/// OpenSSH's format, for which we compute them. Each has the three
/// signature files of openssl: `.ssh-rsa.sig`, `.rsa-sha2-256.sig`,
/// `.rsa-sha2-512.sig`.
pub const UNUSUAL_RSA: &[&str] = &[
    "pem_rsa_2048_p_lt_q",
    "openssh_rsa_2048_p_lt_q",
    "openssl_pkcs8_rsa_2048_e3",
    "openssh_rsa_2048_e3",
];

/// p and q of an unencrypted RSA test key, as big-endian magnitudes
/// without leading zero bytes, read from the file by the test helpers.
pub fn rsa_primes(name: &str) -> (Vec<u8>, Vec<u8>) {
    let strip = |bytes: &[u8]| {
        let zeros = bytes.iter().take_while(|b| **b == 0).count();
        bytes[zeros..].to_vec()
    };
    let (label, der) = unarmor(&data(name));
    let numbers = match label.as_str() {
        "OPENSSH PRIVATE KEY" => {
            let file = OpensshFile::read(name);
            let mut r = Reader::new(&file.private);
            r.take(8).unwrap();
            assert_eq!(r.string().unwrap(), b"ssh-rsa");
            // n, e, d, iqmp, p, q.
            let fields: Vec<_> = (0..6).map(|_| r.string().unwrap().to_vec()).collect();
            vec![fields[4].clone(), fields[5].clone()]
        }
        // version, n, e, d, p, q, ...
        "RSA PRIVATE KEY" => {
            let fields = der_items(&der_items(&der)[0].1);
            vec![fields[4].1.clone(), fields[5].1.clone()]
        }
        "PRIVATE KEY" => {
            let info = der_items(&der_items(&der)[0].1);
            let fields = der_items(&der_items(&info[2].1)[0].1);
            vec![fields[4].1.clone(), fields[5].1.clone()]
        }
        other => panic!("{name}: {other}"),
    };
    (strip(&numbers[0]), strip(&numbers[1]))
}

/// The names of `LOADABLE` that start with `prefix`.
pub fn names(prefix: &str) -> impl Iterator<Item = &'static str> {
    LOADABLE
        .iter()
        .copied()
        .filter(move |n| n.starts_with(prefix))
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// A plain base64 encoder for building test files (the crate has only a
/// decoder).
pub fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().fold(0u32, |n, b| (n << 8) | u32::from(*b)) << (8 * (3 - chunk.len()));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * i)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A table-driven base64 decoder, written separately from the crate's.
pub fn base64_decode(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut bits = 0u32;
    let mut count = 0;
    for c in text.bytes().filter(|c| *c != b'=') {
        let v = ALPHABET
            .iter()
            .position(|a| *a == c)
            .expect("base64 character") as u32;
        bits = (bits << 6) | v;
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    out
}

/// The label and the decoded bytes of a test key file without header
/// fields.
pub fn unarmor(file: &[u8]) -> (String, Vec<u8>) {
    let text = std::str::from_utf8(file).unwrap();
    let mut lines = text.lines();
    let label = lines
        .next()
        .unwrap()
        .trim_start_matches("-----BEGIN ")
        .trim_end_matches("-----")
        .to_owned();
    let body: String = lines.take_while(|l| !l.starts_with("-----END")).collect();
    (label, base64_decode(&body))
}

/// A key file with this label around these bytes, in lines of 70
/// characters as ssh-keygen writes them.
pub fn armor(label: &str, bytes: &[u8]) -> Vec<u8> {
    let encoded = base64_encode(bytes);
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in encoded.as_bytes().chunks(70) {
        out.push_str(std::str::from_utf8(line).unwrap());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out.into_bytes()
}

/// The fields of a file in OpenSSH's format, for building variants.
#[derive(Clone)]
pub struct OpensshFile {
    pub magic: Vec<u8>,
    pub cipher: Vec<u8>,
    pub kdf: Vec<u8>,
    pub kdf_options: Vec<u8>,
    pub key_count: u32,
    pub public: Vec<u8>,
    /// The private part as stored (decrypted already when the cipher is
    /// "none").
    pub private: Vec<u8>,
    /// What follows the private part: an authentication tag or nothing.
    pub tail: Vec<u8>,
}

impl OpensshFile {
    pub fn read(name: &str) -> Self {
        let (label, bytes) = unarmor(&data(name));
        assert_eq!(label, "OPENSSH PRIVATE KEY");
        let mut r = Reader::new(&bytes);
        let magic = r.take(15).unwrap().to_vec();
        let cipher = r.string().unwrap().to_vec();
        let kdf = r.string().unwrap().to_vec();
        let kdf_options = r.string().unwrap().to_vec();
        let key_count = r.u32().unwrap();
        let public = r.string().unwrap().to_vec();
        let private = r.string().unwrap().to_vec();
        let tail = r.rest().to_vec();
        Self {
            magic,
            cipher,
            kdf,
            kdf_options,
            key_count,
            public,
            private,
            tail,
        }
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut out = self.magic.clone();
        wire::put_string(&mut out, &self.cipher).unwrap();
        wire::put_string(&mut out, &self.kdf).unwrap();
        wire::put_string(&mut out, &self.kdf_options).unwrap();
        wire::put_u32(&mut out, self.key_count);
        wire::put_string(&mut out, &self.public).unwrap();
        wire::put_string(&mut out, &self.private).unwrap();
        out.extend_from_slice(&self.tail);
        out
    }

    pub fn file(&self) -> Vec<u8> {
        armor("OPENSSH PRIVATE KEY", &self.bytes())
    }

    /// The options of the key derivation "bcrypt".
    pub fn bcrypt_options(salt: &[u8], rounds: u32) -> Vec<u8> {
        let mut out = Vec::new();
        wire::put_string(&mut out, salt).unwrap();
        wire::put_u32(&mut out, rounds);
        out
    }

    /// The unencrypted private part without its padding, and the padding.
    pub fn split_padding(&self) -> (Vec<u8>, Vec<u8>) {
        let mut r = Reader::new(&self.private);
        r.take(8).unwrap();
        let key_type = r.string().unwrap().to_vec();
        let fields = match key_type.as_slice() {
            b"ssh-ed25519" => 2,
            b"ssh-rsa" => 6,
            _ => 3,
        };
        for _ in 0..fields {
            r.string().unwrap();
        }
        r.string().unwrap();
        let pad = r.rest().len();
        let (body, padding) = self.private.split_at(self.private.len() - pad);
        (body.to_vec(), padding.to_vec())
    }
}

/// One DER value: the tag, the shortest length and the contents.
pub fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    match content.len() {
        n if n < 0x80 => out.push(n as u8),
        n if n < 0x100 => out.extend_from_slice(&[0x81, n as u8]),
        n => out.extend_from_slice(&[0x82, (n >> 8) as u8, n as u8]),
    }
    out.extend_from_slice(content);
    out
}

/// A SEQUENCE of these encoded values.
pub fn seq(parts: &[Vec<u8>]) -> Vec<u8> {
    tlv(0x30, &parts.concat())
}

/// The values at the top level of `bytes`, each as (tag, contents). A
/// reader for well-formed test data only.
pub fn der_items(mut bytes: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let tag = bytes[0];
        let (len, header) = match bytes[1] {
            n if n < 0x80 => (n as usize, 2),
            0x81 => (bytes[2] as usize, 3),
            0x82 => ((bytes[2] as usize) << 8 | bytes[3] as usize, 4),
            other => panic!("length byte {other:#x}"),
        };
        out.push((tag, bytes[header..header + len].to_vec()));
        bytes = &bytes[header + len..];
    }
    out
}

/// The encoded values at the top level of `bytes`.
pub fn der_parts(bytes: &[u8]) -> Vec<Vec<u8>> {
    der_items(bytes)
        .into_iter()
        .map(|(tag, content)| tlv(tag, &content))
        .collect()
}
