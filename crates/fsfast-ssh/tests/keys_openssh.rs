//! OpenSSH's private key format (`PROTOCOL.key`) against key files written
//! by `ssh-keygen` (tests/data/keys, made by `generate.sh` there) and
//! against variants of them built here.

// Test code: a panic is a test failure. clippy.toml allows these in `#[test]`
// functions only, so the helpers of an integration test need it spelled out
// (as tests/bignum_proptest.rs and crates/fsfast-ftp/tests do).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod keys_common;

use fsfast_ssh::ErrorKind;
use fsfast_ssh::keys::{
    KeyAlgorithm, MAX_BCRYPT_ROUNDS, MAX_KDF_SALT_LEN, MAX_KEY_FILE_LEN, PrivateKey, PublicKey,
    public_key_from_openssh_file,
};
use fsfast_ssh::wire::{self, Reader};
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

fn check_against_ssh_keygen(name: &str, algorithm: KeyAlgorithm) {
    let key = load(name);
    let (public, comment) = public(name);
    assert_eq!(key.public_key(), &public, "{name}");
    assert_eq!(key.algorithm(), algorithm, "{name}");
    assert_eq!(key.comment(), comment, "{name}");
    assert_eq!(public_key_from_openssh_file(&data(name)).unwrap(), public);
}

// spec: OPENSSH-KEY:1:1 OPENSSH-KEY:1:2 OPENSSH-KEY:1:3 OPENSSH-KEY:1:7 OPENSSH-KEY:1:8 OPENSSH-KEY:3:2 OPENSSH-KEY:3:3 OPENSSH-KEY:3:4 OPENSSH-KEY:3:8 OPENSSH-KEY:5:1 OPENSSH-KEY:5:3 SSH-AGENT:3.2.3:1 SSH-AGENT:3.2.3:2 SSH-AGENT:3.2.3:3 RFC8709:4:1 RFC8709:4:2 RFC8709:4:3 OPENSSH-PROTOCOL:5.2:1 RFC8709:2:1
// OpenSSH PROTOCOL.key, 1 "Overall format" and 3 "Unencrypted list of N
// private keys"; draft-ietf-sshm-ssh-agent, 3.2.3 (the Ed25519 private
// encoding); RFC 8709, 4 (the public key blob): an unencrypted Ed25519 key
// written by ssh-keygen gives the public key blob of its .pub file and its
// comment.
#[test]
fn an_ed25519_key_is_read() {
    check_against_ssh_keygen("openssh_ed25519", KeyAlgorithm::Ed25519);
    let (public, _) = public("openssh_ed25519");
    let mut r = Reader::new(public.blob());
    assert_eq!(r.string().unwrap(), b"ssh-ed25519");
    assert_eq!(r.string().unwrap().len(), 32);
    assert!(r.is_empty());
}

// spec: SSH-AGENT:3.2.2:1 SSH-AGENT:3.2.2:3 SSH-AGENT:3.2.2:4 SSH-AGENT:3.2.2:5 RFC5656:3.1:1 RFC5656:3.1:2 RFC5656:3.1:3 RFC5656:3.1:5
// draft-ietf-sshm-ssh-agent, 3.2.2 (the ECDSA private encoding); RFC 5656,
// 3.1 (the public key blob): ECDSA keys on the three curves, written by
// ssh-keygen, give the blob of their .pub file: the key type, the curve
// identifier and the uncompressed point.
#[test]
fn ecdsa_keys_are_read() {
    for (name, algorithm, curve, point_len) in [
        (
            "openssh_ecdsa_p256",
            KeyAlgorithm::EcdsaP256,
            "nistp256",
            65,
        ),
        (
            "openssh_ecdsa_p384",
            KeyAlgorithm::EcdsaP384,
            "nistp384",
            97,
        ),
        (
            "openssh_ecdsa_p521",
            KeyAlgorithm::EcdsaP521,
            "nistp521",
            133,
        ),
    ] {
        check_against_ssh_keygen(name, algorithm);
        let key = load(name);
        let mut r = Reader::new(key.public_key().blob());
        assert_eq!(r.string().unwrap(), algorithm.name().as_bytes());
        assert_eq!(r.string().unwrap(), curve.as_bytes());
        let point = r.string().unwrap();
        assert_eq!((point.len(), point[0]), (point_len, 4));
        assert!(r.is_empty());
    }
}

