//! The PEM key formats (PKCS#1, SEC1, PKCS#8, PKCS#8 with PBES2, the legacy
//! encryption) against key files written by `ssh-keygen` and `openssl`
//! (tests/data/keys, made by `generate.sh` there) and variants built here.

// Test code: a panic is a test failure. clippy.toml allows these in `#[test]`
// functions only, so the helpers of an integration test need it spelled out
// (as tests/bignum_proptest.rs and crates/fsfast-ftp/tests do).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod keys_common;

use fsfast_ssh::ErrorKind;
use fsfast_ssh::keys::{
    KeyAlgorithm, MAX_KDF_SALT_LEN, MAX_PBKDF2_ITERATIONS, PrivateKey, PublicKey,
};
use fsfast_ssh::wire::Reader;
use keys_common::*;

fn kind_of(file: &[u8], passphrase: Option<&[u8]>) -> ErrorKind {
    match PrivateKey::from_bytes(file, passphrase) {
        Ok(key) => panic!("accepted: {key:?}"),
        Err(err) => err.kind(),
    }
}

fn message_of(file: &[u8], passphrase: Option<&[u8]>) -> String {
    PrivateKey::from_bytes(file, passphrase)
        .unwrap_err()
        .message()
        .to_owned()
}

/// The key loads and has the public key of its `.pub` file.
fn check(name: &str, algorithm: KeyAlgorithm) {
    let key = load(name);
    assert_eq!(key.public_key(), &public(name).0, "{name}");
    assert_eq!(key.algorithm(), algorithm, "{name}");
    assert_eq!(key.comment(), "", "{name}");
}

fn text(name: &str) -> String {
    String::from_utf8(data(name)).unwrap()
}

const INTEGER: u8 = 0x02;
const OCTET_STRING: u8 = 0x04;
const NULL: u8 = 0x05;
const OID: u8 = 0x06;

// spec: RFC8017:A.1.2:1 OPENSSH-PROTOCOL:5.2:2 RFC8017:A.1.2:3 RFC8017:A.1.2:4 RFC8017:A.1.2:5 RFC8017:A.1.2:6 RFC8017:A.1.2:7 RFC8017:A.1.2:8 RFC8017:A.1.2:9 RFC8017:A.1.2:10
// RFC 8017, A.1.2 "RSA Private Key Syntax": an RSA PRIVATE KEY file written
// by `ssh-keygen -m PEM` gives the public key `ssh-keygen -y` prints; the
// other numbers are proven by the signatures in keys_sign.rs.
#[test]
fn pkcs1_keys_are_read() {
    check("pem_rsa_2048", KeyAlgorithm::Rsa);
    let (label, der) = unarmor(&data("pem_rsa_2048"));
    assert_eq!(label, "RSA PRIVATE KEY");
    let fields = der_items(&der_items(&der)[0].1);
    assert_eq!(fields.len(), 9);
    let key = load("pem_rsa_2048");
    let mut r = Reader::new(key.public_key().blob());
    r.string().unwrap();
    // e and n of the blob are fields 2 and 1 of the structure.
    assert_eq!(r.mpint().unwrap(), fields[2].1);
    assert_eq!(r.mpint().unwrap(), &fields[1].1[1..]);
}

// spec: RFC8017:A.1.2:2 RFC8017:A.1.2:11 RFC8017:A.1.2:12
// RFC 8017, A.1.2: the version is 0, or 1 for a key with more than two
// primes (which we do not support); with version 0 there is no tenth field.
#[test]
fn pkcs1_fields_are_checked() {
    let (_, der) = unarmor(&data("pem_rsa_2048"));
    let fields = der_parts(&der_items(&der)[0].1);
    let file = |fields: &[Vec<u8>]| armor("RSA PRIVATE KEY", &seq(fields));
    assert!(PrivateKey::from_bytes(&file(&fields), None).is_ok());
    let mut multi = fields.clone();
    multi[0] = tlv(INTEGER, &[1]);
    assert_eq!(kind_of(&file(&multi), None), ErrorKind::Unsupported);
    let mut unknown = fields.clone();
    unknown[0] = tlv(INTEGER, &[2]);
    assert_eq!(kind_of(&file(&unknown), None), ErrorKind::Malformed);
    let mut tenth = fields.clone();
    tenth.push(seq(&[]));
    assert_eq!(kind_of(&file(&tenth), None), ErrorKind::Malformed);
    let mut short = fields.clone();
    short.pop();
    assert_eq!(kind_of(&file(&short), None), ErrorKind::Malformed);
    // A negative number (the leading zero byte of n removed).
    let mut negative = fields.clone();
    negative[1] = tlv(INTEGER, &der_items(&fields[1])[0].1[1..]);
    assert_eq!(kind_of(&file(&negative), None), ErrorKind::Malformed);
    // Numbers that do not belong together: aws-lc refuses the key.
    let mut inconsistent = fields.clone();
    inconsistent.swap(3, 6);
    assert_eq!(kind_of(&file(&inconsistent), None), ErrorKind::Malformed);
}

// spec: RFC5915:3:1 OPENSSH-PROTOCOL:5.2:2 RFC5915:3:4 RFC5915:3:6 RFC5915:3:10 RFC5915:3:11 RFC5915:4:2 RFC5915:7.2:1
// RFC 5915, 3 "Elliptic Curve Private Key Format": EC PRIVATE KEY files on
// the three curves give the public key `ssh-keygen -y` prints: with the
// curve named (openssl), with explicit parameters (LibreSSL's ssh-keygen -m
// PEM, and openssl -param_enc explicit), and without the public key, which
// is then computed.
#[test]
fn sec1_keys_are_read() {
    check("pem_ecdsa_p256", KeyAlgorithm::EcdsaP256);
    check("pem_ecdsa_p384", KeyAlgorithm::EcdsaP384);
    check("pem_ecdsa_p521", KeyAlgorithm::EcdsaP521);
    check("openssl_sec1_p384", KeyAlgorithm::EcdsaP384);
    check("openssl_sec1_p521", KeyAlgorithm::EcdsaP521);
    check("openssl_sec1_p256_no_public", KeyAlgorithm::EcdsaP256);
    check("openssl_sec1_p256_explicit_params", KeyAlgorithm::EcdsaP256);
    // What the files are: explicit parameters are a SEQUENCE inside [0],
    // a named curve an OBJECT IDENTIFIER; the last two have no [1].
    let inside = |name: &str| der_items(&der_items(&unarmor(&data(name)).1)[0].1);
    assert_eq!(der_items(&inside("pem_ecdsa_p521")[2].1)[0].0, 0x30);
    assert_eq!(der_items(&inside("openssl_sec1_p521")[2].1)[0].0, OID);
    assert_eq!(inside("openssl_sec1_p521").len(), 4);
    assert_eq!(inside("openssl_sec1_p256_no_public").len(), 3);
    assert_eq!(inside("openssl_sec1_p256_explicit_params").len(), 3);
}

