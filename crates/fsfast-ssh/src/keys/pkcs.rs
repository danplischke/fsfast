//! The PEM key formats: PKCS#1 `RSAPrivateKey` (RFC 8017, A.1.2), SEC1
//! `ECPrivateKey` (RFC 5915), PKCS#8 (RFC 5958, RFC 5208; Ed25519 per RFC
//! 8410), PKCS#8 encrypted with PBES2 (RFC 8018) and the legacy encryption
//! of the first two (RFC 1421, RFC 1423 and OpenSSL's key derivation).

use std::num::NonZeroU32;

use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::{Curve, MAX_KDF_SALT_LEN, MAX_PBKDF2_ITERATIONS, Material, crypt, der, pem, printable};
use crate::{Error, ErrorKind, Result};

// Object identifiers, as the contents of their DER encoding.
/// 1.2.840.113549.1.1.1, rsaEncryption.
const OID_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
/// 1.2.840.10045.2.1, id-ecPublicKey.
const OID_EC: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
/// 1.3.101.112, id-Ed25519.
const OID_ED25519: &[u8] = &[0x2b, 0x65, 0x70];
/// 1.2.840.10045.3.1.7, secp256r1.
const OID_P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
/// 1.3.132.0.34, secp384r1.
const OID_P384: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];
/// 1.3.132.0.35, secp521r1.
const OID_P521: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x23];
/// 1.2.840.10045.1.1, prime-field.
const OID_PRIME_FIELD: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x01, 0x01];
/// 1.2.840.113549.1.5.13, id-PBES2.
const OID_PBES2: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x05, 0x0d];
/// 1.2.840.113549.1.5.12, id-PBKDF2.
const OID_PBKDF2: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x05, 0x0c];
/// 1.2.840.113549.2.7, id-hmacWithSHA1.
const OID_HMAC_SHA1: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x02, 0x07];
/// 1.2.840.113549.2.9, id-hmacWithSHA256.
const OID_HMAC_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x02, 0x09];
/// 2.16.840.1.101.3.4.1.2, aes128-CBC-PAD.
const OID_AES128_CBC: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x01, 0x02];
/// 2.16.840.1.101.3.4.1.22, aes192-CBC-PAD.
const OID_AES192_CBC: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x01, 0x16];
/// 2.16.840.1.101.3.4.1.42, aes256-CBC-PAD.
const OID_AES256_CBC: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x01, 0x2a];

fn malformed(what: &str) -> Error {
    Error::new(ErrorKind::Malformed, format!("key file: {what}"))
}

fn unsupported(what: impl Into<String>) -> Error {
    Error::new(ErrorKind::Unsupported, what)
}

fn passphrase_required() -> Error {
    Error::new(
        ErrorKind::PassphraseRequired,
        "the key file is encrypted and no passphrase was given",
    )
}

fn wrong_passphrase() -> Error {
    Error::new(
        ErrorKind::WrongPassphrase,
        "the passphrase does not decrypt the key file",
    )
}

/// The result of parsing what a passphrase decrypted (`plain` false). A
/// wrong passphrase usually fails the padding check, but one time in 256 it
/// leaves bytes that pass it and are not a key: that is a wrong passphrase
/// too, not a malformed file. What we do not support stays what it is.
pub(super) fn after_decryption(plain: bool, parsed: Result<Material>) -> Result<Material> {
    match parsed {
        Err(err) if !plain && err.kind() == ErrorKind::Malformed => Err(wrong_passphrase()),
        other => other,
    }
}

/// `RSAPrivateKey` (RFC 8017, A.1.2). The DER is given to aws-lc-rs as it
/// is; only the public numbers are taken out here.
pub(super) fn parse_rsa_private_key(input: &[u8]) -> Result<Material> {
    let mut outer = der::Reader::new(input);
    let mut key = outer.sequence()?;
    outer.finish()?;
    match key.small()? {
        0 => {}
        1 => {
            return Err(unsupported(
                "RSA keys with more than two primes are not supported",
            ));
        }
        _ => return Err(malformed("RSAPrivateKey: unknown version")),
    }
    let n = key.unsigned()?;
    let e = key.unsigned()?;
    // d, p, q, d mod (p-1), d mod (q-1), q^-1 mod p: read for their form.
    for _ in 0..6 {
        key.unsigned()?;
    }
    key.finish()?;
    Ok(Material::Rsa {
        der: Zeroizing::new(input.to_vec()),
        n: n.to_vec(),
        e: e.to_vec(),
    })
}

