//! Signatures made with the test keys, against signatures of the same data
//! made by `ssh-keygen -Y sign` and `openssl` (tests/data/keys,
//! `generate.sh` there), and, when `FSFAST_TEST_SSH_KEYGEN=1`, checked by
//! the system's `ssh-keygen -Y verify`.

// Test code: a panic is a test failure. clippy.toml allows these in `#[test]`
// functions only, so the helpers of an integration test need it spelled out
// (as tests/bignum_proptest.rs and crates/fsfast-ftp/tests do).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod keys_common;

use fsfast_ssh::ErrorKind;
use fsfast_ssh::keys::KeyAlgorithm;
use fsfast_ssh::wire::{self, Reader};
use keys_common::*;

/// The names of `LOADABLE` that have a signature file of ssh-keygen and
/// this key type.
fn with_sshsig(algorithm: fn(KeyAlgorithm) -> bool) -> Vec<&'static str> {
    let names: Vec<_> = LOADABLE
        .iter()
        .copied()
        .filter(|name| dir().join(format!("{name}.sshsig")).exists())
        .filter(|name| algorithm(public(name).0.algorithm()))
        .collect();
    assert!(names.len() >= 4, "{names:?}");
    names
}

// spec: RFC8709:6:1 RFC8709:6:2 RFC8709:6:3 RFC8709:3:1 RFC4253:6.6:12 RFC8709:5:1
// RFC 8709, 6 "Signature Format": string "ssh-ed25519", string signature
// (64 bytes). Ed25519 is deterministic, so our signature blob over the data
// `ssh-keygen -Y sign` signed must equal the one in its signature file, for
// every Ed25519 test key (plain, and encrypted with each cipher).
#[test]
fn ed25519_signatures_equal_ssh_keygens() {
    let data = sshsig_signed_data();
    let names = with_sshsig(|a| a == KeyAlgorithm::Ed25519);
    assert!(names.len() >= 11, "{names:?}");
    for name in names {
        let key = load(name);
        let theirs = sshsig(name);
        assert_eq!(theirs.hash_algorithm, b"sha512");
        assert_eq!(theirs.public_key, key.public_key().blob(), "{name}");
        let ours = key.sign("ssh-ed25519", &data).unwrap();
        assert_eq!(ours, theirs.signature, "{name}");
        let mut r = Reader::new(&ours);
        assert_eq!(r.string().unwrap(), b"ssh-ed25519");
        assert_eq!(r.string().unwrap().len(), 64);
        assert!(r.is_empty());
    }
}

// spec: RFC8709:6:3
// RFC 8709, 6: the signature is that of RFC 8032. The key openssl made
// (PKCS#8, plain and encrypted) signs message.txt to the bytes `openssl
// pkeyutl -sign -rawin` wrote.
#[test]
fn ed25519_signatures_equal_openssls() {
    let message = data("message.txt");
    let expected = data("openssl_pkcs8_ed25519.ed25519.sig");
    assert_eq!(expected.len(), 64);
    for name in [
        "openssl_pkcs8_ed25519",
        "openssl_pkcs8_ed25519_enc_aes256_sha256",
    ] {
        let blob = load(name).sign("ssh-ed25519", &message).unwrap();
        let mut r = Reader::new(&blob);
        r.string().unwrap();
        assert_eq!(r.string().unwrap(), expected, "{name}");
    }
}