// spec: RFC5915:3:2 RFC5915:3:3 RFC5915:3:5 RFC5915:3:8 RFC5915:3:9
// RFC 5915, 3: the version is 1; the private key is an octet string of the
// length of the curve's order (a shorter one is padded: the key 1 gives
// the base point, taken here from the P-256 parameters openssl writes; a
// longer one is refused); without parameters there is no curve; a public
// key that is present must be the private key's.
#[test]
fn sec1_fields_are_checked() {
    let (_, der) = unarmor(&data("openssl_sec1_p384"));
    let fields = der_parts(&der_items(&der)[0].1);
    let file = |fields: &[Vec<u8>]| armor("EC PRIVATE KEY", &seq(fields));
    assert!(PrivateKey::from_bytes(&file(&fields), None).is_ok());
    let mut version = fields.clone();
    version[0] = tlv(INTEGER, &[2]);
    assert_eq!(kind_of(&file(&version), None), ErrorKind::Malformed);
    let no_curve = [fields[0].clone(), fields[1].clone(), fields[3].clone()];
    assert_eq!(kind_of(&file(&no_curve), None), ErrorKind::Malformed);
    assert!(message_of(&file(&no_curve), None).contains("no curve"));
    let mut other_curve = fields.clone();
    // secp256k1, 1.3.132.0.10.
    other_curve[2] = tlv(0xa0, &tlv(OID, &[0x2b, 0x81, 0x04, 0x00, 0x0a]));
    assert_eq!(kind_of(&file(&other_curve), None), ErrorKind::Unsupported);
    let mut too_long = fields.clone();
    let mut scalar = vec![0, 0];
    scalar.extend_from_slice(&der_items(&fields[1])[0].1);
    too_long[1] = tlv(OCTET_STRING, &scalar);
    assert_eq!(kind_of(&file(&too_long), None), ErrorKind::Malformed);
    // The public key of another key.
    let other = der_parts(&der_items(&unarmor(&data("pem_ecdsa_p384")).1)[0].1);
    let mut wrong_public = fields.clone();
    wrong_public[3] = other[3].clone();
    assert_eq!(kind_of(&file(&wrong_public), None), ErrorKind::Malformed);
    // A public key that is not whole bytes.
    let mut odd_bits = fields.clone();
    let mut bits = der_items(&der_items(&fields[3])[0].1)[0].1.clone();
    bits[0] = 1;
    odd_bits[3] = tlv(0xa1, &tlv(0x03, &bits));
    assert_eq!(kind_of(&file(&odd_bits), None), ErrorKind::Malformed);
    // The private key 1 on P-256, written as one byte, without a public
    // key: the public key is the base point G.
    let one = seq(&[
        tlv(INTEGER, &[1]),
        tlv(OCTET_STRING, &[1]),
        tlv(
            0xa0,
            &tlv(OID, &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07]),
        ),
    ]);
    let key = PrivateKey::from_bytes(&armor("EC PRIVATE KEY", &one), None).unwrap();
    let parameters = der_items(&der_items(&data("ecparams_prime256v1.der"))[0].1);
    let base_point = &parameters[3].1;
    assert_eq!(base_point.len(), 65);
    assert!(key.public_key().blob().ends_with(base_point));
}

// spec: RFC7468:10:1 RFC5208:5:1 RFC5208:5:2 RFC5208:5:3 RFC5208:5:4 RFC5958:2:6 RFC5958:2:7
// RFC 7468, 10; RFC 5208, 5 "Private-Key Information Syntax"; RFC 5958, 2:
// PRIVATE KEY files with an RSA key, EC keys on the three curves (named by
// openssl, explicit from LibreSSL's ssh-keygen -m PKCS8) and an Ed25519 key
// give the public key `ssh-keygen -y` prints (for Ed25519: the bytes
// openssl prints).
#[test]
fn pkcs8_keys_are_read() {
    check("pkcs8_rsa_2048", KeyAlgorithm::Rsa);
    check("openssl_pkcs8_rsa_2048", KeyAlgorithm::Rsa);
    check("pkcs8_ecdsa_p256", KeyAlgorithm::EcdsaP256);
    check("pkcs8_ecdsa_p384", KeyAlgorithm::EcdsaP384);
    check("pkcs8_ecdsa_p521", KeyAlgorithm::EcdsaP521);
    check("openssl_pkcs8_ecdsa_p256", KeyAlgorithm::EcdsaP256);
    check("openssl_pkcs8_ecdsa_p384", KeyAlgorithm::EcdsaP384);
    check("openssl_pkcs8_ecdsa_p521", KeyAlgorithm::EcdsaP521);
    check("openssl_pkcs8_ed25519", KeyAlgorithm::Ed25519);
    // The files are version 0.
    for name in [
        "pkcs8_rsa_2048",
        "openssl_pkcs8_ecdsa_p384",
        "openssl_pkcs8_ed25519",
    ] {
        let info = der_items(&der_items(&unarmor(&data(name)).1)[0].1);
        assert_eq!(info[0], (INTEGER, vec![0]), "{name}");
    }
}

const RFC8410_EXAMPLE_1: &str = "MC4CAQAwBQYDK2VwBCIEINTuctv5E1hK1bbY8fdp+K06/nwoy/HU++CXqI9EdVhC";
const RFC8410_EXAMPLE_2: &str = "MHICAQEwBQYDK2VwBCIEINTuctv5E1hK1bbY8fdp+K06/nwoy/HU++CXqI9EdVhC\
oB8wHQYKKoZIhvcNAQkJFDEPDA1DdXJkbGUgQ2hhaXJzgSEAGb9ECWmEzf6FQbrB\
Z9w7lshQhqowtrbLDFw4rXAxZuE=";
const RFC8410_PUBLIC_KEY: &str = "MCowBQYDK2VwAyEAGb9ECWmEzf6FQbrBZ9w7lshQhqowtrbLDFw4rXAxZuE=";