// spec: SSH-AGENT:3.2.4:1 SSH-AGENT:3.2.4:2 SSH-AGENT:3.2.4:3 SSH-AGENT:3.2.4:4 SSH-AGENT:3.2.4:5 SSH-AGENT:3.2.4:6 RFC4253:6.6:4 RFC4253:6.6:19 RFC8332:3:4 RFC8332:3:5
// draft-ietf-sshm-ssh-agent, 3.2.4 (the RSA private encoding: n, e, d,
// iqmp, p, q); RFC 4253, 6.6 and RFC 8332, 3 (the "ssh-rsa" public key
// blob: e, then n). RSA keys of 2048 and 3072 bits written by ssh-keygen
// give the blob of their .pub file; the two exponents PKCS#1 needs and the
// file lacks are computed by us, and aws-lc refuses a key whose numbers do
// not belong together, so loading proves them (the signing tests prove the
// rest).
#[test]
fn rsa_keys_are_read() {
    for (name, bits) in [("openssh_rsa_2048", 2048), ("openssh_rsa_3072", 3072)] {
        check_against_ssh_keygen(name, KeyAlgorithm::Rsa);
        let key = load(name);
        let mut r = Reader::new(key.public_key().blob());
        assert_eq!(r.string().unwrap(), b"ssh-rsa");
        assert_eq!(r.mpint().unwrap(), [1, 0, 1]);
        assert_eq!(r.mpint().unwrap().len() * 8, bits);
        assert!(r.is_empty());
    }
}

// spec: OPENSSH-KEY:1:4 OPENSSH-KEY:1:5 OPENSSH-KEY:1:6 OPENSSH-KEY:1:10 OPENSSH-KEY:2:1 OPENSSH-KEY:2:2 OPENSSH-KEY:2:3 OPENSSH-KEY:2:4 OPENSSH-KEY:4:1 OPENSSH-KEY:4:2
// OpenSSH PROTOCOL.key, 2 "KDF options for kdfname bcrypt" and 4
// "Encrypted list of N private keys": a key encrypted by ssh-keygen with
// each cipher it can write (-Z) decrypts to the key of its .pub file. This
// proves bcrypt_pbkdf's use, the split of its output into key and IV, each
// cipher, and for the three AEAD names the tag that follows the encrypted
// string.
#[test]
fn every_cipher_ssh_keygen_writes_is_decrypted() {
    for cipher in [
        "aes256-ctr",
        "aes128-ctr",
        "aes192-ctr",
        "aes128-cbc",
        "aes192-cbc",
        "aes256-cbc",
        "aes128-gcm@openssh.com",
        "aes256-gcm@openssh.com",
        "chacha20-poly1305@openssh.com",
    ] {
        let name = format!(
            "openssh_ed25519_enc_{}",
            cipher.trim_end_matches("@openssh.com")
        );
        let fields = OpensshFile::read(&name);
        assert_eq!(fields.cipher, cipher.as_bytes());
        assert_eq!(fields.kdf, b"bcrypt");
        let aead = cipher.contains("gcm") || cipher.contains("poly1305");
        assert_eq!(fields.tail.len(), if aead { 16 } else { 0 }, "{cipher}");
        check_against_ssh_keygen(&name, KeyAlgorithm::Ed25519);
        assert_eq!(load(&name).comment(), format!("enc {cipher}"));
    }
}

// spec: OPENSSH-KEY:4:2 RFC4251:9.4.4:1
// OpenSSH PROTOCOL.key, 4: encrypted keys of the other types (the default
// cipher aes256-ctr), and one with ssh-keygen's former default of 16
// rounds.
#[test]
fn encrypted_keys_of_every_type_are_read() {
    check_against_ssh_keygen("openssh_ecdsa_p256_enc", KeyAlgorithm::EcdsaP256);
    check_against_ssh_keygen("openssh_ecdsa_p384_enc", KeyAlgorithm::EcdsaP384);
    check_against_ssh_keygen("openssh_ecdsa_p521_enc", KeyAlgorithm::EcdsaP521);
    check_against_ssh_keygen("openssh_rsa_2048_enc", KeyAlgorithm::Rsa);
    check_against_ssh_keygen("openssh_ed25519_rounds16", KeyAlgorithm::Ed25519);
}