// spec: RFC8332:3:1 RFC8332:3:2 RFC8332:3:6 RFC8332:3:7 RFC8332:3:8 RFC8332:3:9 RFC8332:3:10 RFC8332:3:11 RFC8017:A.1.2:5 RFC8017:A.1.2:8 RFC8017:A.1.2:9 SSH-AGENT:3.2.4:4 SSH-AGENT:3.2.4:6
// RFC 8332, 3: "rsa-sha2-256" and "rsa-sha2-512" are RSASSA-PKCS1-v1_5 with
// SHA-256 and SHA-512, encoded as string name, string s, with s as long as
// the modulus. The scheme is deterministic: for every RSA test key that
// ssh-keygen signed with (OpenSSH format, where we compute the two CRT
// exponents ourselves; PKCS#1; PKCS#8; encrypted ones) our rsa-sha2-512
// blob equals ssh-keygen's, and for pem_rsa_2048 both algorithms equal
// what `openssl dgst -sign` wrote. The same against openssl for the keys
// with p < q and with e = 3 (UNUSUAL_RSA), which are also among those
// ssh-keygen signed with.
#[test]
fn rsa_signatures_equal_ssh_keygens() {
    let data = sshsig_signed_data();
    let names = with_sshsig(|a| a == KeyAlgorithm::Rsa);
    assert!(names.contains(&"openssh_rsa_2048") && names.contains(&"openssh_rsa_3072"));
    assert!(names.contains(&"openssh_rsa_2048_enc") && names.contains(&"pkcs8_rsa_2048_enc"));
    for name in UNUSUAL_RSA {
        assert!(names.contains(name), "{name}");
    }
    for name in names {
        let key = load(name);
        let theirs = sshsig(name);
        assert_eq!(theirs.public_key, key.public_key().blob(), "{name}");
        let ours = key.sign("rsa-sha2-512", &data).unwrap();
        assert_eq!(ours, theirs.signature, "{name}");
    }
    let message = keys_common::data("message.txt");
    for name in ["pem_rsa_2048"].iter().chain(UNUSUAL_RSA) {
        let key = load(name);
        for algorithm in ["rsa-sha2-256", "rsa-sha2-512"] {
            let expected = keys_common::data(&format!("{name}.{algorithm}.sig"));
            let blob = key.sign(algorithm, &message).unwrap();
            let mut r = Reader::new(&blob);
            assert_eq!(r.string().unwrap(), algorithm.as_bytes());
            let s = r.string().unwrap();
            assert_eq!(s.len(), 256);
            assert_eq!(s, expected, "{name}: {algorithm}");
            assert!(r.is_empty());
        }
    }
}

// spec: none
// What the test keys of UNUSUAL_RSA are, read from the files by the test
// helpers: openssl and ssh-keygen write p > q and e = 65537, and every
// other RSA test key is like that; these are the ones that are not. (RFC
// 8017, 3.2, asks for neither.) Without this the signature tests above and
// below could lose the two cases unnoticed when the keys are made anew.
#[test]
fn the_unusual_rsa_keys_are_what_their_names_say() {
    let exponent = |name: &str| {
        let (key, _) = public(name);
        let mut r = Reader::new(key.blob());
        r.string().unwrap();
        r.mpint().unwrap().to_vec()
    };
    let larger_first = |name: &str| {
        let (p, q) = rsa_primes(name);
        assert_ne!(p, q, "{name}");
        (p.len(), p.as_slice()) > (q.len(), q.as_slice())
    };
    for name in ["pem_rsa_2048", "openssh_rsa_2048", "openssl_pkcs8_rsa_2048"] {
        assert!(larger_first(name), "{name}");
        assert_eq!(exponent(name), [1, 0, 1], "{name}");
    }
    for name in ["pem_rsa_2048_p_lt_q", "openssh_rsa_2048_p_lt_q"] {
        assert!(!larger_first(name), "{name}");
        assert_eq!(exponent(name), [1, 0, 1], "{name}");
        // The same key pair as the key it was made from.
        assert_eq!(public(name).0, public("pem_rsa_2048").0, "{name}");
    }
    for name in ["openssl_pkcs8_rsa_2048_e3", "openssh_rsa_2048_e3"] {
        assert!(larger_first(name), "{name}");
        assert_eq!(exponent(name), [3], "{name}");
    }
}

// spec: RFC5656:3.1.1:1 RFC5656:3.1.1:2 RFC5656:3.1.2:1 RFC5656:3.1.2:3 RFC5656:3.1.2:4 RFC5656:3.1.2:5 RFC5656:3.1.2:6
// RFC 5656, 3.1.2 "Signature Encoding": string "ecdsa-sha2-[identifier]",
// string (mpint r, mpint s), over the hash the curve has in 6.2.1. ECDSA
// signatures differ each time, so they are verified: the verifier of this
// test (aws-lc-rs's, fed the public key of the .pub file) first accepts the
// signature ssh-keygen made, which shows it reads the encoding and uses the
// hash as OpenSSH does, and then ours over the same data; it refuses ours
// over other data. FSFAST_TEST_SSH_KEYGEN=1 adds ssh-keygen's own verdict
// (ssh_keygen_verifies_our_signatures).
#[test]
fn ecdsa_signatures_verify_like_ssh_keygens() {
    let data = sshsig_signed_data();
    let names = with_sshsig(|a| !matches!(a, KeyAlgorithm::Ed25519 | KeyAlgorithm::Rsa));
    assert!(names.len() >= 15, "{names:?}");
    let mut curves = std::collections::HashSet::new();
    for name in names {
        let key = load(name);
        let (public, _) = public(name);
        let algorithm = public.algorithm().name();
        curves.insert(algorithm);
        let theirs = sshsig(name);
        assert_eq!(theirs.public_key, public.blob(), "{name}");
        verify(&public, algorithm, &data, &theirs.signature).unwrap();
        for _ in 0..8 {
            let ours = key.sign(algorithm, &data).unwrap();
            verify(&public, algorithm, &data, &ours).unwrap();
            assert!(verify(&public, algorithm, b"other data", &ours).is_err());
            // r and s are mpints: no needless leading zero byte, and a zero
            // byte in front when the top bit is set (the reader refuses
            // anything else).
            let mut r = Reader::new(&ours);
            assert_eq!(r.string().unwrap(), algorithm.as_bytes());
            let mut inner = Reader::new(r.string().unwrap());
            let width = (public.blob().len() - 40) / 2;
            assert!(inner.mpint().unwrap().len() <= width);
            assert!(inner.mpint().unwrap().len() <= width);
            assert!(inner.is_empty() && r.is_empty());
        }
    }
    assert_eq!(curves.len(), 3);
}