// spec: RFC8410:3:1 RFC8410:3:3 RFC8410:7:1 RFC8410:7:2 RFC8410:7:3 RFC8410:7:4 RFC8410:7:5 RFC5958:2:5 RFC5958:2:8 RFC5958:2:9 RFC5958:2:10 RFC5958:8.2:1 RFC5208:5:5
// RFC 8410, 7 "Private Key Format": the two example private keys of the
// RFC (the second is version 2 with an attribute and the public key) give
// the public key of the RFC's section 10.1. A version 2 file whose public
// key is not the private key's is refused.
#[test]
fn ed25519_examples_of_rfc_8410() {
    let spki = base64_decode(RFC8410_PUBLIC_KEY);
    let public_key = &spki[spki.len() - 32..];
    for example in [RFC8410_EXAMPLE_1, RFC8410_EXAMPLE_2] {
        let file = format!("-----BEGIN PRIVATE KEY-----\n{example}\n-----END PRIVATE KEY-----\n");
        let key = PrivateKey::from_bytes(file.as_bytes(), None).unwrap();
        assert_eq!(key.algorithm(), KeyAlgorithm::Ed25519);
        let mut r = Reader::new(key.public_key().blob());
        assert_eq!(r.string().unwrap(), b"ssh-ed25519");
        assert_eq!(r.string().unwrap(), public_key);
    }
    let mut der = base64_decode(RFC8410_EXAMPLE_2);
    let info = der_items(&der_items(&der)[0].1);
    assert_eq!(info[0], (INTEGER, vec![1]));
    assert_eq!((info[3].0, info[4].0), (0xa0, 0x81));
    let last = der.len() - 1;
    der[last] ^= 1;
    assert_eq!(
        kind_of(&armor("PRIVATE KEY", &der), None),
        ErrorKind::Malformed
    );
}

// spec: RFC8410:3:2 RFC8410:8:1 RFC5958:2:4 RFC5958:2:5 RFC5958:2:6
// RFC 5958, 2 and RFC 8410, 3 and 7: the version is 0 or 1; a public key
// needs version 1; the Ed25519 identifier has no parameters; the private
// key is 32 bytes in an OCTET STRING of its own; other algorithms are
// unsupported.
#[test]
fn pkcs8_fields_are_checked() {
    let info = der_parts(&der_items(&base64_decode(RFC8410_EXAMPLE_2))[0].1);
    let file = |fields: &[Vec<u8>]| armor("PRIVATE KEY", &seq(fields));
    assert!(PrivateKey::from_bytes(&file(&info), None).is_ok());
    let mut version = info.clone();
    version[0] = tlv(INTEGER, &[2]);
    assert_eq!(kind_of(&file(&version), None), ErrorKind::Malformed);
    let mut public_in_v1 = info.clone();
    public_in_v1[0] = tlv(INTEGER, &[0]);
    assert_eq!(kind_of(&file(&public_in_v1), None), ErrorKind::Malformed);
    let ed25519 = tlv(OID, &[0x2b, 0x65, 0x70]);
    let mut parameters = info.clone();
    parameters[1] = seq(&[ed25519.clone(), tlv(NULL, &[])]);
    assert_eq!(kind_of(&file(&parameters), None), ErrorKind::Malformed);
    let mut short = info.clone();
    short[2] = tlv(OCTET_STRING, &tlv(OCTET_STRING, &[7; 31]));
    assert_eq!(kind_of(&file(&short), None), ErrorKind::Malformed);
    assert!(message_of(&file(&short), None).contains("Ed25519"));
    let mut trailing = info.clone();
    let mut inner = tlv(OCTET_STRING, &[7; 32]);
    inner.push(0);
    trailing[2] = tlv(OCTET_STRING, &inner);
    assert_eq!(kind_of(&file(&trailing), None), ErrorKind::Malformed);
    let mut bare = info.clone();
    bare[2] = tlv(OCTET_STRING, &[7; 32]);
    assert_eq!(kind_of(&file(&bare), None), ErrorKind::Malformed);
    // id-X25519, id-X448, id-Ed448 and DSA.
    for oid in [
        &[0x2b, 0x65, 0x6e][..],
        &[0x2b, 0x65, 0x6f],
        &[0x2b, 0x65, 0x71],
        &[0x2a, 0x86, 0x48, 0xce, 0x38, 0x04, 0x01],
    ] {
        let mut other = info.clone();
        other[1] = seq(&[tlv(OID, oid)]);
        assert_eq!(kind_of(&file(&other), None), ErrorKind::Unsupported);
    }
    // A fifth field we do not know.
    let mut unknown = info.clone();
    unknown.push(tlv(0x82, &[0]));
    assert_eq!(kind_of(&file(&unknown), None), ErrorKind::Malformed);
}

/// A PKCS#8 file made of `fields` with the version set to 2 and this
/// `[1] publicKey` (a BIT STRING without unused bits) at the end.
fn pkcs8_v2(fields: &[Vec<u8>], public_key: &[u8]) -> Vec<u8> {
    let mut fields = fields.to_vec();
    fields[0] = tlv(INTEGER, &[1]);
    fields.push(tlv(0x81, &[&[0][..], public_key].concat()));
    armor("PRIVATE KEY", &seq(&fields))
}

/// The point of an ECDSA test key, from its `.pub` file.
fn point_of(name: &str) -> Vec<u8> {
    let (key, _) = public(name);
    let mut r = Reader::new(key.blob());
    r.string().unwrap();
    r.string().unwrap();
    r.string().unwrap().to_vec()
}