// spec: none
// OpenSSH's cipher table has one more name, 3des-cbc, which ssh-keygen -Z
// writes; aws-lc-rs has Triple DES only behind a feature we do not enable,
// so the file is refused as unsupported and the message names the cipher.
// An unknown cipher and an unknown key derivation are refused the same way.
#[test]
fn unsupported_ciphers_and_key_derivations_are_named() {
    let file = data("openssh_ed25519_enc_3des-cbc");
    assert_eq!(kind_of(&file, Some(PASSPHRASE)), ErrorKind::Unsupported);
    assert!(message_of(&file, Some(PASSPHRASE)).contains("3des-cbc"));
    // The public key is still readable.
    assert_eq!(
        public_key_from_openssh_file(&file).unwrap(),
        public("openssh_ed25519_enc_3des-cbc").0
    );
    let mut fields = OpensshFile::read("openssh_ed25519_enc_aes256-ctr");
    fields.cipher = b"rot13\n".to_vec();
    assert_eq!(
        kind_of(&fields.file(), Some(PASSPHRASE)),
        ErrorKind::Unsupported
    );
    assert!(message_of(&fields.file(), Some(PASSPHRASE)).contains("rot13?"));
    let mut fields = OpensshFile::read("openssh_ed25519_enc_aes256-ctr");
    fields.kdf = b"scrypt".to_vec();
    assert_eq!(
        kind_of(&fields.file(), Some(PASSPHRASE)),
        ErrorKind::Unsupported
    );
}

// spec: OPENSSH-KEY:3:10
// OpenSSH PROTOCOL.key, 3: the two check integers show whether decryption
// worked. A wrong passphrase gives different integers (AES-CTR and AES-CBC)
// or a failed tag (AES-GCM, chacha20-poly1305): both are WrongPassphrase.
// No passphrase, and an empty one (as in OpenSSH), is PassphraseRequired.
#[test]
fn wrong_and_missing_passphrases() {
    for name in [
        "openssh_ed25519_enc_aes256-ctr",
        "openssh_ed25519_enc_aes128-cbc",
        "openssh_ed25519_enc_aes256-gcm",
        "openssh_ed25519_enc_chacha20-poly1305",
        "openssh_rsa_2048_enc",
    ] {
        let file = data(name);
        assert_eq!(
            kind_of(&file, Some(b"fsfast-tesT")),
            ErrorKind::WrongPassphrase,
            "{name}"
        );
        assert_eq!(
            kind_of(&file, None),
            ErrorKind::PassphraseRequired,
            "{name}"
        );
        assert_eq!(
            kind_of(&file, Some(b"")),
            ErrorKind::PassphraseRequired,
            "{name}"
        );
    }
}

// spec: OPENSSH-KEY:5:2
// OpenSSH PROTOCOL.key, 5 "No encryption": unencrypted keys have an empty
// passphrase; one given by the caller (auth.rs tries the password) is
// ignored.
#[test]
fn a_passphrase_for_an_unencrypted_key_is_ignored() {
    let key = PrivateKey::from_bytes(&data("openssh_ed25519"), Some(b"not needed")).unwrap();
    assert_eq!(key.public_key(), &public("openssh_ed25519").0);
}

// spec: OPENSSH-KEY:3:10
// OpenSSH PROTOCOL.key, 3: in an unencrypted file, check integers that
// differ make the file invalid (there is no passphrase to blame).
#[test]
fn mismatched_check_integers_in_an_unencrypted_file() {
    let mut fields = OpensshFile::read("openssh_ed25519");
    fields.private[3] ^= 1;
    assert_eq!(kind_of(&fields.file(), None), ErrorKind::Malformed);
    assert!(message_of(&fields.file(), None).contains("check integers"));
    fields.private[7] ^= 1;
    assert!(PrivateKey::from_bytes(&fields.file(), None).is_ok());
}