// spec: none
// Our contract: every key we can load signs with each of its signature
// algorithms and the signature verifies under the public key of its .pub
// file (which ssh-keygen or openssl derived), and not under another key's.
#[test]
fn every_test_key_signs() {
    let message = b"every key signs this";
    let other_ed25519 = public("openssh_ed25519_rounds16").0;
    for name in LOADABLE {
        let key = load(name);
        let (public, _) = public(name);
        for algorithm in key.algorithm().signature_algorithms() {
            let blob = key.sign(algorithm, message).unwrap();
            verify(&public, algorithm, message, &blob).unwrap_or_else(|e| panic!("{name}: {e}"));
            if key.algorithm() == KeyAlgorithm::Ed25519 && public != other_ed25519 {
                assert!(verify(&other_ed25519, algorithm, message, &blob).is_err());
            }
        }
    }
}

// spec: RFC8017:4.1:2 RFC8017:4.1:3 RFC8017:4.1:4 RFC8017:4.2:1 RFC8017:5.2.1:1 RFC8017:5.2.1:2 RFC8017:5.2.1:3 RFC8017:5.2.1:7 RFC8017:5.2.1:9 RFC8017:5.2.1:10 RFC8017:8.2.1:1 RFC8017:8.2.1:2 RFC8017:8.2.1:5 RFC8017:8.2.1:6 RFC8017:8.2.1:7 RFC8017:8.2.1:8 RFC8017:8.2.1:9 RFC8017:9.2:1 RFC8017:9.2:16 RFC4253:6.6:20 RFC4253:6.6:21 RFC4253:6.6:22
// RFC 4253, 6.6: an "ssh-rsa" signature is `string "ssh-rsa", string
// rsa_signature_blob`, the blob being s of "the RSASSA-PKCS1-v1_5 scheme
// ... using the SHA-1 hash". RFC 8017, 8.2.1: S = I2OSP(RSASP1(K,
// OS2IP(EMSA-PKCS1-V1_5-ENCODE(M, k))), k), k octets. The scheme is
// deterministic, so our own RSA code must give exactly the bytes `openssl
// dgst -sha1 -sign` wrote for the same key and message: keys of 2048, 3072
// and 4096 bits, read from PKCS#1 and from OpenSSH files (for which dP and
// dQ are computed by us), and keys with p < q (m1 - m2 is then reduced
// modulo the smaller number) and with e = 3 (UNUSUAL_RSA). A second message is checked by aws-lc's
// verifier (keys::verify), which shares nothing with the signing code.
#[test]
fn ssh_rsa_sha1_signatures_equal_openssls() {
    let message = keys_common::data("message.txt");
    for (name, bits) in [
        ("pem_rsa_2048", 2048),
        ("openssh_rsa_2048", 2048),
        ("openssh_rsa_3072", 3072),
        ("openssh_rsa_4096", 4096),
        ("pem_rsa_2048_p_lt_q", 2048),
        ("openssh_rsa_2048_p_lt_q", 2048),
        ("openssl_pkcs8_rsa_2048_e3", 2048),
        ("openssh_rsa_2048_e3", 2048),
    ] {
        let key = load(name);
        let expected = keys_common::data(&format!("{name}.ssh-rsa.sig"));
        assert_eq!(expected.len(), bits / 8, "{name}");
        let blob = key.sign_ssh_rsa_sha1(&message).unwrap();
        let mut r = Reader::new(&blob);
        assert_eq!(r.string().unwrap(), b"ssh-rsa", "{name}");
        assert_eq!(r.string().unwrap(), expected, "{name}");
        assert!(r.is_empty());
        // Signing again gives the same bytes (another blinding factor).
        assert_eq!(key.sign_ssh_rsa_sha1(&message).unwrap(), blob, "{name}");

        for other in [&b""[..], b"a", &[0x5a; 3000]] {
            let blob = key.sign_ssh_rsa_sha1(other).unwrap();
            fsfast_ssh::keys::verify::verify(key.public_key(), "ssh-rsa", other, &blob)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            // Not a signature of another message, nor under a SHA-2 name.
            assert!(
                fsfast_ssh::keys::verify::verify(key.public_key(), "ssh-rsa", b"else", &blob)
                    .is_err()
            );
            let mut renamed = Vec::new();
            wire::put_string(&mut renamed, b"rsa-sha2-256").unwrap();
            let mut r = Reader::new(&blob);
            r.string().unwrap();
            wire::put_string(&mut renamed, r.string().unwrap()).unwrap();
            assert!(
                fsfast_ssh::keys::verify::verify(key.public_key(), "rsa-sha2-256", other, &renamed)
                    .is_err()
            );
        }
    }
    // A signature representative with a leading zero byte keeps it: the
    // signature is k bytes, not the shortest form of the integer.
    let message = keys_common::data("message_leading_zero.txt");
    let expected = keys_common::data("pem_rsa_2048.ssh-rsa.leading-zero.sig");
    assert_eq!((expected.len(), expected[0]), (256, 0));
    let blob = load("pem_rsa_2048").sign_ssh_rsa_sha1(&message).unwrap();
    let mut r = Reader::new(&blob);
    r.string().unwrap();
    assert_eq!(r.string().unwrap(), expected);

    // Only an RSA key signs so.
    for name in ["openssh_ed25519", "openssh_ecdsa_p256"] {
        let err = load(name).sign_ssh_rsa_sha1(b"x").unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput, "{name}");
    }
}