/// The curve an `ECParameters` value names.
fn curve_of_parameters(parameters: &mut der::Reader<'_>) -> Result<Curve> {
    match parameters.peek_tag() {
        Some(der::OID) => {
            let oid = parameters.oid()?;
            Curve::ALL
                .into_iter()
                .zip([OID_P256, OID_P384, OID_P521])
                .find(|(_, known)| *known == oid)
                .map(|(curve, _)| curve)
                .ok_or_else(|| unsupported("EC key on a curve other than P-256, P-384 and P-521"))
        }
        Some(der::SEQUENCE) => explicit_curve(&mut parameters.sequence()?),
        _ => Err(malformed(
            "ECParameters: neither a curve name nor parameters",
        )),
    }
}

/// SHA-256 over the explicit parameters of a curve (the prime, a, b, the
/// base point and the order, each without leading zero bytes except the
/// point, and each with a four-byte length in front), for P-256, P-384 and
/// P-521 in this order. The parameters are public constants (FIPS 186-4,
/// appendix D.1.2); the values here are checked by a test against the
/// parameters OpenSSL writes for each curve.
const EXPLICIT_CURVES: [[u8; 32]; 3] = [
    [
        0x46, 0xe3, 0x98, 0x38, 0x34, 0xb2, 0x47, 0xef, 0xca, 0xac, 0xa6, 0x96, 0x17, 0x2e, 0xfb,
        0x9f, 0x16, 0x03, 0x97, 0x34, 0x92, 0xf9, 0x04, 0xe9, 0xd6, 0xff, 0x6b, 0x4f, 0xe4, 0x6f,
        0xab, 0x68,
    ],
    [
        0xed, 0xaa, 0x72, 0xf3, 0xcd, 0x9c, 0x21, 0x0b, 0x4e, 0x98, 0x09, 0x78, 0x2f, 0x54, 0xbc,
        0x83, 0xa2, 0x8d, 0x84, 0xed, 0x8c, 0x20, 0x44, 0x88, 0x29, 0x5f, 0x45, 0xda, 0x36, 0x1c,
        0xf0, 0x30,
    ],
    [
        0xa3, 0xd2, 0x7d, 0x03, 0x77, 0x03, 0xfe, 0xc7, 0x8c, 0xba, 0x32, 0xfa, 0xca, 0xd9, 0x32,
        0xaa, 0xd2, 0x73, 0xf7, 0x66, 0x22, 0x8d, 0x9d, 0x1f, 0xa0, 0xd3, 0xc1, 0xdc, 0x7a, 0xd7,
        0x00, 0x35,
    ],
];

/// `SpecifiedECDomain` (ANSI X9.62; RFC 3279, section 2.3.5): the curve
/// written out as numbers. RFC 5915 and RFC 5480 tell writers to name the
/// curve instead, but LibreSSL writes this form, and with it the ssh-keygen
/// of macOS for `-m PEM` and `-m PKCS8`. We accept it when the numbers are
/// exactly those of P-256, P-384 or P-521 and treat the key as on that
/// curve; any other parameters are refused.
fn explicit_curve(domain: &mut der::Reader<'_>) -> Result<Curve> {
    let not_ours = || unsupported("EC key with explicit parameters of an unknown curve");
    if !(1..=3).contains(&domain.small()?) {
        return Err(malformed("ECParameters: unknown version"));
    }
    let mut field = domain.sequence()?;
    if field.oid()? != OID_PRIME_FIELD {
        return Err(not_ours());
    }
    let prime = field.unsigned()?;
    field.finish()?;
    let mut curve = domain.sequence()?;
    let a = curve.octet_string()?;
    let b = curve.octet_string()?;
    if !curve.is_empty() {
        // The seed the curve was generated from; not part of its identity.
        curve.expect(der::BIT_STRING)?;
    }
    curve.finish()?;
    let base = domain.octet_string()?;
    let order = domain.unsigned()?;
    if !domain.is_empty() && domain.small()? != 1 {
        return Err(not_ours());
    }
    domain.finish()?;
    // a and b are field elements as byte strings: OpenSSL writes them at
    // the field's length, LibreSSL without leading zero bytes (P-521's b
    // starts with one). The numbers are what is compared.
    let strip = |bytes: &'_ [u8]| {
        let zeros = bytes.iter().take_while(|b| **b == 0).count();
        bytes.get(zeros..).unwrap_or_default().to_vec()
    };
    let (prime, a, b, order) = (strip(prime), strip(a), strip(b), strip(order));
    let mut sha = Sha256::new();
    for part in [prime.as_slice(), &a, &b, base, &order] {
        sha.update(u32::try_from(part.len()).unwrap_or(u32::MAX).to_be_bytes());
        sha.update(part);
    }
    let digest = sha.finalize();
    Curve::ALL
        .into_iter()
        .zip(EXPLICIT_CURVES)
        .find(|(_, known)| known.as_slice() == digest.as_slice())
        .map(|(curve, _)| curve)
        .ok_or_else(not_ours)
}