// spec: OPENSSH-KEY:3:1 OPENSSH-KEY:3:6 OPENSSH-KEY:3:7
// OpenSSH PROTOCOL.key, 3: the padding is the bytes 1, 2, 3, ... Any other
// byte, at any position, is refused. Like OpenSSH (private2_check_padding)
// we accept more padding than one block as long as it counts on, and the
// count wraps after 255 as OpenSSH's `i & 0xff` does (the text's "% 255"
// would differ there; OpenSSH's own reader is the evidence).
#[test]
fn the_padding_must_count_from_one() {
    let fields = OpensshFile::read("openssh_ed25519");
    let (body, padding) = fields.split_padding();
    assert!(!padding.is_empty() && padding.len() < 8);
    assert_eq!(padding, (1..=padding.len() as u8).collect::<Vec<_>>());
    for at in 0..padding.len() {
        let mut bad = fields.clone();
        let index = body.len() + at;
        bad.private[index] ^= 0x10;
        assert_eq!(
            kind_of(&bad.file(), None),
            ErrorKind::Malformed,
            "byte {at}"
        );
        assert!(message_of(&bad.file(), None).contains("padding"));
    }
    // Padding of zeros, as a careless writer would produce.
    let mut zeros = fields.clone();
    zeros.private = body.clone();
    zeros.private.resize(fields.private.len(), 0);
    assert_eq!(kind_of(&zeros.file(), None), ErrorKind::Malformed);
    // One more block of padding that counts on is accepted.
    let mut longer = fields.clone();
    for i in padding.len()..padding.len() + 8 {
        longer.private.push(i as u8 + 1);
    }
    assert!(PrivateKey::from_bytes(&longer.file(), None).is_ok());
    // 264 bytes of padding: byte 256 is 0 and byte 257 is 1.
    let mut wrapped = fields.clone();
    wrapped.private = body;
    while !wrapped.private.len().is_multiple_of(8)
        || wrapped.private.len() < fields.private.len() + 256
    {
        let i = wrapped.private.len() - (fields.private.len() - padding.len());
        wrapped.private.push((i + 1) as u8);
    }
    assert!(PrivateKey::from_bytes(&wrapped.file(), None).is_ok());
}

// spec: OPENSSH-KEY:1:7 OPENSSH-KEY:1:9 OPENSSH-KEY:3:5
// OpenSSH PROTOCOL.key, 1: "number of keys N". OpenSSH reads only files
// with one key (sshkey.c: "only one key supported at present"), and so do
// we: zero and two are refused before a key is read, also by the function
// that reads only the public key.
#[test]
fn more_than_one_key_is_refused() {
    for count in [0, 2, u32::MAX] {
        let mut fields = OpensshFile::read("openssh_ed25519");
        fields.key_count = count;
        assert_eq!(
            kind_of(&fields.file(), None),
            ErrorKind::Malformed,
            "{count}"
        );
        assert!(message_of(&fields.file(), None).contains("number of keys"));
        assert!(public_key_from_openssh_file(&fields.file()).is_err());
    }
}

// spec: OPENSSH-KEY:1:8 SSH-AGENT:3.2.3:4 SSH-AGENT:3.2.2:5 SSH-AGENT:3.2.4:3 SSH-AGENT:3.2.4:5
// OpenSSH PROTOCOL.key, 1: the public key in clear text must be the public
// key of the private part (OpenSSH: sshkey_equal). A file whose clear-text
// public key is another key's, whose private part repeats a different
// public key, or whose Ed25519 seed does not give the public key, is
// refused.
#[test]
fn a_public_key_that_does_not_match_is_refused() {
    // Another key of the same type in front.
    let mut swapped = OpensshFile::read("openssh_ed25519");
    swapped.public = OpensshFile::read("openssh_ed25519_enc_aes256-ctr").public;
    assert_eq!(kind_of(&swapped.file(), None), ErrorKind::Malformed);
    assert!(message_of(&swapped.file(), None).contains("does not match"));
    // A key of another type in front.
    let mut other_type = OpensshFile::read("openssh_ed25519");
    other_type.public = OpensshFile::read("openssh_ecdsa_p256").public;
    assert_eq!(kind_of(&other_type.file(), None), ErrorKind::Malformed);
    // Both public copies replaced consistently, so only the seed disagrees:
    // the public key derived from the seed is not the stored one.
    let good = OpensshFile::read("openssh_ed25519");
    let other = OpensshFile::read("openssh_ed25519_enc_aes256-ctr");
    let (good_pk, other_pk) = (&good.public[19..], &other.public[19..]);
    let mut forged = good.clone();
    forged.public = other.public.clone();
    let replaced = forged
        .private
        .windows(32)
        .enumerate()
        .filter(|(_, w)| *w == good_pk)
        .map(|(i, _)| i)
        .collect::<Vec<_>>();
    assert_eq!(replaced.len(), 2);
    for at in replaced {
        forged.private[at..at + 32].copy_from_slice(other_pk);
    }
    assert_eq!(kind_of(&forged.file(), None), ErrorKind::Malformed);
    // The same for ECDSA (the point is not the scalar's) and RSA (the
    // modulus in front differs).
    let mut ecdsa = OpensshFile::read("openssh_ecdsa_p256");
    let other_point = OpensshFile::read("openssh_ecdsa_p256_enc").public;
    let own_point = ecdsa.public.clone();
    let at = ecdsa
        .private
        .windows(65)
        .position(|w| w == &own_point[own_point.len() - 65..])
        .unwrap();
    ecdsa.private[at..at + 65].copy_from_slice(&other_point[other_point.len() - 65..]);
    ecdsa.public = other_point;
    assert_eq!(kind_of(&ecdsa.file(), None), ErrorKind::Malformed);
    let mut rsa = OpensshFile::read("openssh_rsa_2048");
    rsa.public = OpensshFile::read("openssh_rsa_2048_enc").public;
    assert_eq!(kind_of(&rsa.file(), None), ErrorKind::Malformed);
}