// spec: RFC5958:2:10
// RFC 5958, 2: "publicKey is OPTIONAL. When present, it contains the
// public key encoded in a BIT STRING." For RSA and EC keys the private key
// structure holds the public key as well, so a version 2 file says it
// twice; the two must agree, as for Ed25519. The forms read are
// RSAPublicKey (RFC 8017, A.1.1) and the uncompressed point; anything else
// in the field is refused, not passed over. (OpenSSL 4.1.1 ignores the
// field for these two key types, also when it is three arbitrary bytes;
// LibreSSL 3.3.6 refuses every version 2 file. Tried with `openssl pkey`
// and `ssh-keygen -y` on the files this test builds.)
#[test]
fn pkcs8_public_key_must_be_the_private_keys() {
    let fields = |name: &str| der_parts(&der_items(&unarmor(&data(name)).1)[0].1);

    // RSA: SEQUENCE { n, e } of the key, taken from RSAPrivateKey.
    let name = "openssl_pkcs8_rsa_2048";
    let rsa = fields(name);
    let private = der_parts(&der_items(&der_items(&rsa[2])[0].1)[0].1);
    let (n, e) = (private[1].clone(), private[2].clone());
    let key = PrivateKey::from_bytes(&pkcs8_v2(&rsa, &seq(&[n.clone(), e.clone()])), None).unwrap();
    assert_eq!(key.public_key(), &public(name).0);
    let mut other_n = n.clone();
    *other_n.last_mut().unwrap() ^= 2;
    let other_e = tlv(INTEGER, &[3]);
    let cases = [
        ("another modulus", seq(&[other_n, e.clone()])),
        ("another exponent", seq(&[n.clone(), other_e])),
        (
            "the numbers in the other order",
            seq(&[e.clone(), n.clone()]),
        ),
        ("a third number", seq(&[n.clone(), e.clone(), e.clone()])),
        (
            "bytes after the structure",
            [seq(&[n.clone(), e.clone()]), vec![0]].concat(),
        ),
        ("not a structure", vec![1, 2, 3]),
        ("nothing", vec![]),
    ];
    for (what, public_key) in cases {
        let file = pkcs8_v2(&rsa, &public_key);
        assert_eq!(kind_of(&file, None), ErrorKind::Malformed, "RSA: {what}");
    }

    // EC with the point inside ECPrivateKey as well.
    let name = "openssl_pkcs8_ecdsa_p256";
    let ec = fields(name);
    let point = point_of(name);
    let other_point = point_of("openssl_sec1_p256_with_params");
    assert_ne!(point, other_point);
    let key = PrivateKey::from_bytes(&pkcs8_v2(&ec, &point), None).unwrap();
    assert_eq!(key.public_key(), &public(name).0);
    // EC without it (a SEC1 file without [1], wrapped): the field of the
    // wrapper is then the only copy and must be the scalar's point.
    let bare_name = "openssl_sec1_p256_no_public";
    let bare = vec![
        tlv(INTEGER, &[0]),
        ec[1].clone(),
        tlv(OCTET_STRING, &unarmor(&data(bare_name)).1),
    ];
    let bare_point = point_of(bare_name);
    assert_ne!(bare_point, other_point);
    let key = PrivateKey::from_bytes(&armor("PRIVATE KEY", &seq(&bare)), None).unwrap();
    assert_eq!(key.public_key(), &public(bare_name).0);
    let key = PrivateKey::from_bytes(&pkcs8_v2(&bare, &bare_point), None).unwrap();
    assert_eq!(key.public_key(), &public(bare_name).0);
    for (which, fields, point) in [("with", &ec, &point), ("without", &bare, &bare_point)] {
        let mut compressed = point[..33].to_vec();
        compressed[0] = 2 | (point[64] & 1);
        let cases = [
            ("another key's point", other_point.clone()),
            ("the compressed point", compressed),
            ("a shorter point", point[..64].to_vec()),
            ("not a point", vec![1, 2, 3]),
            ("nothing", vec![]),
        ];
        for (what, public_key) in cases {
            let file = pkcs8_v2(fields, &public_key);
            assert_eq!(
                kind_of(&file, None),
                ErrorKind::Malformed,
                "EC {which} an inner point: {what}"
            );
        }
    }
}

const ENCRYPTED_PKCS8: &[(&str, KeyAlgorithm)] = &[
    ("pkcs8_rsa_2048_enc", KeyAlgorithm::Rsa),
    ("pkcs8_ecdsa_p256_enc", KeyAlgorithm::EcdsaP256),
    (
        "openssl_pkcs8_ed25519_enc_aes256_sha256",
        KeyAlgorithm::Ed25519,
    ),
    ("openssl_pkcs8_rsa_enc_aes256_sha256", KeyAlgorithm::Rsa),
    ("openssl_pkcs8_rsa_enc_aes128_sha1", KeyAlgorithm::Rsa),
    (
        "openssl_pkcs8_ecdsa_p384_enc_aes192_sha256",
        KeyAlgorithm::EcdsaP384,
    ),
];

const LEGACY: &[(&str, KeyAlgorithm)] = &[
    ("pem_rsa_2048_enc", KeyAlgorithm::Rsa),
    ("pem_ecdsa_p256_enc", KeyAlgorithm::EcdsaP256),
    ("openssl_legacy_rsa_aes128", KeyAlgorithm::Rsa),
    ("openssl_legacy_rsa_aes192", KeyAlgorithm::Rsa),
    ("openssl_legacy_rsa_aes256", KeyAlgorithm::Rsa),
    ("openssl_legacy_ecdsa_p521_aes256", KeyAlgorithm::EcdsaP521),
];

// spec: RFC7468:11:1 RFC7468:11:2 RFC5958:3:1 RFC5958:3:2 RFC5958:3:3 RFC5208:6:1 RFC8018:6.2.2:1 RFC8018:6.2.2:2 RFC8018:6.2.2:3 RFC8018:6.2.2:4 RFC8018:A.2:1 RFC8018:A.2:6 RFC8018:A.4:1 RFC8018:A.4:2 RFC8018:B.2.5:1
// RFC 5958, 3 "Encrypted Private Key Info"; RFC 8018, 6.2.2 "PBES2
// Decryption Operation" with the parameters of A.2 and A.4: ENCRYPTED
// PRIVATE KEY files written by ssh-keygen -m PKCS8 (PBKDF2 with HMAC-SHA-1,
// AES-128-CBC) and by openssl (HMAC-SHA-256 and the default HMAC-SHA-1;
// AES-128, AES-192, AES-256) decrypt to the key of their .pub file.
#[test]
fn encrypted_pkcs8_keys_are_read() {
    for (name, algorithm) in ENCRYPTED_PKCS8 {
        check(name, *algorithm);
    }
    // The default PRF is used by a file that has no prf field: its
    // PBKDF2-params are a salt and an iteration count only.
    let der = unarmor(&data("openssl_pkcs8_rsa_enc_aes128_sha1")).1;
    let algorithm = der_items(&der_items(&der_items(&der)[0].1)[0].1);
    let pbes2 = der_items(&algorithm[1].1);
    let kdf = der_items(&pbes2[0].1);
    assert_eq!(der_items(&kdf[1].1).len(), 2);
}

