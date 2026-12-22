//! Damaged key files: every prefix of every test key file, and random bit
//! flips, must give an error (or, for a flip in a part that does not
//! matter, the same key) and never a panic or another key.

// Test code: a panic is a test failure. clippy.toml allows these in `#[test]`
// functions only, so the helpers of an integration test need it spelled out
// (as tests/bignum_proptest.rs and crates/fsfast-ftp/tests do).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod keys_common;

use fsfast_ssh::keys::{PrivateKey, public_key_from_openssh_file};
use keys_common::*;
use proptest::prelude::*;

/// Files we cannot load but must refuse without a panic, too.
const REFUSED: &[&str] = &[
    "openssh_rsa_1024",
    "openssh_ed25519_enc_3des-cbc",
    "openssl_legacy_rsa_des3",
    "openssl_pkcs8_rsa_enc_des3",
    "openssl_pkcs8_rsa_enc_scrypt",
];

fn all_files() -> impl Iterator<Item = &'static str> {
    LOADABLE.iter().chain(REFUSED).copied()
}

/// The lines before the base64 text (the BEGIN line and header fields), the
/// decoded bytes, and the END line.
fn split(file: &[u8]) -> (String, Vec<u8>, String) {
    let text = std::str::from_utf8(file).unwrap();
    let mut head = String::new();
    let mut body = String::new();
    let mut end = String::new();
    for line in text.lines() {
        if line.starts_with("-----END") {
            end = format!("{line}\n");
        } else if line.starts_with("-----BEGIN") || line.contains(':') || line.is_empty() {
            head.push_str(line);
            head.push('\n');
        } else {
            body.push_str(line);
        }
    }
    (head, base64_decode(&body), end)
}

fn join(head: &str, bytes: &[u8], end: &str) -> Vec<u8> {
    format!("{head}{}\n{end}", base64_encode(bytes)).into_bytes()
}

// spec: RFC7468:2:9
// RFC 7468, 2: "Parsers MUST handle non-conforming data gracefully". A key
// file cut off at any byte is an error, for every test key file of every
// format; so is the public-key-only reader's result. (A file that lacks
// only the line break after its END line is complete.)
#[test]
fn every_prefix_of_every_file_is_an_error() {
    let mut prefixes = 0;
    for name in all_files() {
        let file = data(name);
        let complete = file.trim_ascii_end().len();
        for cut in 0..complete {
            let prefix = &file[..cut];
            assert!(
                PrivateKey::from_bytes(prefix, passphrase(name)).is_err(),
                "{name} cut at {cut}"
            );
            assert!(
                public_key_from_openssh_file(prefix).is_err(),
                "{name} cut at {cut}"
            );
            prefixes += 1;
        }
        if LOADABLE.contains(&name) {
            assert!(PrivateKey::from_bytes(&file[..complete], passphrase(name)).is_ok());
        }
    }
    assert!(prefixes > 40_000, "{prefixes}");
}

// spec: RFC7468:2:9 OPENSSH-KEY:1:1
// The same below the framing: the decoded bytes of every test key file cut
// off at any byte, framed again, are an error. This reaches every length
// field of the OpenSSH format (each is checked against the bytes left,
// PROTOCOL.key section 1) and of the DER formats. No cut reaches a key
// derivation: the encrypted part is checked for its length first.
#[test]
fn every_prefix_of_the_decoded_bytes_is_an_error() {
    let mut prefixes = 0;
    for name in all_files() {
        let (head, bytes, end) = split(&data(name));
        assert!(bytes.len() > 40, "{name}");
        if LOADABLE.contains(&name) {
            let whole = join(&head, &bytes, &end);
            assert!(
                PrivateKey::from_bytes(&whole, passphrase(name)).is_ok(),
                "{name}"
            );
        }
        for cut in 0..bytes.len() {
            let file = join(&head, &bytes[..cut], &end);
            assert!(
                PrivateKey::from_bytes(&file, passphrase(name)).is_err(),
                "{name} cut at {cut}"
            );
            prefixes += 1;
        }
    }
    assert!(prefixes > 30_000, "{prefixes}");
}

/// Keys whose file stores no second copy of the public key, so a flipped
/// bit of the private key gives another valid key. For the encrypted one,
/// CBC without a MAC lets a flipped bit of the ciphertext change the seed
/// and leave the structure and the padding intact.
const NO_PUBLIC_COPY: &[&str] = &[
    "openssl_pkcs8_ed25519",
    "openssl_pkcs8_ed25519_enc_aes256_sha256",
    "openssl_sec1_p256_no_public",
    "openssl_sec1_p256_explicit_params",
];

fn flip(bytes: &mut [u8], flips: &[(prop::sample::Index, u8)]) {
    for (index, bit) in flips {
        let at = index.index(bytes.len());
        bytes[at] ^= 1 << (bit % 8);
    }
}

/// The test keys whose loading needs no bcrypt_pbkdf (which takes about a
/// tenth of a second for each try in a debug build).
fn cheap() -> Vec<&'static str> {
    all_files()
        .filter(|name| !(name.starts_with("openssh_") && is_encrypted(name)))
        .collect()
}

fn check_flipped(name: &str, file: &[u8]) -> Result<(), TestCaseError> {
    if let Ok(key) = PrivateKey::from_bytes(file, passphrase(name)) {
        // A flip that does not matter (the comment, the seed of explicit
        // curve parameters, text outside the block): still the same key.
        prop_assert!(
            key.public_key() == &public(name).0 || NO_PUBLIC_COPY.contains(&name),
            "{} loaded as another key",
            name
        );
        prop_assert!(
            key.sign(key.algorithm().signature_algorithms()[0], b"x")
                .is_ok()
        );
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1500))]

    // spec: RFC7468:2:9
    // RFC 7468, 2 (graceful handling) and our own rule that a damaged file
    // never loads as a different key: one to three flipped bits in the
    // decoded bytes of a key file give an error, or the same key when the
    // bits do not matter. Only a file with no second copy of its public
    // key can turn into another key.
    #[test]
    fn flipped_bits_in_the_decoded_bytes(
        which in any::<prop::sample::Index>(),
        flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..4),
    ) {
        let names = cheap();
        let name = names[which.index(names.len())];
        let (head, mut bytes, end) = split(&data(name));
        flip(&mut bytes, &flips);
        check_flipped(name, &join(&head, &bytes, &end))?;
    }

    // spec: RFC7468:2:9
    // The same in the text of the file, which also damages the framing, the
    // header fields and the base64 text.
    #[test]
    fn flipped_bits_in_the_text(
        which in any::<prop::sample::Index>(),
        flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..4),
    ) {
        let names = cheap();
        let name = names[which.index(names.len())];
        let mut file = data(name);
        flip(&mut file, &flips);
        check_flipped(name, &file)?;
        let _ = public_key_from_openssh_file(&file);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(40))]

    // spec: OPENSSH-KEY:3:10
    // OpenSSH PROTOCOL.key, 3 (the check integers) and 4: a flipped bit in
    // an encrypted OpenSSH file (in the salt, the ciphertext or the tag)
    // never gives another key. Few cases, as each may run bcrypt_pbkdf.
    #[test]
    fn flipped_bits_in_encrypted_openssh_files(
        which in any::<prop::sample::Index>(),
        flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..3),
    ) {
        let names: Vec<_> = names("openssh_")
            .filter(|name| is_encrypted(name) && !name.contains("rounds16"))
            .collect();
        let name = names[which.index(names.len())];
        let (head, mut bytes, end) = split(&data(name));
        flip(&mut bytes, &flips);
        check_flipped(name, &join(&head, &bytes, &end))?;
    }
}