// spec: OPENSSH-KEY:5:1 OPENSSH-KEY:5:3 OPENSSH-KEY:2:4 OPENSSH-KEY:1:10 OPENSSH-KEY:1:2
// OpenSSH PROTOCOL.key, 1, 2 and 5: the magic; cipher "none" goes with KDF
// "none" and the reverse; the options of "none" are empty and those of
// "bcrypt" exactly a string and a uint32; the private part is whole cipher
// blocks and nothing follows it (or its tag).
#[test]
fn malformed_headers_are_refused() {
    let plain = || OpensshFile::read("openssh_ed25519");
    let encrypted = || OpensshFile::read("openssh_ed25519_enc_aes256-ctr");
    let cases: Vec<(&str, OpensshFile)> = vec![
        ("magic", {
            let mut f = plain();
            f.magic = b"openssh-key-v2\0".to_vec();
            f
        }),
        ("magic without its zero byte", {
            let mut f = plain();
            f.magic = b"openssh-key-v1".to_vec();
            f
        }),
        ("cipher without kdf", {
            let mut f = encrypted();
            f.kdf = b"none".to_vec();
            f.kdf_options = Vec::new();
            f
        }),
        ("kdf without cipher", {
            let mut f = encrypted();
            f.cipher = b"none".to_vec();
            f
        }),
        ("options for none", {
            let mut f = plain();
            f.kdf_options = vec![0];
            f
        }),
        ("bytes after the bcrypt options", {
            let mut f = encrypted();
            f.kdf_options.push(0);
            f
        }),
        ("bcrypt options cut short", {
            let mut f = encrypted();
            f.kdf_options.pop();
            f
        }),
        ("not whole blocks", {
            let mut f = plain();
            f.private.push(f.private.len() as u8);
            f
        }),
        ("not whole AES blocks", {
            let mut f = encrypted();
            f.private.extend_from_slice(&[0; 8]);
            f
        }),
        ("empty private part", {
            let mut f = plain();
            f.private.clear();
            f
        }),
        ("trailing bytes", {
            let mut f = plain();
            f.tail = vec![0];
            f
        }),
        ("a tag where there is none", {
            let mut f = encrypted();
            f.tail = vec![0; 16];
            f
        }),
        ("a tag cut short", {
            let mut f = OpensshFile::read("openssh_ed25519_enc_aes256-gcm");
            f.tail.pop();
            f
        }),
    ];
    for (what, fields) in cases {
        assert_eq!(
            kind_of(&fields.file(), Some(PASSPHRASE)),
            ErrorKind::Malformed,
            "{what}"
        );
    }
}

// spec: OPENSSH-KEY:2:3
// OpenSSH PROTOCOL.key, 2: "uint32 rounds". The text and OpenSSH set no
// upper limit; ours is MAX_BCRYPT_ROUNDS, checked before anything is
// computed and before the passphrase is asked for: a file one above the
// limit is Unsupported even without a passphrase, a file at the limit gets
// as far as wanting the passphrase, and zero rounds are malformed.
#[test]
fn bcrypt_rounds_are_limited() {
    let with_rounds = |rounds: u32| {
        let mut fields = OpensshFile::read("openssh_ed25519_enc_aes256-ctr");
        fields.kdf_options = OpensshFile::bcrypt_options(&[7; 16], rounds);
        fields.file()
    };
    assert_eq!(MAX_BCRYPT_ROUNDS, 1024);
    assert_eq!(
        kind_of(&with_rounds(MAX_BCRYPT_ROUNDS), None),
        ErrorKind::PassphraseRequired
    );
    for rounds in [MAX_BCRYPT_ROUNDS + 1, u32::MAX] {
        let started = std::time::Instant::now();
        assert_eq!(
            kind_of(&with_rounds(rounds), Some(PASSPHRASE)),
            ErrorKind::Unsupported
        );
        assert_eq!(kind_of(&with_rounds(rounds), None), ErrorKind::Unsupported);
        assert!(message_of(&with_rounds(rounds), None).contains("1024"));
        assert!(started.elapsed().as_secs() < 5, "the rounds were computed");
    }
    assert_eq!(
        kind_of(&with_rounds(0), Some(PASSPHRASE)),
        ErrorKind::Malformed
    );
}