// spec: RFC8018:6.2:1 RFC8018:A.4:3 RFC5208:6:2 RFC5958:3:2
// RFC 8018, 6.2 and A.4: PBES2's key derivation is PBKDF2. Files that use
// scrypt (openssl -scrypt), Triple DES as cipher (openssl -v2 des3; aws-lc-rs
// has it only behind a feature) or a PBES1 scheme are Unsupported, also
// when no passphrase is given.
#[test]
fn unsupported_pkcs8_encryption_is_named() {
    for (name, what) in [
        ("openssl_pkcs8_rsa_enc_scrypt", "scrypt"),
        ("openssl_pkcs8_rsa_enc_des3", "AES"),
    ] {
        let file = data(name);
        assert_eq!(
            kind_of(&file, Some(PASSPHRASE)),
            ErrorKind::Unsupported,
            "{name}"
        );
        assert_eq!(kind_of(&file, None), ErrorKind::Unsupported, "{name}");
        assert!(message_of(&file, None).contains(what), "{name}");
    }
    // pbeWithMD5AndDES-CBC, 1.2.840.113549.1.5.3.
    let pbes1 = seq(&[
        seq(&[
            tlv(OID, &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x05, 0x03]),
            seq(&[tlv(OCTET_STRING, &[1; 8]), tlv(INTEGER, &[8, 0])]),
        ]),
        tlv(OCTET_STRING, &[0; 16]),
    ]);
    let file = armor("ENCRYPTED PRIVATE KEY", &pbes1);
    assert_eq!(kind_of(&file, Some(PASSPHRASE)), ErrorKind::Unsupported);
    assert!(message_of(&file, None).contains("PBES2"));
}

/// An ENCRYPTED PRIVATE KEY file with these PBKDF2 parameters, AES-256-CBC
/// and 32 bytes of data.
fn pbes2_file(salt: Vec<u8>, iterations: &[u8], rest: &[Vec<u8>], iv_len: usize) -> Vec<u8> {
    let mut kdf_params = vec![salt, tlv(INTEGER, iterations)];
    kdf_params.extend_from_slice(rest);
    let pbkdf2 = seq(&[
        tlv(OID, &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x05, 0x0c]),
        seq(&kdf_params),
    ]);
    let cipher = seq(&[
        tlv(OID, &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x01, 0x2a]),
        tlv(OCTET_STRING, &vec![9; iv_len]),
    ]);
    let algorithm = seq(&[
        tlv(OID, &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x05, 0x0d]),
        seq(&[pbkdf2, cipher]),
    ]);
    armor(
        "ENCRYPTED PRIVATE KEY",
        &seq(&[algorithm, tlv(OCTET_STRING, &[3; 32])]),
    )
}

// spec: RFC8018:A.2:2 RFC8018:A.2:3 RFC8018:A.2:4 RFC8018:A.2:5 RFC8018:B.2.5:3
// RFC 8018, A.2 "PBKDF2" (PBKDF2-params) and B.2.5: the iteration count is
// at least 1 and at most our MAX_PBKDF2_ITERATIONS (checked before anything
// is computed: at the limit the file gets as far as wanting the
// passphrase); the salt is an octet string of at most MAX_KDF_SALT_LEN
// bytes; a key length, if given, is the cipher's; the PRF is HMAC-SHA-1 or
// HMAC-SHA-256; the IV is 16 bytes.
#[test]
fn pbkdf2_parameters_are_limited() {
    let salt = || tlv(OCTET_STRING, &[5; 16]);
    let count = |n: u32| {
        let bytes = n.to_be_bytes();
        let zeros = bytes.iter().take_while(|b| **b == 0).count().min(3);
        let mut digits = bytes[zeros..].to_vec();
        if digits[0] & 0x80 != 0 {
            digits.insert(0, 0);
        }
        digits
    };
    let ok = [8u8, 0];
    assert_eq!(MAX_PBKDF2_ITERATIONS, 10_000_000);
    let at_limit = pbes2_file(salt(), &count(MAX_PBKDF2_ITERATIONS), &[], 16);
    assert_eq!(kind_of(&at_limit, None), ErrorKind::PassphraseRequired);
    for above in [MAX_PBKDF2_ITERATIONS + 1, u32::MAX] {
        let file = pbes2_file(salt(), &count(above), &[], 16);
        assert_eq!(kind_of(&file, Some(PASSPHRASE)), ErrorKind::Unsupported);
        assert!(message_of(&file, None).contains("10000000"));
    }
    // More than 32 bits of iterations.
    let huge = pbes2_file(salt(), &[1, 0, 0, 0, 0], &[], 16);
    assert_eq!(kind_of(&huge, Some(PASSPHRASE)), ErrorKind::Malformed);
    let zero = pbes2_file(salt(), &[0], &[], 16);
    assert_eq!(kind_of(&zero, Some(PASSPHRASE)), ErrorKind::Malformed);
    // The salt.
    let long_salt = tlv(OCTET_STRING, &[5; MAX_KDF_SALT_LEN + 1]);
    assert_eq!(
        kind_of(&pbes2_file(long_salt, &ok, &[], 16), Some(PASSPHRASE)),
        ErrorKind::Malformed
    );
    let max_salt = tlv(OCTET_STRING, &[5; MAX_KDF_SALT_LEN]);
    assert_eq!(
        kind_of(&pbes2_file(max_salt, &ok, &[], 16), Some(PASSPHRASE)),
        ErrorKind::WrongPassphrase
    );
    let other_source = seq(&[tlv(OID, &[0x2a, 0x03])]);
    assert_eq!(
        kind_of(&pbes2_file(other_source, &ok, &[], 16), Some(PASSPHRASE)),
        ErrorKind::Unsupported
    );
    // The key length: 32 for AES-256 is accepted (and the made-up data then
    // fails to decrypt), anything else is malformed.
    let with_length = |n: u8| pbes2_file(salt(), &ok, &[tlv(INTEGER, &[n])], 16);
    assert_eq!(
        kind_of(&with_length(32), Some(PASSPHRASE)),
        ErrorKind::WrongPassphrase
    );
    assert_eq!(
        kind_of(&with_length(16), Some(PASSPHRASE)),
        ErrorKind::Malformed
    );
    // The PRF: HMAC-SHA-256 with NULL is read, HMAC-SHA-512 is unsupported.
    let prf = |last: u8| {
        seq(&[
            tlv(OID, &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x02, last]),
            tlv(NULL, &[]),
        ])
    };
    assert_eq!(
        kind_of(&pbes2_file(salt(), &ok, &[prf(9)], 16), Some(PASSPHRASE)),
        ErrorKind::WrongPassphrase
    );
    assert_eq!(
        kind_of(&pbes2_file(salt(), &ok, &[prf(7)], 16), Some(PASSPHRASE)),
        ErrorKind::WrongPassphrase
    );
    assert_eq!(
        kind_of(&pbes2_file(salt(), &ok, &[prf(11)], 16), Some(PASSPHRASE)),
        ErrorKind::Unsupported
    );
    // The IV.
    assert_eq!(
        kind_of(&pbes2_file(salt(), &ok, &[], 8), Some(PASSPHRASE)),
        ErrorKind::Malformed
    );
}