/// `ECPrivateKey` (RFC 5915, section 3). `outer_curve` is the curve named
/// by a PKCS#8 wrapper, where the parameters inside may be left out.
pub(super) fn parse_ec_private_key(input: &[u8], outer_curve: Option<Curve>) -> Result<Material> {
    let mut outer = der::Reader::new(input);
    let mut key = outer.sequence()?;
    outer.finish()?;
    if key.small()? != 1 {
        return Err(malformed("ECPrivateKey: the version is not 1"));
    }
    let scalar = Zeroizing::new(key.octet_string()?.to_vec());
    let mut inner_curve = None;
    if key.peek_tag() == Some(der::context(0)) {
        let mut parameters = key.nested(der::context(0))?;
        inner_curve = Some(curve_of_parameters(&mut parameters)?);
        parameters.finish()?;
    }
    let mut point = None;
    if key.peek_tag() == Some(der::context(1)) {
        let mut public = key.nested(der::context(1))?;
        point = Some(public.bit_string_bytes(der::BIT_STRING)?.to_vec());
        public.finish()?;
    }
    key.finish()?;
    let curve = match (outer_curve, inner_curve) {
        (Some(outer), Some(inner)) if outer != inner => {
            return Err(malformed("ECPrivateKey: two different curves"));
        }
        (Some(curve), _) | (None, Some(curve)) => curve,
        (None, None) => return Err(malformed("ECPrivateKey: no curve")),
    };
    Ok(Material::Ecdsa {
        curve,
        scalar,
        point,
    })
}

/// `OneAsymmetricKey` (RFC 5958, section 2), which is `PrivateKeyInfo`
/// (RFC 5208, section 5) when its version is 0.
pub(super) fn parse_pkcs8(input: &[u8]) -> Result<Material> {
    let mut outer = der::Reader::new(input);
    let mut info = outer.sequence()?;
    outer.finish()?;
    let version = info.small()?;
    if version > 1 {
        return Err(malformed("PKCS#8: unknown version"));
    }
    let mut algorithm = info.sequence()?;
    let oid = algorithm.oid()?;
    let private_key = info.octet_string()?;
    if info.peek_tag() == Some(der::context(0)) {
        // Attributes: nothing we use; their form is not checked further.
        info.expect(der::context(0))?;
    }
    // [1] IMPLICIT BIT STRING: primitive, context-specific.
    const PUBLIC_KEY: u8 = 0x81;
    let mut public = None;
    if info.peek_tag() == Some(PUBLIC_KEY) {
        if version != 1 {
            // RFC 5958, section 2: with a public key the version is v2.
            return Err(malformed("PKCS#8: a public key in a version 1 structure"));
        }
        public = Some(info.bit_string_bytes(PUBLIC_KEY)?);
    }
    info.finish()?;
    if oid == OID_RSA {
        // RFC 8017, A.1: the parameters are NULL. Absent parameters are
        // read too (OpenSSL reads both).
        if !algorithm.is_empty() {
            algorithm.null()?;
        }
        algorithm.finish()?;
        let material = parse_rsa_private_key(private_key)?;
        match public {
            Some(public) => same_rsa_public_key(material, public),
            None => Ok(material),
        }
    } else if oid == OID_EC {
        let curve = curve_of_parameters(&mut algorithm)?;
        algorithm.finish()?;
        let material = parse_ec_private_key(private_key, Some(curve))?;
        match public {
            Some(public) => same_ec_public_key(material, public),
            None => Ok(material),
        }
    } else if oid == OID_ED25519 {
        // RFC 8410, section 3: "the parameters MUST be absent".
        algorithm.finish()?;
        // RFC 8410, section 7: the private key is an OCTET STRING inside
        // the OCTET STRING.
        let mut inner = der::Reader::new(private_key);
        let seed: [u8; 32] = inner
            .octet_string()?
            .try_into()
            .map_err(|_| malformed("Ed25519 private key: not 32 bytes"))?;
        inner.finish()?;
        let public = public
            .map(|bytes| {
                <[u8; 32]>::try_from(bytes)
                    .map_err(|_| malformed("Ed25519 public key: not 32 bytes"))
            })
            .transpose()?;
        Ok(Material::Ed25519 {
            seed: Zeroizing::new(seed),
            public,
        })
    } else {
        Err(unsupported(
            "PKCS#8 key of a type other than RSA, EC and Ed25519",
        ))
    }
}