// spec: OPENSSH-KEY:2:2
// OpenSSH PROTOCOL.key, 2: "string salt". Our limits: not empty and at
// most MAX_KDF_SALT_LEN bytes (ssh-keygen writes 16).
#[test]
fn the_bcrypt_salt_is_limited() {
    let with_salt = |len: usize| {
        let mut fields = OpensshFile::read("openssh_ed25519_enc_aes256-ctr");
        fields.kdf_options = OpensshFile::bcrypt_options(&vec![7; len], 2);
        fields.file()
    };
    assert_eq!(
        kind_of(&with_salt(0), Some(PASSPHRASE)),
        ErrorKind::Malformed
    );
    assert_eq!(
        kind_of(&with_salt(MAX_KDF_SALT_LEN + 1), Some(PASSPHRASE)),
        ErrorKind::Malformed
    );
    // At the limit the salt is used: the key derived from it is not the
    // file's, so the check integers differ.
    assert_eq!(
        kind_of(&with_salt(MAX_KDF_SALT_LEN), Some(PASSPHRASE)),
        ErrorKind::WrongPassphrase
    );
}

// spec: none
// Our limit MAX_KEY_FILE_LEN (OpenSSH's MAX_KEY_FILE_SIZE, authfile.c): a
// file one byte larger is refused before it is parsed; at the limit it is
// read (text after the END line is ignored).
#[test]
fn the_file_size_is_limited() {
    let mut file = data("openssh_ed25519");
    file.resize(MAX_KEY_FILE_LEN, b'\n');
    assert!(PrivateKey::from_bytes(&file, None).is_ok());
    assert!(public_key_from_openssh_file(&file).is_ok());
    file.push(b'\n');
    assert_eq!(kind_of(&file, None), ErrorKind::Malformed);
    assert!(public_key_from_openssh_file(&file).is_err());
}

// spec: OPENSSH-KEY:3:3 SSH-AGENT:3.2.1:1 SSH-AGENT:3.2.5:1
// OpenSSH PROTOCOL.key, 3, and draft-ietf-sshm-ssh-agent, 3.2.1 and 3.2.5:
// key types we do not implement (ssh-dss, ssh-ed448, security keys,
// certificates) are Unsupported and the message names the type.
#[test]
fn other_key_types_are_unsupported() {
    for key_type in [
        "ssh-dss",
        "ssh-ed448",
        "sk-ssh-ed25519@openssh.com",
        "ssh-ed25519-cert-v01@openssh.com",
    ] {
        let mut fields = OpensshFile::read("openssh_ed25519");
        let mut blob = Vec::new();
        wire::put_string(&mut blob, key_type.as_bytes()).unwrap();
        wire::put_string(&mut blob, &[1; 32]).unwrap();
        fields.public = blob;
        assert_eq!(
            kind_of(&fields.file(), None),
            ErrorKind::Unsupported,
            "{key_type}"
        );
        assert!(message_of(&fields.file(), None).contains(key_type));
        let err = public_key_from_openssh_file(&fields.file()).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Unsupported);
    }
}