// spec: RFC1421:4.6.1.3:3 RFC1421:4.6.1.3:4 RFC5915:4:3
// RFC 1421, 4.6.1.3 "DEK-Info Field" and RFC 1423, 1.1 (the padding), with
// OpenSSL's algorithm names and key derivation: RSA PRIVATE KEY and EC
// PRIVATE KEY files encrypted by ssh-keygen -m PEM (AES-128-CBC) and by
// openssl (AES-128, AES-192, AES-256) decrypt to the key of their .pub
// file.
#[test]
fn legacy_encrypted_keys_are_read() {
    for (name, algorithm) in LEGACY {
        check(name, *algorithm);
        assert!(text(name).contains("Proc-Type: 4,ENCRYPTED\nDEK-Info: AES-"));
    }
}

// spec: RFC1421:4.6.1.1:1 RFC1421:4.6.1.1:2 RFC1421:4.6.1.1:3 RFC1421:4.6.1.1:4 RFC1421:4.6.1.1.1:1 RFC1421:4.6.1.3:1 RFC1421:4.6.1.3:2
// RFC 1421, 4.6.1.1 "Proc-Type Field" and 4.6.1.3 "DEK-Info Field":
// Proc-Type comes first and once, with the value "4,ENCRYPTED"; an
// encrypted file has one DEK-Info with an algorithm and an IV.
#[test]
fn legacy_header_fields_are_checked() {
    let good = text("openssl_legacy_rsa_aes128");
    let dek = good.lines().nth(2).unwrap().to_owned();
    assert!(dek.starts_with("DEK-Info: AES-128-CBC,"));
    let iv = dek.rsplit(',').next().unwrap();
    assert_eq!(iv.len(), 32);
    let proc_type = "Proc-Type: 4,ENCRYPTED\n";
    let cases = [
        (
            "DEK-Info first",
            good.replace(
                &format!("{proc_type}{dek}\n"),
                &format!("{dek}\n{proc_type}"),
            ),
        ),
        ("MIC-ONLY", good.replace("4,ENCRYPTED", "4,MIC-ONLY")),
        ("version 3", good.replace("4,ENCRYPTED", "3,ENCRYPTED")),
        ("no DEK-Info", good.replace(&format!("{dek}\n"), "")),
        ("no Proc-Type", good.replace(proc_type, "")),
        (
            "two Proc-Type",
            good.replace(proc_type, &format!("{proc_type}{proc_type}")),
        ),
        (
            "two DEK-Info",
            good.replace(&format!("{dek}\n"), &format!("{dek}\n{dek}\n")),
        ),
        (
            "another field",
            good.replace(proc_type, &format!("{proc_type}Comment: x\n")),
        ),
        ("no IV", good.replace(&format!(",{iv}"), "")),
        ("short IV", good.replace(iv, &iv[..16])),
        ("odd IV", good.replace(iv, &iv[..31])),
        (
            "IV that is not hexadecimal",
            good.replace(iv, &format!("{}zz", &iv[..30])),
        ),
    ];
    for (what, file) in cases {
        assert_ne!(file, good, "{what}");
        assert_eq!(
            kind_of(file.as_bytes(), Some(PASSPHRASE)),
            ErrorKind::Malformed,
            "{what}"
        );
    }
    // The IV in lower case is the same IV.
    let lower = good.replace(iv, &iv.to_lowercase());
    assert!(PrivateKey::from_bytes(lower.as_bytes(), Some(PASSPHRASE)).is_ok());
    // Formats without header fields refuse them.
    for name in ["openssl_pkcs8_ed25519", "openssh_ed25519"] {
        let file = text(name).replacen("-----\n", &format!("-----\n{proc_type}"), 1);
        assert_eq!(
            kind_of(file.as_bytes(), None),
            ErrorKind::Malformed,
            "{name}"
        );
    }
}

// spec: RFC1423:1.1:1
// RFC 1423, 1.1: "DES-CBC" names single DES; OpenSSL's "DES-EDE3-CBC" is
// Triple DES (its old default for key files). aws-lc-rs has both only
// behind a feature we do not enable: Unsupported, and the message names the
// cipher, also when no passphrase is given.
#[test]
fn unsupported_legacy_ciphers_are_named() {
    let des3 = text("openssl_legacy_rsa_des3");
    assert!(des3.contains("DEK-Info: DES-EDE3-CBC,"));
    for (file, name) in [
        (des3.clone(), "DES-EDE3-CBC"),
        (des3.replace("DES-EDE3-CBC", "DES-CBC"), "DES-CBC"),
        (
            des3.replace("DES-EDE3-CBC", "CAMELLIA-128-CBC"),
            "CAMELLIA-128-CBC",
        ),
    ] {
        assert_eq!(
            kind_of(file.as_bytes(), Some(PASSPHRASE)),
            ErrorKind::Unsupported
        );
        assert_eq!(kind_of(file.as_bytes(), None), ErrorKind::Unsupported);
        assert!(message_of(file.as_bytes(), None).contains(name));
    }
}

// spec: RFC8018:6.2.2:5 RFC8018:B.2.5:2
// RFC 8018, 6.2.2 step 5 and B.2.5 (the padding); RFC 1423, 1.1: a wrong
// passphrase decrypts to bytes whose padding is wrong, or (about one time
// in 256) to bytes with valid padding that are no key: both are
// WrongPassphrase, for 300 wrong passphrases on one legacy file and one
// PKCS#8 file. No passphrase is PassphraseRequired.
#[test]
fn wrong_and_missing_passphrases() {
    for (name, _) in ENCRYPTED_PKCS8.iter().chain(LEGACY) {
        let file = data(name);
        assert_eq!(
            kind_of(&file, None),
            ErrorKind::PassphraseRequired,
            "{name}"
        );
        assert_eq!(
            kind_of(&file, Some(b"fsfast-tesT")),
            ErrorKind::WrongPassphrase,
            "{name}"
        );
        assert_eq!(
            kind_of(&file, Some(b"")),
            ErrorKind::WrongPassphrase,
            "{name}"
        );
    }
    for name in [
        "openssl_legacy_rsa_aes128",
        "openssl_pkcs8_ed25519_enc_aes256_sha256",
    ] {
        let file = data(name);
        for i in 0..300 {
            let wrong = format!("wrong passphrase {i}");
            assert_eq!(
                kind_of(&file, Some(wrong.as_bytes())),
                ErrorKind::WrongPassphrase,
                "{name} {i}"
            );
        }
    }
}