// spec: RFC8017:5.2.1:3
// RFC 8017, 5.2.1: the output is the "signature representative, an
// integer between 0 and n - 1" of the scheme, which another
// implementation must accept. An independent verifier for the SHA-1
// signatures: `openssl dgst -sha1 -verify` with the public key `ssh-keygen -e -m PKCS8` writes accepts
// what we sign, for a message openssl never signed. Skipped with a message
// where the two programs are missing.
#[test]
fn ssh_rsa_sha1_signatures_verify_with_openssl() {
    use std::process::Command;
    let dir = std::env::temp_dir().join(format!("fsfast-ssh-rsa-sha1-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let message = b"a message that openssl did not sign\n";
    std::fs::write(dir.join("message"), message).unwrap();
    let mut verified = 0;
    for name in [
        "openssh_rsa_2048",
        "openssh_rsa_3072",
        "openssh_rsa_4096",
        "openssh_rsa_2048_p_lt_q",
        "openssh_rsa_2048_e3",
    ] {
        let public = Command::new("ssh-keygen")
            .args(["-e", "-m", "PKCS8", "-f"])
            .arg(keys_common::dir().join(format!("{name}.pub")))
            .output();
        let Ok(public) = public else {
            eprintln!("skipped: ssh-keygen is not installed");
            break;
        };
        assert!(public.status.success(), "{name}");
        std::fs::write(dir.join("public.pem"), public.stdout).unwrap();
        let blob = load(name).sign_ssh_rsa_sha1(message).unwrap();
        let mut r = Reader::new(&blob);
        r.string().unwrap();
        std::fs::write(dir.join("signature"), r.string().unwrap()).unwrap();
        let run = |signature: &str| {
            Command::new("openssl")
                .args(["dgst", "-sha1", "-verify"])
                .arg(dir.join("public.pem"))
                .arg("-signature")
                .arg(dir.join(signature))
                .arg(dir.join("message"))
                .output()
        };
        let Ok(out) = run("signature") else {
            eprintln!("skipped: openssl is not installed");
            break;
        };
        assert!(
            out.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        // The check can fail: one changed byte is refused.
        let mut wrong = std::fs::read(dir.join("signature")).unwrap();
        wrong[40] ^= 1;
        std::fs::write(dir.join("wrong"), wrong).unwrap();
        assert!(!run("wrong").unwrap().status.success(), "{name}");
        verified += 1;
    }
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!("verified by openssl: {verified} keys");
}

// spec: none
// The names sign() takes. "ssh-rsa" (RSASSA-PKCS1-v1_5 with SHA-1, RFC
// 4253, 6.6) is Unsupported there, so that no caller gets a SHA-1
// signature by passing a name on: it has its own method,
// sign_ssh_rsa_sha1. A name that is not the key's is InvalidInput.
#[test]
fn signature_algorithm_names() {
    let rsa = load("pem_rsa_2048");
    let err = rsa.sign("ssh-rsa", b"x").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Unsupported);
    assert!(err.message().contains("SHA-1"));
    assert_eq!(
        rsa.algorithm().signature_algorithms(),
        ["rsa-sha2-512", "rsa-sha2-256"]
    );
    for (name, wrong) in [
        ("pem_rsa_2048", "ssh-ed25519"),
        ("pem_rsa_2048", "rsa-sha2-384"),
        ("openssh_ed25519", "rsa-sha2-256"),
        ("openssh_ed25519", "ssh-ed448"),
        ("openssh_ecdsa_p256", "ecdsa-sha2-nistp384"),
        ("openssh_ecdsa_p384", "ssh-ed25519"),
        ("openssh_ecdsa_p521", ""),
    ] {
        let err = load(name).sign(wrong, b"x").unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput, "{name} as {wrong}");
    }
    for name in [
        "openssh_ed25519",
        "openssh_ecdsa_p256",
        "openssh_ecdsa_p384",
        "openssh_ecdsa_p521",
    ] {
        let key = load(name);
        assert_eq!(
            key.algorithm().signature_algorithms(),
            [key.algorithm().name()]
        );
    }
}

// spec: none
// An independent verifier for everything, ECDSA included: the system's
// `ssh-keygen -Y verify` (OpenSSH's PROTOCOL.sshsig) accepts a signature
// file built from our signature, for every loadable key and each of its
// algorithms. It needs ssh-keygen 8.1 or later, so it runs only when
// FSFAST_TEST_SSH_KEYGEN=1.
#[test]
fn ssh_keygen_verifies_our_signatures() {
    if std::env::var("FSFAST_TEST_SSH_KEYGEN").as_deref() != Ok("1") {
        eprintln!("skipped: set FSFAST_TEST_SSH_KEYGEN=1 to verify with the system's ssh-keygen");
        return;
    }
    use std::io::Write;
    use std::process::{Command, Stdio};
    let scratch = std::env::temp_dir().join(format!("fsfast-ssh-keys-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).unwrap();
    let message = data("message.txt");
    let signed = sshsig_signed_data();
    let mut verified = 0;
    for name in LOADABLE {
        let key = load(name);
        let line = String::from_utf8(data(&format!("{name}.pub"))).unwrap();
        let mut fields = line.split_whitespace();
        let allowed = scratch.join("allowed_signers");
        let entry = format!(
            "fsfast-test {} {}\n",
            fields.next().unwrap(),
            fields.next().unwrap()
        );
        std::fs::write(&allowed, entry).unwrap();
        for algorithm in key.algorithm().signature_algorithms() {
            let mut file = b"SSHSIG".to_vec();
            wire::put_u32(&mut file, 1);
            wire::put_string(&mut file, key.public_key().blob()).unwrap();
            wire::put_string(&mut file, NAMESPACE).unwrap();
            wire::put_string(&mut file, b"").unwrap();
            wire::put_string(&mut file, b"sha512").unwrap();
            wire::put_string(&mut file, &key.sign(algorithm, &signed).unwrap()).unwrap();
            let path = scratch.join("message.sig");
            std::fs::write(&path, armor("SSH SIGNATURE", &file)).unwrap();
            let run = |input: &[u8]| {
                let mut child = Command::new("ssh-keygen")
                    .args([
                        "-Y",
                        "verify",
                        "-I",
                        "fsfast-test",
                        "-n",
                        "fsfast-test",
                        "-f",
                    ])
                    .arg(&allowed)
                    .arg("-s")
                    .arg(&path)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                child.stdin.take().unwrap().write_all(input).unwrap();
                child.wait_with_output().unwrap()
            };
            let good = run(&message);
            assert!(good.status.success(), "{name} {algorithm}: {good:?}");
            assert!(
                !run(b"another message\n").status.success(),
                "{name} {algorithm}"
            );
            verified += 1;
        }
    }
    std::fs::remove_dir_all(&scratch).unwrap();
    eprintln!("ssh-keygen verified {verified} signatures");
    assert!(verified > LOADABLE.len());
}