// spec: none
// Our contract for a damaged file: ErrorKind::Malformed, whatever the
// damage. In OpenSSH's format the exponents d mod (p-1) and d mod (q-1)
// are computed by us (the file has d, p and q), and that arithmetic has
// its own preconditions: a prime greater than 1 and operands of at most
// 2048 bytes. A file that breaks them is a malformed file, not a wrong
// argument of the caller (InvalidInput). The check integers of these files
// agree, so for an encrypted file the passphrase was right and the answer
// is the same.
#[test]
fn rsa_numbers_that_cannot_be_used_are_malformed() {
    let fields = OpensshFile::read("openssh_rsa_2048");
    let (body, _) = fields.split_padding();
    // check integers, "ssh-rsa", then n, e, d, iqmp, p, q and the comment.
    let mut r = Reader::new(&body);
    let head = r.take(8).unwrap().to_vec();
    let parts: Vec<Vec<u8>> = (0..8).map(|_| r.string().unwrap().to_vec()).collect();
    assert!(r.is_empty());
    assert_eq!(parts[0], b"ssh-rsa");
    let file = |replace: &[(usize, &[u8])]| {
        let mut parts = parts.clone();
        for (at, with) in replace {
            parts[*at] = with.to_vec();
        }
        let mut private = head.clone();
        for part in &parts {
            wire::put_string(&mut private, part).unwrap();
        }
        let mut pad = 0u8;
        while !private.len().is_multiple_of(8) {
            pad += 1;
            private.push(pad);
        }
        let mut changed = fields.clone();
        changed.private = private;
        changed.file()
    };
    // The helper rebuilds the file it read.
    let key = PrivateKey::from_bytes(&file(&[]), None).unwrap();
    assert_eq!(key.public_key(), &public("openssh_rsa_2048").0);

    const D: usize = 3;
    const P: usize = 5;
    const Q: usize = 6;
    let long = [0x7f; 2049];
    let cases: [(&str, usize, &[u8]); 6] = [
        ("p = 0", P, &[]),
        ("p = 1", P, &[1]),
        ("q = 0", Q, &[]),
        ("q = 1", Q, &[1]),
        ("d of 2049 bytes", D, &long),
        ("p of 2049 bytes", P, &long),
    ];
    for (what, at, with) in cases {
        assert_eq!(
            kind_of(&file(&[(at, with)]), None),
            ErrorKind::Malformed,
            "{what}"
        );
        // A passphrase given for the unencrypted file changes nothing.
        assert_eq!(
            kind_of(&file(&[(at, with)]), Some(PASSPHRASE)),
            ErrorKind::Malformed,
            "{what}"
        );
    }
    // Numbers that can be computed with and are not the key's: aws-lc
    // refuses the key.
    assert_eq!(kind_of(&file(&[(P, &[3])]), None), ErrorKind::Malformed);
    assert_eq!(kind_of(&file(&[(D, &[1])]), None), ErrorKind::Malformed);
}

// spec: none
// The limit MIN_RSA_MODULUS_BITS (aws-lc-rs signs with 2048 to 8192 bits):
// the 1024-bit key ssh-keygen still makes is Unsupported, and the message
// says why. Its public key can still be read.
#[test]
fn a_1024_bit_rsa_key_is_unsupported() {
    let file = data("openssh_rsa_1024");
    assert_eq!(kind_of(&file, None), ErrorKind::Unsupported);
    assert!(message_of(&file, None).contains("1024 bits"));
    assert_eq!(
        public_key_from_openssh_file(&file).unwrap(),
        public("openssh_rsa_1024").0
    );
}

// spec: OPENSSH-KEY:3:4
// OpenSSH PROTOCOL.key, 3: "string comment". A comment that is not UTF-8
// is kept with the bad bytes replaced; an empty comment is empty.
#[test]
fn comments() {
    assert_eq!(load("openssh_rsa_3072").comment(), "");
    let fields = OpensshFile::read("openssh_ed25519");
    let (body, _) = fields.split_padding();
    let comment_at = body.len() - "ed25519 comment".len();
    let mut odd = fields.clone();
    odd.private[comment_at] = 0xff;
    let key = PrivateKey::from_bytes(&odd.file(), None).unwrap();
    assert_eq!(key.comment(), "\u{fffd}d25519 comment");
}

// spec: none
// The public key in clear text (PROTOCOL.key, 1; rows OPENSSH-KEY:1:8) is
// read without the passphrase, as OpenSSH's sshkey_parse_private2_pubkey
// does, for every encrypted test key; PEM files have no such part.
#[test]
fn the_public_key_is_read_without_the_passphrase() {
    for name in names("openssh_") {
        let key = public_key_from_openssh_file(&data(name)).unwrap();
        assert_eq!(key, public(name).0, "{name}");
    }
    let err = public_key_from_openssh_file(&data("pem_rsa_2048")).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Unsupported);
}