// spec: none
// Our deviation from RFC 7468, 10; RFC 5915, 4; RFC 5958, 2 and 3 and RFC
// 5208, 6, which let a reader take BER (their rows say `deviation` and name
// this test): we read DER only (ITU-T X.690, 10.1 and 8.3.2, not in the
// tree). A length in a longer form than needed, an indefinite length, an
// INTEGER with a needless leading byte, a length beyond the data and bytes
// after the structure are refused, in every PEM format.
#[test]
fn der_that_is_not_minimal_is_refused() {
    for name in [
        "pem_rsa_2048",
        "openssl_sec1_p384",
        "openssl_pkcs8_ed25519",
        "openssl_pkcs8_ecdsa_p256",
        "openssl_pkcs8_ed25519_enc_aes256_sha256",
    ] {
        let (label, der) = unarmor(&data(name));
        let passphrase = passphrase(name);
        let (tag, content) = der_items(&der).remove(0);
        assert_eq!(tag, 0x30);
        assert!(PrivateKey::from_bytes(&armor(&label, &tlv(tag, &content)), passphrase).is_ok());
        let len = content.len();
        let with_header = |header: &[u8]| {
            let mut out = header.to_vec();
            out.extend_from_slice(&content);
            armor(&label, &out)
        };
        let mut cases = vec![
            (
                "four length bytes",
                with_header(&[0x30, 0x84, 0, 0, (len >> 8) as u8, len as u8]),
            ),
            (
                "three length bytes",
                with_header(&[0x30, 0x83, 0, (len >> 8) as u8, len as u8]),
            ),
            ("indefinite", {
                let mut file = vec![0x30, 0x80];
                file.extend_from_slice(&content);
                file.extend_from_slice(&[0, 0]);
                armor(&label, &file)
            }),
            (
                "a length beyond the data",
                with_header(&[0x30, 0x84, 0x7f, 0xff, 0xff, 0xff]),
            ),
            (
                "five length bytes",
                with_header(&[0x30, 0x85, 0, 0, 0, (len >> 8) as u8, len as u8]),
            ),
            ("trailing bytes", {
                let mut file = tlv(tag, &content);
                file.push(0);
                armor(&label, &file)
            }),
            ("cut short", armor(&label, &der[..der.len() - 1])),
        ];
        if len < 0x80 {
            cases.push(("long form below 128", with_header(&[0x30, 0x81, len as u8])));
        } else if len < 0x100 {
            cases.push((
                "two bytes below 256",
                with_header(&[0x30, 0x82, 0, len as u8]),
            ));
        }
        // The first field with a needless leading zero byte, where it is
        // an INTEGER (the version).
        let mut fields = der_parts(&content);
        if fields[0][0] == INTEGER {
            let mut padded = vec![0];
            padded.extend_from_slice(&der_items(&fields[0])[0].1);
            fields[0] = tlv(INTEGER, &padded);
            cases.push(("padded INTEGER", armor(&label, &seq(&fields))));
        }
        for (what, file) in cases {
            assert_eq!(
                kind_of(&file, passphrase),
                ErrorKind::Malformed,
                "{name}: {what}"
            );
        }
    }
}

// spec: RFC7468:3:7 OPENSSH-PROTOCOL:5.2:2
// RFC 7468, 3 (the label) and 5 to 13 (labels of other things): only the
// private key labels are read; DSA keys, certificates, public keys and
// anything else are Unsupported and the message names the label.
#[test]
fn unknown_labels_are_unsupported() {
    let (_, der) = unarmor(&data("pem_rsa_2048"));
    for label in [
        "DSA PRIVATE KEY",
        "CERTIFICATE",
        "PUBLIC KEY",
        "X509 CRL",
        "PKCS7",
        "",
    ] {
        let file = armor(label, &der);
        assert_eq!(kind_of(&file, None), ErrorKind::Unsupported, "{label}");
        assert!(message_of(&file, None).contains(&format!("{label:?}")));
    }
}

// spec: none
// What today's code (russh) accepts and we do not: PuTTY's .ppk files.
// Version 3 needs Argon2, which is in none of the kept crates. They are
// Unsupported and the message says how to convert the key.
#[test]
fn putty_files_are_unsupported() {
    let ppk = "PuTTY-User-Key-File-3: ssh-ed25519\nEncryption: none\nComment: x\nPublic-Lines: 2\n";
    assert_eq!(kind_of(ppk.as_bytes(), None), ErrorKind::Unsupported);
    assert!(message_of(ppk.as_bytes(), None).contains("puttygen"));
    let v2 = ppk.replace("File-3", "File-2");
    assert_eq!(
        kind_of(v2.as_bytes(), Some(PASSPHRASE)),
        ErrorKind::Unsupported
    );
}

// spec: RFC7468:2:10
// RFC 7468, 2: a parser may read the contents as another type than the
// label says; ours does not: a PKCS#8 structure under the label RSA PRIVATE
// KEY, and the reverse, is malformed.
#[test]
fn the_label_selects_the_parser() {
    let (_, pkcs8) = unarmor(&data("pkcs8_rsa_2048"));
    let (_, pkcs1) = unarmor(&data("pem_rsa_2048"));
    assert!(PrivateKey::from_bytes(&armor("PRIVATE KEY", &pkcs8), None).is_ok());
    assert_eq!(
        kind_of(&armor("RSA PRIVATE KEY", &pkcs8), None),
        ErrorKind::Malformed
    );
    assert_eq!(
        kind_of(&armor("PRIVATE KEY", &pkcs1), None),
        ErrorKind::Malformed
    );
    assert_eq!(
        kind_of(&armor("EC PRIVATE KEY", &pkcs1), None),
        ErrorKind::Malformed
    );
    assert_eq!(
        kind_of(&armor("OPENSSH PRIVATE KEY", &pkcs1), None),
        ErrorKind::Malformed
    );
}