fn other_public_key() -> Error {
    malformed("PKCS#8: the public key is not the private key's")
}

/// Checks the `publicKey` of a version 2 structure (RFC 5958, section 2)
/// around an RSA key: it must be `RSAPublicKey` (RFC 8017, A.1.1) with the
/// modulus and the exponent of the private key. The field is redundant
/// here, and a file whose two copies differ is not one to pick from. All
/// that is compared is public.
fn same_rsa_public_key(material: Material, public: &[u8]) -> Result<Material> {
    let numbers = |public: &[u8]| -> Result<bool> {
        let mut outer = der::Reader::new(public);
        let mut key = outer.sequence()?;
        outer.finish()?;
        let (n, e) = (key.unsigned()?, key.unsigned()?);
        key.finish()?;
        Ok(matches!(&material, Material::Rsa { n: ours, e: our_e, .. } if ours == n && our_e == e))
    };
    match numbers(public) {
        Ok(true) => Ok(material),
        _ => Err(other_public_key()),
    }
}

/// The same for an EC key: the field must be the uncompressed point. When
/// `ECPrivateKey` has the point too, the two must be equal bytes; when it
/// does not, this is the point handed to aws-lc, which checks that it is
/// the scalar's.
fn same_ec_public_key(material: Material, public: &[u8]) -> Result<Material> {
    match material {
        Material::Ecdsa {
            curve,
            scalar,
            point,
        } if public.len() == 1 + 2 * curve.field_len()
            && point.as_deref().is_none_or(|inner| inner == public) =>
        {
            Ok(Material::Ecdsa {
                curve,
                scalar,
                point: Some(public.to_vec()),
            })
        }
        _ => Err(other_public_key()),
    }
}

/// Decrypts `EncryptedPrivateKeyInfo` (RFC 5958, section 3) whose
/// algorithm is PBES2 (RFC 8018, section 6.2) with PBKDF2 and AES-CBC.
pub(super) fn pkcs8_plaintext(
    input: &[u8],
    passphrase: Option<&[u8]>,
) -> Result<Zeroizing<Vec<u8>>> {
    let mut outer = der::Reader::new(input);
    let mut info = outer.sequence()?;
    outer.finish()?;
    let mut algorithm = info.sequence()?;
    let encrypted = info.octet_string()?;
    info.finish()?;
    if algorithm.oid()? != OID_PBES2 {
        return Err(unsupported(
            "encrypted PKCS#8 key: only PBES2 is supported (not the PBES1 and PKCS#12 schemes)",
        ));
    }
    // PBES2-params (RFC 8018, A.4).
    let mut params = algorithm.sequence()?;
    algorithm.finish()?;
    let mut kdf = params.sequence()?;
    let mut scheme = params.sequence()?;
    params.finish()?;
    if kdf.oid()? != OID_PBKDF2 {
        return Err(unsupported(
            "encrypted PKCS#8 key: only PBKDF2 is supported as key derivation (not scrypt)",
        ));
    }
    // PBKDF2-params (RFC 8018, A.2).
    let mut kdf_params = kdf.sequence()?;
    kdf.finish()?;
    if kdf_params.peek_tag() != Some(der::OCTET_STRING) {
        return Err(unsupported(
            "encrypted PKCS#8 key: a salt that is not given in the file",
        ));
    }
    let salt = kdf_params.octet_string()?;
    if salt.len() > MAX_KDF_SALT_LEN {
        return Err(malformed("PBKDF2: a salt of an unreasonable length"));
    }
    let iterations = kdf_params.small()?;
    let key_length = if kdf_params.peek_tag() == Some(der::INTEGER) {
        Some(kdf_params.small()?)
    } else {
        None
    };
    let prf = if kdf_params.is_empty() {
        // "prf AlgorithmIdentifier DEFAULT algid-hmacWithSHA1".
        crypt::Prf::HmacSha1
    } else {
        let mut prf = kdf_params.sequence()?;
        let oid = prf.oid()?;
        if !prf.is_empty() {
            prf.null()?;
        }
        prf.finish()?;
        if oid == OID_HMAC_SHA1 {
            crypt::Prf::HmacSha1
        } else if oid == OID_HMAC_SHA256 {
            crypt::Prf::HmacSha256
        } else {
            return Err(unsupported(
                "encrypted PKCS#8 key: only HMAC-SHA-1 and HMAC-SHA-256 are supported for PBKDF2",
            ));
        }
    };
    kdf_params.finish()?;
    let cipher = scheme.oid()?;
    let key_len: usize = if cipher == OID_AES128_CBC {
        16
    } else if cipher == OID_AES192_CBC {
        24
    } else if cipher == OID_AES256_CBC {
        32
    } else {
        return Err(unsupported(
            "encrypted PKCS#8 key: only AES-128, AES-192 and AES-256 in CBC mode are supported",
        ));
    };
    let iv = scheme.octet_string()?;
    scheme.finish()?;
    if iv.len() != crypt::AES_BLOCK_LEN {
        return Err(malformed("PBES2: an AES IV that is not 16 bytes"));
    }
    if key_length.is_some_and(|len| usize::try_from(len).ok() != Some(key_len)) {
        return Err(malformed("PBKDF2: a key length that is not the cipher's"));
    }
    let iterations =
        NonZeroU32::new(iterations).ok_or_else(|| malformed("PBKDF2: zero iterations"))?;
    if iterations.get() > MAX_PBKDF2_ITERATIONS {
        return Err(unsupported(format!(
            "encrypted PKCS#8 key: {iterations} PBKDF2 iterations, more than the {MAX_PBKDF2_ITERATIONS} we are willing to compute"
        )));
    }
    let passphrase = passphrase.ok_or_else(passphrase_required)?;
    let mut key = Zeroizing::new([0u8; 32]);
    let key = key
        .get_mut(..key_len)
        .ok_or_else(|| malformed("PBES2: key length"))?;
    crypt::pbkdf2(prf, passphrase, salt, iterations, key);
    crypt::aes_cbc_padded(key, iv, encrypted).map_err(|_| wrong_passphrase())
}