// spec: RFC8709:4:3 RFC5656:3.1:3 RFC5656:3.1:6 RFC4253:6.6:9 RFC4253:6.6:10 OPENSSH-PROTOCOL:5.1:2
// RFC 8709, 4; RFC 5656, 3.1; RFC 4253, 6.6: a public key blob is the
// format identifier and the key data, with nothing after it. An Ed25519
// key that is not 32 bytes, a point of the wrong length or in compressed
// form (the MAY of RFC 5656 is not taken), a curve that is not the key
// type's and bytes after the last field are refused.
#[test]
fn public_key_blobs_are_checked() {
    let blob = |parts: &[&[u8]]| {
        let mut out = Vec::new();
        for part in parts {
            wire::put_string(&mut out, part).unwrap();
        }
        out
    };
    assert!(PublicKey::from_blob(&blob(&[b"ssh-ed25519", &[1; 32]])).is_ok());
    for bad in [
        blob(&[b"ssh-ed25519", &[1; 31]]),
        blob(&[b"ssh-ed25519", &[1; 33]]),
        blob(&[b"ssh-ed25519", &[1; 32], b""]),
        blob(&[b"ecdsa-sha2-nistp256", b"nistp384", &[4; 65]]),
        blob(&[b"ecdsa-sha2-nistp256", b"nistp256", &[4; 64]]),
        blob(&[b"ecdsa-sha2-nistp256", b"nistp256", &[2; 33]]),
        blob(&[b"ecdsa-sha2-nistp256", b"nistp256", &[3; 65]]),
        blob(&[b"ssh-rsa", &[1, 0, 1]]),
        blob(&[b"ssh-rsa", &[1, 0, 1], b""]),
        blob(&[b"ssh-rsa", &[0x80], &[1; 256]]),
    ] {
        assert_eq!(
            PublicKey::from_blob(&bad).unwrap_err().kind(),
            ErrorKind::Malformed
        );
    }
    assert!(PublicKey::from_blob(&blob(&[b"ecdsa-sha2-nistp256", b"nistp256", &[4; 65]])).is_ok());
    let (key, comment) = PublicKey::from_openssh_line(
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEB a comment\n",
    )
    .unwrap();
    assert_eq!(key.blob(), blob(&[b"ssh-ed25519", &[1; 32]]));
    assert_eq!(comment, "a comment");
    assert!(
        PublicKey::from_openssh_line(
            "ssh-rsa AAAAC3NzaC1lZDI1NTE5AAAAIAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEB"
        )
        .is_err()
    );
    assert!(PublicKey::from_openssh_line("ssh-ed25519").is_err());
}

// spec: none
// Our contract (the brief: secrets are never printed): Debug of a key shows
// the type and the comment, and nothing of the key.
#[test]
fn debug_prints_no_key_material() {
    let key = load("openssh_ed25519");
    let text = format!("{key:?} {:?}", key.public_key());
    assert!(text.contains("ssh-ed25519") && text.contains("ed25519 comment"));
    assert!(text.len() < 160, "{text}");
}

// spec: RFC5656:6.1:1 RFC5656:6.1:2 OPENSSH-PROTOCOL:1.4:2 RFC5656:9:4
// RFC 5656, 6.1: the identifiers are "nistp256", "nistp384", and
// "nistp521", compared as they are; a curve identified by its OID is not
// implemented. OpenSSH PROTOCOL, 1.4: only these three curves. A key blob
// that names another curve (nistp192 is smaller than any we take, RFC
// 5656, 9 asks for at least 160 bits), another spelling or an OID is no
// key. Deviation from RFC 5656, 10.2: the RECOMMENDED curves (nistp192,
// nistp224 and the binary curves) are not implemented; OpenSSH has none.
#[test]
fn only_the_three_nist_identifiers_name_a_curve() {
    let blob = |curve: &str, point: usize| {
        let mut out = Vec::new();
        let algorithm = format!("ecdsa-sha2-{curve}");
        wire::put_string(&mut out, algorithm.as_bytes()).unwrap();
        wire::put_string(&mut out, curve.as_bytes()).unwrap();
        let mut q = vec![4; point];
        q[0] = 4;
        wire::put_string(&mut out, &q).unwrap();
        out
    };
    for (curve, point) in [("nistp256", 65), ("nistp384", 97), ("nistp521", 133)] {
        assert!(PublicKey::from_blob(&blob(curve, point)).is_ok(), "{curve}");
    }
    for (curve, point) in [
        ("NISTP256", 65),
        ("Nistp384", 97),
        ("nistp192", 49),
        ("nistp224", 57),
        ("secp256r1", 65),
        ("1.2.840.10045.3.1.7", 65),
        ("1.3.132.0.34", 97),
        ("curve25519", 33),
        ("nistk163", 43),
        ("nistk233", 61),
        ("nistb233", 61),
        ("nistk283", 73),
        ("nistk409", 105),
        ("nistb409", 105),
        ("nistt571", 145),
    ] {
        let e = PublicKey::from_blob(&blob(curve, point)).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{curve}: {e}");
    }
}
