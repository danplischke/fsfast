//! Verifying a signature with a public key: what a client does with the
//! server's host key and the signature on the exchange hash (RFC 4253,
//! section 8).
//!
//! Everything here is public data: the key, the signature and the signed
//! bytes all crossed the network in clear text or will be compared with
//! what did. Nothing is secret, so nothing needs constant time; the
//! comparison inside the primitives is aws-lc's.

use aws_lc_rs::signature::{
    self, ECDSA_P256_SHA256_FIXED, ECDSA_P384_SHA384_FIXED, ECDSA_P521_SHA512_FIXED, ED25519,
    RSA_PKCS1_2048_8192_SHA1_FOR_LEGACY_USE_ONLY, RSA_PKCS1_2048_8192_SHA256,
    RSA_PKCS1_2048_8192_SHA512, RsaPublicKeyComponents, UnparsedPublicKey,
};

use super::{Curve, KeyAlgorithm, MAX_RSA_MODULUS_BITS, PublicKey};
use crate::wire::Reader;
use crate::{Error, ErrorKind, Result};

/// The signature algorithm names [`verify`] takes, in no particular order.
/// `ssh-rsa` is RSA with SHA-1 (RFC 4253, section 6.6), which is weak.
/// This function verifies it when asked; whether a connection asks is
/// decided by the option `allow_ssh_rsa_sha1`, off by default
/// ([`transport::Config::allow_ssh_rsa_sha1`](crate::transport::Config::allow_ssh_rsa_sha1)
/// for host keys).
pub const SIGNATURE_ALGORITHMS: [&str; 7] = [
    "ssh-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "rsa-sha2-512",
    "rsa-sha2-256",
    "ssh-rsa",
];

/// The key type a signature algorithm needs: the format identifier of the
/// public key blob (`ssh-rsa` for the three RSA algorithms, RFC 8332,
/// section 3). `None` for a name this module does not verify.
pub fn key_algorithm_of(signature_algorithm: &str) -> Option<KeyAlgorithm> {
    match signature_algorithm {
        "ssh-ed25519" => Some(KeyAlgorithm::Ed25519),
        "ecdsa-sha2-nistp256" => Some(KeyAlgorithm::EcdsaP256),
        "ecdsa-sha2-nistp384" => Some(KeyAlgorithm::EcdsaP384),
        "ecdsa-sha2-nistp521" => Some(KeyAlgorithm::EcdsaP521),
        "rsa-sha2-512" | "rsa-sha2-256" | "ssh-rsa" => Some(KeyAlgorithm::Rsa),
        _ => None,
    }
}

fn bad_signature() -> Error {
    Error::new(ErrorKind::Crypto, "the signature does not verify")
}

fn malformed(message: &'static str) -> Error {
    Error::new(ErrorKind::Malformed, message)
}

/// Verifies `signature`, a signature in SSH wire form (`string algorithm,
/// string blob`, RFC 4253, section 6.6), over `data` with `key`.
///
/// `algorithm` is the signature algorithm the caller negotiated. The name
/// inside the signature must be exactly that name, and the key must be of
/// the type the algorithm needs; either mismatch is [`ErrorKind::Malformed`]
/// before any arithmetic. Bytes after the blob are refused. A signature
/// that is well formed and wrong is [`ErrorKind::Crypto`].
///
/// The blob is 64 bytes for `ssh-ed25519` (RFC 8709, section 6), `mpint r,
/// mpint s` for the ECDSA algorithms (RFC 5656, section 3.1.2) and the
/// integer `s` without a length for RSA (RFC 4253, section 6.6; RFC 8332,
/// section 3): one shorter than the modulus is padded with zero bytes in
/// front, as OpenSSH does, and a longer one is refused. RSA keys of less
/// than 2048 or more than 8192 bits are refused by aws-lc.
pub fn verify(key: &PublicKey, algorithm: &str, data: &[u8], signature: &[u8]) -> Result<()> {
    let needs = key_algorithm_of(algorithm).ok_or_else(|| {
        Error::new(
            ErrorKind::Unsupported,
            "signature algorithm is not supported",
        )
    })?;
    if needs != key.algorithm() {
        return Err(malformed(
            "the key is not of the type the signature algorithm needs",
        ));
    }
    let mut sig = Reader::new(signature);
    if sig.string()? != algorithm.as_bytes() {
        return Err(malformed(
            "the signature does not name the negotiated algorithm",
        ));
    }
    let blob = sig.string()?;
    if !sig.is_empty() {
        return Err(malformed("bytes after the signature blob"));
    }

    // The key blob was validated by `PublicKey::from_blob`; it is read
    // again here because the key keeps only the blob.
    let mut k = Reader::new(key.blob());
    k.string()?;
    match needs {
        KeyAlgorithm::Ed25519 => {
            let public = k.string()?;
            if blob.len() != 64 {
                return Err(malformed("an Ed25519 signature has 64 bytes"));
            }
            UnparsedPublicKey::new(&ED25519, public)
                .verify(data, blob)
                .map_err(|_| bad_signature())
        }
        KeyAlgorithm::Rsa => {
            let e = k.mpint()?;
            let n = k.mpint()?;
            if n.len() > MAX_RSA_MODULUS_BITS / 8 {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "RSA keys above 8192 bits are not supported",
                ));
            }
            let parameters = match algorithm {
                "rsa-sha2-512" => &RSA_PKCS1_2048_8192_SHA512,
                "rsa-sha2-256" => &RSA_PKCS1_2048_8192_SHA256,
                _ => &RSA_PKCS1_2048_8192_SHA1_FOR_LEGACY_USE_ONLY,
            };
            let missing = n
                .len()
                .checked_sub(blob.len())
                .ok_or_else(|| malformed("the RSA signature is longer than the modulus"))?;
            let components = RsaPublicKeyComponents { n, e };
            if missing == 0 {
                components.verify(parameters, data, blob)
            } else {
                let mut padded = vec![0u8; missing];
                padded.extend_from_slice(blob);
                components.verify(parameters, data, &padded)
            }
            .map_err(|_| bad_signature())
        }
        _ => {
            // ECDSA. The blob holds two mpints; aws-lc takes r and s each
            // as long as the field.
            k.string()?;
            let point = k.string()?;
            let (parameters, curve): (&signature::EcdsaVerificationAlgorithm, Curve) = match needs {
                KeyAlgorithm::EcdsaP256 => (&ECDSA_P256_SHA256_FIXED, Curve::P256),
                KeyAlgorithm::EcdsaP384 => (&ECDSA_P384_SHA384_FIXED, Curve::P384),
                _ => (&ECDSA_P521_SHA512_FIXED, Curve::P521),
            };
            let field_len = curve.field_len();
            let mut numbers = Reader::new(blob);
            let r = numbers.mpint()?;
            let s = numbers.mpint()?;
            if !numbers.is_empty() {
                return Err(malformed("bytes after s in an ECDSA signature"));
            }
            let mut fixed = Vec::with_capacity(field_len * 2);
            for number in [r, s] {
                let zeros = field_len.checked_sub(number.len()).ok_or_else(|| {
                    malformed("a number of the ECDSA signature is longer than the field")
                })?;
                fixed.resize(fixed.len() + zeros, 0);
                fixed.extend_from_slice(number);
            }
            UnparsedPublicKey::new(parameters, point)
                .verify(data, &fixed)
                .map_err(|_| bad_signature())
        }
    }
}