/// The DER of a `RSA PRIVATE KEY` or `EC PRIVATE KEY` block: its data, or
/// what its data decrypts to when the block has the header fields of the
/// legacy encryption.
///
/// The fields are `Proc-Type: 4,ENCRYPTED` (RFC 1421, 4.6.1.1) and
/// `DEK-Info: <algorithm>,<IV in hexadecimal>` (RFC 1421, 4.6.1.3; RFC
/// 1423, 1.1). The algorithms AES-128-CBC, AES-192-CBC and AES-256-CBC and
/// the key derivation are OpenSSL's, not the RFCs': the key is
/// `EVP_BytesToKey` with MD5, one iteration, and the first eight bytes of
/// the IV as salt.
pub(super) fn legacy_plaintext(
    block: &pem::Block,
    passphrase: Option<&[u8]>,
) -> Result<Zeroizing<Vec<u8>>> {
    if block.headers.is_empty() {
        return Ok(Zeroizing::new(block.data.to_vec()));
    }
    // RFC 1421, 4.6.1.1: Proc-Type is the first field and occurs once;
    // 4.6.1.3: one DEK-Info. Key files have no other fields.
    let info = match block.headers.as_slice() {
        [(first, kind), (second, info)] if first == "Proc-Type" && second == "DEK-Info" => {
            if kind != "4,ENCRYPTED" {
                return Err(malformed("a Proc-Type that is not \"4,ENCRYPTED\""));
            }
            info
        }
        _ => {
            return Err(malformed(
                "header fields that are not Proc-Type followed by DEK-Info",
            ));
        }
    };
    let (algorithm, iv) = info
        .split_once(',')
        .ok_or_else(|| malformed("a DEK-Info field without an IV"))?;
    let key_len = match algorithm.trim() {
        "AES-128-CBC" => 16,
        "AES-192-CBC" => 24,
        "AES-256-CBC" => 32,
        // DES-EDE3-CBC (what old OpenSSL wrote by default) and DES-CBC:
        // aws-lc-rs has DES only behind its `legacy-des` feature.
        other => {
            return Err(unsupported(format!(
                "encrypted key file: the cipher {:?} is not supported",
                printable(other.as_bytes())
            )));
        }
    };
    let iv = pem::decode_hex(iv.trim())?;
    let salt = iv
        .get(..8)
        .filter(|_| iv.len() == crypt::AES_BLOCK_LEN)
        .ok_or_else(|| malformed("DEK-Info: an AES IV that is not 16 bytes"))?;
    let passphrase = passphrase.ok_or_else(passphrase_required)?;
    let mut key = Zeroizing::new([0u8; 32]);
    let key = key
        .get_mut(..key_len)
        .ok_or_else(|| malformed("DEK-Info: key length"))?;
    crypt::bytes_to_key(passphrase, salt, key);
    crypt::aes_cbc_padded(key, &iv, &block.data).map_err(|_| wrong_passphrase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(name: &str) -> Vec<u8> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/keys");
        std::fs::read(dir.join(name)).unwrap()
    }

    fn curve_of(parameters: &[u8]) -> Result<Curve> {
        curve_of_parameters(&mut der::Reader::new(parameters))
    }

    // spec: none
    // The explicit parameters of P-256, P-384 and P-521 (FIPS 186-4, D.1.2;
    // not in the tree) as `openssl ecparam -param_enc explicit` writes them
    // (tests/data/keys/ecparams_*.der, OpenSSL 4.1.1) are recognised as
    // their curve, which pins the three digests to an independent source.
    #[test]
    fn explicit_parameters_of_the_three_curves_are_recognised() {
        for (file, curve) in [
            ("ecparams_prime256v1.der", Curve::P256),
            ("ecparams_secp384r1.der", Curve::P384),
            ("ecparams_secp521r1.der", Curve::P521),
        ] {
            assert_eq!(curve_of(&data(file)).unwrap(), curve, "{file}");
        }
    }

    // spec: none
    // Our rule for explicit parameters: any difference in the prime, a, b,
    // the base point or the order makes the curve unknown, so a key cannot
    // bring its own curve. Every byte of the P-256 parameters is changed in
    // turn; the result is never a known curve, except in the seed, which is
    // not part of a curve's identity.
    #[test]
    fn changed_explicit_parameters_are_no_known_curve() {
        let good = data("ecparams_prime256v1.der");
        // The seed: the count of unused bits and the 20 bytes after the BIT
        // STRING's header (tag 03, length 0x15).
        let seed_at = good
            .windows(3)
            .position(|w| w == [0x03, 0x15, 0x00])
            .unwrap()
            + 2;
        let mut unknown = 0;
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] ^= 0x01;
            match curve_of(&bad) {
                Ok(curve) => {
                    assert!((seed_at..seed_at + 21).contains(&at), "byte {at}");
                    assert_eq!(curve, Curve::P256);
                }
                Err(err) => {
                    if err.kind() == ErrorKind::Unsupported {
                        unknown += 1;
                    }
                }
            }
        }
        // The five compared values are 32 + 32 + 32 + 65 + 32 bytes.
        assert!(unknown >= 193, "{unknown}");
    }

    // spec: none
    // The object identifiers in this file against the files openssl and
    // ssh-keygen wrote: each constant occurs, as a complete OBJECT
    // IDENTIFIER, in a test key that uses it.
    #[test]
    fn object_identifiers_occur_in_real_files() {
        let der_of = |name: &str| pem::parse(&data(name)).unwrap().data.to_vec();
        let has = |name: &str, oid: &[u8]| {
            let mut tlv = vec![der::OID, oid.len() as u8];
            tlv.extend_from_slice(oid);
            let der = der_of(name);
            assert!(der.windows(tlv.len()).any(|w| w == tlv), "{name}");
        };
        has("pkcs8_rsa_2048", OID_RSA);
        has("openssl_pkcs8_ed25519", OID_ED25519);
        has("pkcs8_ecdsa_p256", OID_EC);
        has("pkcs8_ecdsa_p256", OID_PRIME_FIELD);
        has("openssl_sec1_p256_no_public", OID_P256);
        has("openssl_pkcs8_rsa_enc_aes256_sha256", OID_PBES2);
        has("openssl_pkcs8_rsa_enc_aes256_sha256", OID_PBKDF2);
        has("openssl_pkcs8_rsa_enc_aes256_sha256", OID_HMAC_SHA256);
        has("openssl_pkcs8_rsa_enc_aes256_sha256", OID_AES256_CBC);
        has("openssl_pkcs8_rsa_enc_aes128_sha1", OID_AES128_CBC);
        has("openssl_pkcs8_ecdsa_p384_enc_aes192_sha256", OID_AES192_CBC);
    }
}