// spec: RFC7468:2:15
// RFC 7468, 2: a file may hold several blocks. We read the first (a key
// file followed by its certificate is common); the one kind of block that
// may come before it is EC PARAMETERS (the next test). A block of another
// kind in front is not skipped: the file is Unsupported and the message
// names that block's label, not the key's. (OpenSSL and ssh-keygen search
// for the first private key block and would read such a file.)
#[test]
fn only_the_first_block_is_read() {
    let mut file = data("openssl_pkcs8_ed25519");
    file.extend_from_slice(&data("pem_rsa_2048"));
    let key = PrivateKey::from_bytes(&file, None).unwrap();
    assert_eq!(key.public_key(), &public("openssl_pkcs8_ed25519").0);

    let (_, der) = unarmor(&data("pem_rsa_2048"));
    for label in [
        "CERTIFICATE",
        "DSA PARAMETERS",
        "EC PARAMETER",
        "PUBLIC KEY",
    ] {
        let mut file = armor(label, &der);
        file.extend_from_slice(&data("openssl_sec1_p384"));
        assert_eq!(kind_of(&file, None), ErrorKind::Unsupported, "{label}");
        assert!(message_of(&file, None).contains(&format!("{label:?}")));
    }
}

/// DER of the OBJECT IDENTIFIER secp384r1: what `openssl ecparam -name
/// secp384r1` puts in its EC PARAMETERS block.
const SECP384R1_PARAMETERS: &[u8] = &[0x06, 0x05, 0x2b, 0x81, 0x04, 0x00, 0x22];

// spec: none
// What `openssl ecparam -name <curve> -genkey` writes (without -noout): an
// EC PARAMETERS block, then the EC PRIVATE KEY block. `ssh-keygen -y` reads
// such a file, as did russh, so we do: the public key is the one in the
// `.pub` file ssh-keygen wrote. The parameters block is passed over and
// not interpreted, as OpenSSL 4.1.1 and ssh-keygen (OpenSSH 10.6p1 with
// LibreSSL 3.3.6) do: both read a P-256 key that follows parameters naming
// secp384r1 (tried with `ssh-keygen -y` and `openssl ec -pubout`; the key
// block names its own curve). It must be a well-formed block all the same:
// ssh-keygen answers "invalid format" when its base64 text is not.
#[test]
fn ec_parameters_blocks_before_the_key_are_skipped() {
    for (name, algorithm) in [
        ("openssl_sec1_p256_with_params", KeyAlgorithm::EcdsaP256),
        ("openssl_sec1_p384_with_params", KeyAlgorithm::EcdsaP384),
        ("openssl_sec1_p521_with_params", KeyAlgorithm::EcdsaP521),
    ] {
        // What the file is.
        let file = text(name);
        assert!(
            file.starts_with("-----BEGIN EC PARAMETERS-----\n"),
            "{name}"
        );
        assert!(file.contains("-----BEGIN EC PRIVATE KEY-----\n"), "{name}");
        check(name, algorithm);
        // The same with CRLF line ends and with an empty line between the
        // blocks.
        let crlf = file.replace('\n', "\r\n");
        let key = PrivateKey::from_bytes(crlf.as_bytes(), None).unwrap();
        assert_eq!(key.public_key(), &public(name).0, "{name}");
        let spaced = file.replace("-----BEGIN EC PRIVATE", "\n-----BEGIN EC PRIVATE");
        let key = PrivateKey::from_bytes(spaced.as_bytes(), None).unwrap();
        assert_eq!(key.public_key(), &public(name).0, "{name}");
    }

    // Parameters of another curve than the key's: the key's count.
    let mut other_curve = armor("EC PARAMETERS", SECP384R1_PARAMETERS);
    other_curve.extend_from_slice(&data("pem_ecdsa_p256"));
    let key = PrivateKey::from_bytes(&other_curve, None).unwrap();
    assert_eq!(key.public_key(), &public("pem_ecdsa_p256").0);

    // In front of an encrypted key, and more than once.
    let mut twice = armor("EC PARAMETERS", SECP384R1_PARAMETERS);
    twice.extend_from_slice(&armor("EC PARAMETERS", SECP384R1_PARAMETERS));
    twice.extend_from_slice(&data("openssl_legacy_ecdsa_p521_aes256"));
    let key = PrivateKey::from_bytes(&twice, Some(PASSPHRASE)).unwrap();
    assert_eq!(
        key.public_key(),
        &public("openssl_legacy_ecdsa_p521_aes256").0
    );
    assert_eq!(kind_of(&twice, None), ErrorKind::PassphraseRequired);

    // The first key block after the parameters is the one read.
    let mut two_keys = data("openssl_sec1_p256_with_params");
    two_keys.extend_from_slice(&data("pem_rsa_2048"));
    let key = PrivateKey::from_bytes(&two_keys, None).unwrap();
    assert_eq!(key.public_key(), &public("openssl_sec1_p256_with_params").0);

    // Parameters and no key; a parameters block that is not well formed.
    let alone = armor("EC PARAMETERS", SECP384R1_PARAMETERS);
    assert_eq!(kind_of(&alone, None), ErrorKind::Malformed);
    assert!(message_of(&alone, None).contains("EC PARAMETERS"));
    let key_block = text("pem_ecdsa_p256");
    for bad in [
        "-----BEGIN EC PARAMETERS-----\n!!!!\n-----END EC PARAMETERS-----\n",
        "-----BEGIN EC PARAMETERS-----\nBgUrgQQAIg==\n-----END EC PRIVATE KEY-----\n",
        "-----BEGIN EC PARAMETERS-----\n-----END EC PARAMETERS-----\n",
        "-----BEGIN EC PARAMETERS-----\nBgUrgQQAIg==\n",
    ] {
        let file = format!("{bad}{key_block}");
        assert_eq!(
            kind_of(file.as_bytes(), None),
            ErrorKind::Malformed,
            "{bad}"
        );
    }
}

// spec: none
// A `.pub` line of every test key reads back to the blob our private key
// reader derives (ssh-keygen's base64 through our decoder), and the key
// type in front of the line must be the key's.
#[test]
fn public_key_lines_are_read() {
    for name in LOADABLE {
        let line = text(&format!("{name}.pub"));
        let (key, _) = PublicKey::from_openssh_line(&line).unwrap();
        let mut fields = line.split_whitespace();
        assert_eq!(fields.next().unwrap(), key.algorithm().name());
        assert_eq!(base64_decode(fields.next().unwrap()), key.blob(), "{name}");
    }
}
