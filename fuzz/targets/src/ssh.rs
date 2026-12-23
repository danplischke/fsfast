//! Targets for `fsfast-ssh`: key files and public keys, the wire types and
//! the key exchange messages, and the `finish` step of every key exchange
//! method with a server value chosen by the fuzzer.
//!
//! The state machines of the crate (`transport`, `auth`, `channel`) and
//! the `agent` codec are in `ssh_transport.rs` and `ssh_session.rs`.

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use fsfast_ssh::ErrorKind;
use fsfast_ssh::kex::dh::{self, DhClient, GexRequest, Group};
use fsfast_ssh::kex::ecdh::EcdhClient;
use fsfast_ssh::kex::hybrid_mlkem::{self, MlKem768X25519Client};
use fsfast_ssh::kex::{Method, Reply, SharedSecret, encode_init};
use fsfast_ssh::keys::verify::{SIGNATURE_ALGORITHMS, key_algorithm_of, verify};
use fsfast_ssh::keys::{PrivateKey, PublicKey, public_key_from_openssh_file};
use fsfast_ssh::wire::{Reader, put_mpint, put_string};

use crate::alloc::{Budget, check};
use crate::naive;

/// The passphrase of every encrypted key under
/// `crates/fsfast-ssh/tests/data/keys` (its README).
const PASSPHRASE: &[u8] = b"fsfast-test";

/// The target runs the key derivation of an encrypted file only up to
/// these work factors, so that the fuzzer keeps its speed and the replay
/// test (an unoptimised build) its seconds: a file may ask for up to
/// `keys::MAX_BCRYPT_ROUNDS` and `keys::MAX_PBKDF2_ITERATIONS`, which is
/// seconds per file. `ssh-keygen` writes 16 or 24
/// rounds, the test keys have 2; OpenSSL writes 2048 iterations.
const FUZZ_MAX_BCRYPT_ROUNDS: u64 = 4;
const FUZZ_MAX_PBKDF2_ITERATIONS: u64 = 16_384;

/// Reading a key file without running a key derivation is parsing and at
/// most one consistency check of the key by aws-lc. Far above what that
/// takes on a loaded machine, far below libFuzzer's ten-second timeout.
const PARSE_TIME_LIMIT: Duration = Duration::from_secs(3);

/// The message the signature checks sign and verify.
const MESSAGE: &[u8] = b"fsfast fuzz";

// ---------------------------------------------------------------------
// An independent, lenient reading of a key file, only to find the work
// factor of its key derivation before the crate is asked to run it.
// ---------------------------------------------------------------------

/// The label and the decoded body of the first PEM block, read leniently
/// (any white space, any padding).
fn pem_body(file: &[u8]) -> Option<(&[u8], Vec<u8>)> {
    let mut lines = file
        .split(|b| *b == b'\n' || *b == b'\r')
        .map(|l| l.trim_ascii())
        .filter(|l| !l.is_empty());
    let label = lines
        .by_ref()
        .find_map(|l| l.strip_prefix(b"-----BEGIN ")?.strip_suffix(b"-----"))?;
    let mut bits = 0u32;
    let mut have = 0;
    let mut out = Vec::new();
    for line in lines {
        if line.starts_with(b"-----") {
            break;
        }
        if line.contains(&b':') {
            continue;
        }
        for &c in line {
            let v = match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => continue,
            };
            bits = bits << 6 | u32::from(v);
            have += 6;
            if have >= 8 {
                have -= 8;
                out.push((bits >> have) as u8);
            }
        }
    }
    Some((label, out))
}

/// One DER element: its tag and content, and what follows it.
fn der(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let (digits, rest) = rest.split_at_checked(usize::from(first & 0x7f))?;
        let mut len = 0usize;
        for d in digits {
            len = len.checked_mul(256)?.checked_add(usize::from(*d))?;
        }
        (len, rest)
    };
    let (content, rest) = rest.split_at_checked(len)?;
    Some((tag, content, rest))
}

/// The work factor a key file asks for.
#[derive(Debug, PartialEq, Eq)]
enum KdfCost {
    /// No iterated key derivation (unencrypted, or the legacy PEM
    /// encryption with its single MD5 round).
    Cheap,
    Bcrypt(u64),
    Pbkdf2(u64),
    /// The file's derivation could not be located.
    Unknown,
}

fn kdf_cost(file: &[u8]) -> KdfCost {
    let Some((label, body)) = pem_body(file) else {
        return KdfCost::Cheap;
    };
    match label {
        b"OPENSSH PRIVATE KEY" => (|| {
            let mut r = Reader::new(body.strip_prefix(b"openssh-key-v1\0")?);
            r.string().ok()?;
            let kdf = r.string().ok()?;
            let mut options = Reader::new(r.string().ok()?);
            if kdf != b"bcrypt" {
                return Some(KdfCost::Cheap);
            }
            options.string().ok()?;
            Some(KdfCost::Bcrypt(u64::from(options.u32().ok()?)))
        })()
        .unwrap_or(KdfCost::Unknown),
        b"ENCRYPTED PRIVATE KEY" => (|| {
            // EncryptedPrivateKeyInfo { AlgorithmIdentifier { PBES2,
            // PBES2-params { AlgorithmIdentifier { PBKDF2, PBKDF2-params {
            // salt, iterationCount, .. } }, .. } }, .. }
            let (_, info, _) = der(&body)?;
            let (_, algorithm, _) = der(info)?;
            let (_, _oid, rest) = der(algorithm)?;
            let (_, params, _) = der(rest)?;
            let (_, kdf, _) = der(params)?;
            let (_, _oid, rest) = der(kdf)?;
            let (_, kdf_params, _) = der(rest)?;
            let (_, _salt, rest) = der(kdf_params)?;
            let (_, iterations, _) = der(rest)?;
            if iterations.len() > 8 {
                return Some(KdfCost::Pbkdf2(u64::MAX));
            }
            Some(KdfCost::Pbkdf2(
                iterations.iter().fold(0, |n, d| n << 8 | u64::from(*d)),
            ))
        })()
        .unwrap_or(KdfCost::Unknown),
        _ => KdfCost::Cheap,
    }
}

// ---------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------

/// What holds for every public key the crate hands out: its blob reads
/// back as the same key.
fn public_key_invariants(key: &PublicKey) {
    let again = PublicKey::from_blob(key.blob())
        .unwrap_or_else(|e| panic!("from_blob refuses the blob of a {key:?}: {e}"));
    assert_eq!(&again, key, "from_blob(key.blob()) != key");
    // The blob starts with the name of the key type.
    let mut r = Reader::new(key.blob());
    assert_eq!(r.string().ok(), Some(key.algorithm().name().as_bytes()));
}

/// What holds for every private key that loads: its public key is a valid
/// blob, and what it signs verifies with that public key.
fn private_key_invariants(key: &PrivateKey) {
    public_key_invariants(key.public_key());
    assert_eq!(key.algorithm(), key.public_key().algorithm());
    let _ = format!("{key:?} {}", key.comment());
    for algorithm in key.algorithm().signature_algorithms() {
        assert_eq!(key_algorithm_of(algorithm), Some(key.algorithm()));
        let signature = key
            .sign(algorithm, MESSAGE)
            .unwrap_or_else(|e| panic!("a loaded {key:?} cannot sign with {algorithm}: {e}"));
        verify(key.public_key(), algorithm, MESSAGE, &signature).unwrap_or_else(|e| {
            panic!("the signature of a loaded {key:?} does not verify with its public key: {e}")
        });
        assert!(
            verify(key.public_key(), algorithm, b"another message", &signature).is_err(),
            "a signature verifies for another message"
        );
    }
    assert_eq!(
        key.sign("ssh-dss", MESSAGE).map_err(|e| e.kind()).err(),
        Some(ErrorKind::InvalidInput),
        "signing with an algorithm that does not fit the key"
    );
}

fn timed<T>(what: &str, f: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let r = f();
    let took = start.elapsed();
    assert!(
        took < PARSE_TIME_LIMIT,
        "{what} took {took:?}: pathological time for a key file"
    );
    r
}

/// `ssh_private_key`: the bytes of a private key file, read without a
/// passphrase, for its public key only, and with the passphrase of the
/// test keys.
pub fn ssh_private_key(data: &[u8]) {
    check("ssh_private_key", data.len(), Budget::DEFAULT, || {
        run_private_key(data);
        0
    });
}

/// What became of a key file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyFile {
    /// It loads without a passphrase.
    Plain,
    /// It is encrypted, and the passphrase of the test keys opens it.
    Opened,
    /// It is encrypted, and its key derivation is more work than the
    /// target does.
    NotTried,
    /// It was refused: without a passphrase, or, if that error was
    /// `PassphraseRequired`, with the passphrase of the test keys.
    Refused(ErrorKind),
}

/// The body of `ssh_private_key`.
fn run_private_key(data: &[u8]) -> KeyFile {
    {
        let plain = timed("PrivateKey::from_bytes", || {
            PrivateKey::from_bytes(data, None)
        });
        if let Ok(key) = &plain {
            private_key_invariants(key);
        }
        let public = timed("public_key_from_openssh_file", || {
            public_key_from_openssh_file(data)
        });
        if let Ok(public) = &public {
            public_key_invariants(public);
        }
        // The public key in front of an OpenSSH file is the key's: OpenSSH
        // refuses a file where the two differ, and a caller that chooses
        // an agent identity by it relies on that.
        if let (Ok(key), Ok(public)) = (&plain, &public) {
            assert_eq!(
                key.public_key(),
                public,
                "the clear-text public key of the file is not the private key's"
            );
        }

        // With a passphrase. The key derivation runs only for a small work
        // factor (see FUZZ_MAX_BCRYPT_ROUNDS).
        let cost = kdf_cost(data);
        let cheap = match cost {
            KdfCost::Cheap => true,
            KdfCost::Bcrypt(n) => n <= FUZZ_MAX_BCRYPT_ROUNDS,
            KdfCost::Pbkdf2(n) => n <= FUZZ_MAX_PBKDF2_ITERATIONS,
            KdfCost::Unknown => false,
        };
        match &plain {
            // "A passphrase given for an unencrypted file is ignored."
            Ok(key) => {
                let with = PrivateKey::from_bytes(data, Some(PASSPHRASE))
                    .unwrap_or_else(|e| panic!("a passphrase breaks an unencrypted file: {e}"));
                assert_eq!(with.public_key(), key.public_key());
                assert_eq!(with.comment(), key.comment());
                KeyFile::Plain
            }
            Err(e) if e.kind() == ErrorKind::PassphraseRequired => {
                assert!(
                    cost != KdfCost::Cheap || pem_body(data).is_some(),
                    "an encrypted file that is no PEM block"
                );
                if !cheap {
                    return KeyFile::NotTried;
                }
                // The passphrase that opens the test keys: the key, or
                // one of the errors an encrypted file can have. The file
                // is the fuzzer's, so it may be encrypted for another
                // passphrase (`WrongPassphrase`), ask for a cipher or a
                // derivation we do not have (`Unsupported`), not follow
                // its format (`Malformed`), or hold a key that aws-lc
                // refuses (`Crypto`). Nothing else: not
                // `PassphraseRequired` (one was given), not `InvalidInput`
                // (the arguments are ours and valid).
                let allowed = |e: &fsfast_ssh::Error, passphrase: &str| {
                    assert!(
                        matches!(
                            e.kind(),
                            ErrorKind::WrongPassphrase
                                | ErrorKind::Unsupported
                                | ErrorKind::Malformed
                                | ErrorKind::Crypto
                        ),
                        "an encrypted file with {passphrase} passphrase: {:?}: {e}",
                        e.kind()
                    );
                };
                let outcome = match PrivateKey::from_bytes(data, Some(PASSPHRASE)) {
                    Ok(key) => {
                        private_key_invariants(&key);
                        if let Ok(public) = &public {
                            assert_eq!(key.public_key(), public);
                        }
                        KeyFile::Opened
                    }
                    Err(e) => {
                        allowed(&e, "the test keys'");
                        KeyFile::Refused(e.kind())
                    }
                };
                // Another passphrase never opens the file. bcrypt is the
                // slow derivation: a file that uses it gets the one run
                // above.
                if !matches!(cost, KdfCost::Bcrypt(_)) {
                    match PrivateKey::from_bytes(data, Some(b"not the passphrase")) {
                        Ok(_) if outcome == KeyFile::Opened => {
                            panic!("two passphrases open the same encrypted file")
                        }
                        // The fuzzer's file, encrypted for this very
                        // passphrase: possible, and not a finding.
                        Ok(key) => private_key_invariants(&key),
                        Err(e) => allowed(&e, "another"),
                    }
                }
                outcome
            }
            // Everything else is decided before the passphrase is used.
            Err(e) => {
                if cheap {
                    assert_eq!(
                        PrivateKey::from_bytes(data, Some(PASSPHRASE))
                            .err()
                            .as_ref(),
                        Some(e),
                        "a passphrase changes the error of a file that needs none"
                    );
                }
                KeyFile::Refused(e.kind())
            }
        }
    }
}

/// base64 (RFC 4648, section 4), to put a blob into a `.pub` line.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = u32::from(chunk[0]) << 16
            | u32::from(*chunk.get(1).unwrap_or(&0)) << 8
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The public keys of five committed test keys, one per key type.
static TEST_KEYS: LazyLock<Vec<PublicKey>> = LazyLock::new(|| {
    PUBLIC_KEY_LINES
        .iter()
        .map(|line| {
            PublicKey::from_openssh_line(line)
                .unwrap_or_else(|e| panic!("test key {line}: {e}"))
                .0
        })
        .collect()
});

/// `ssh_public_key`: the input as a public key blob, as a line of a `.pub`
/// file, and as a signature blob for each of the committed test keys.
pub fn ssh_public_key(data: &[u8]) {
    check("ssh_public_key", data.len(), Budget::DEFAULT, || {
        if let Ok(key) = PublicKey::from_blob(data) {
            assert_eq!(key.blob(), data, "the key does not keep its blob");
            public_key_invariants(&key);
            // The blob as a line of a `.pub` file reads as the same key.
            let line = format!("{} {} a comment\n", key.algorithm().name(), base64(data));
            let (again, comment) = PublicKey::from_openssh_line(&line)
                .unwrap_or_else(|e| panic!("the line of a valid blob is refused: {e}"));
            assert_eq!(again, key);
            assert_eq!(comment, "a comment");
            // A fuzzer-made key verifying a fuzzer-made signature is not
            // excluded (nothing here is a secret); it must not panic.
            for algorithm in SIGNATURE_ALGORITHMS {
                let _ = verify(&key, algorithm, MESSAGE, data);
            }
        }
        if let Ok(line) = std::str::from_utf8(data)
            && let Ok((key, comment)) = PublicKey::from_openssh_line(line)
        {
            public_key_invariants(&key);
            assert_eq!(
                comment,
                comment.trim(),
                "a comment with white space around it"
            );
            assert!(line.trim_start().starts_with(key.algorithm().name()));
            assert!(
                line.contains(&base64(key.blob())),
                "the line does not hold the blob"
            );
        }
        // The input as a signature. A signature that verifies names the
        // algorithm it was verified with, for a key of that algorithm.
        for key in TEST_KEYS.iter() {
            for algorithm in SIGNATURE_ALGORITHMS {
                match verify(key, algorithm, MESSAGE, data) {
                    Ok(()) => {
                        assert_eq!(key_algorithm_of(algorithm), Some(key.algorithm()));
                        let mut r = Reader::new(data);
                        assert_eq!(r.string().ok(), Some(algorithm.as_bytes()));
                    }
                    Err(e) => {
                        let _ = e.to_string();
                    }
                }
            }
        }
        assert_eq!(
            verify(&TEST_KEYS[0], "ssh-dss", MESSAGE, data).map_err(|e| e.kind()),
            Err(ErrorKind::Unsupported)
        );
        0
    });
}

// ---------------------------------------------------------------------
// Wire types and key exchange messages
// ---------------------------------------------------------------------

fn strip(bytes: &[u8]) -> &[u8] {
    let zeros = bytes.iter().take_while(|b| **b == 0).count();
    &bytes[zeros..]
}

/// The fields a [`Reader`] is asked for, in the fixed patterns of
/// [`READER_SCRIPTS`].
#[derive(Clone, Copy)]
enum Field {
    U8,
    U32,
    Str,
    Mpint,
    Take(usize),
}

/// Patterns that repeat until the data ends or a field is refused: each
/// type alone, the shapes of the key exchange replies, and a mix.
const READER_SCRIPTS: [&[Field]; 6] = [
    &[Field::Str],
    &[Field::Mpint],
    &[Field::U8, Field::Str, Field::Mpint, Field::Str],
    &[Field::U8, Field::Mpint, Field::Mpint],
    &[
        Field::U32,
        Field::U8,
        Field::Take(3),
        Field::Str,
        Field::Mpint,
    ],
    &[Field::Take(1), Field::Mpint, Field::Take(0), Field::U32],
];

/// Reads `data` with one pattern. Every field that is read is a part of
/// the data, the reader moves by exactly what the field occupies, and the
/// encoder writes the same bytes again (an `mpint` has one encoding: the
/// reader refuses the others).
fn reader_script(data: &[u8], script: &[Field]) {
    let mut r = Reader::new(data);
    let mut encoded = Vec::new();
    for field in script.iter().cycle() {
        if r.is_empty() {
            break;
        }
        let before = r.rest();
        let ok = match *field {
            Field::U8 => r.u8().map(|v| encoded.push(v)).is_ok(),
            Field::U32 => r
                .u32()
                .map(|v| encoded.extend_from_slice(&v.to_be_bytes()))
                .is_ok(),
            Field::Str => match r.string() {
                Ok(s) => {
                    put_string(&mut encoded, s).expect("a string that was read");
                    true
                }
                Err(_) => false,
            },
            Field::Mpint => match r.mpint() {
                Ok(m) => {
                    assert!(
                        m.first() != Some(&0),
                        "a magnitude with a leading zero byte"
                    );
                    put_mpint(&mut encoded, m).expect("an mpint that was read");
                    true
                }
                Err(_) => false,
            },
            Field::Take(n) => r.take(n).map(|t| encoded.extend_from_slice(t)).is_ok(),
        };
        if !ok {
            return;
        }
        assert!(r.rest().len() <= before.len());
        let consumed = data.len() - r.rest().len();
        assert!(
            encoded == data[..consumed],
            "what was read does not encode to the bytes it was read from"
        );
    }
    assert_eq!(r.rest().len(), 0);
}

/// The group exchange requests a reply is validated against: OpenSSH's
/// (2048 to 8192 bits), a narrow one and an exact one.
fn gex_requests() -> [GexRequest; 3] {
    [
        GexRequest::for_security_bits(128),
        GexRequest::new(3072, 3072, 4096).expect("a valid request"),
        GexRequest::new(2048, 2048, 2048).expect("a valid request"),
    ]
}

fn group_invariants(group: &Group, request: GexRequest) {
    let bits = group.bits();
    assert!(
        bits >= request.min() as usize && bits <= request.max() as usize,
        "a group of {bits} bits for the request {request:?}"
    );
    assert!(bits >= dh::GEX_MIN_BITS as usize && bits <= dh::GEX_MAX_BITS as usize);
    let (p, g) = (group.p(), group.g());
    assert!(p.first() != Some(&0) && g.first() != Some(&0));
    assert_eq!(p.last().map(|b| b & 1), Some(1), "an even modulus");
    // 1 < g < p - 1, compared as numbers without leading zero bytes.
    assert!(
        g.len() > 1 || g.first().is_some_and(|b| *b > 1),
        "a generator below 2"
    );
    let mut p_minus_1 = p.to_vec();
    *p_minus_1.last_mut().expect("p is not empty") &= 0xfe;
    assert!(
        (g.len(), g) < (p_minus_1.len(), &p_minus_1[..]),
        "a generator that is not below p - 1"
    );
    assert_eq!(
        Group::from_peer(p, g, request).as_ref(),
        Ok(group),
        "a validated group does not validate again"
    );
}

/// `ssh_wire`: the input as the payload of each key exchange message we
/// read, and as a sequence of wire fields.
pub fn ssh_wire(data: &[u8]) {
    check("ssh_wire", data.len(), Budget::DEFAULT, || {
        for script in READER_SCRIPTS {
            reader_script(data, script);
        }

        // SSH_MSG_KEX_ECDH_REPLY / SSH_MSG_KEX_HYBRID_REPLY (31).
        if let Ok(reply) = Reply::parse(data) {
            let mut again = vec![fsfast_ssh::kex::SSH_MSG_KEX_REPLY_STRING];
            for field in [reply.host_key, reply.server_value, reply.signature] {
                put_string(&mut again, field).expect("a field that was read");
            }
            assert!(
                again == data,
                "Reply::parse: the fields are not the payload"
            );
        }
        // SSH_MSG_KEXDH_REPLY (31) and SSH_MSG_KEX_DH_GEX_REPLY (33).
        type ParseReply = for<'a> fn(&'a [u8]) -> fsfast_ssh::Result<dh::DhReply<'a>>;
        for (number, parse) in [
            (dh::SSH_MSG_KEXDH_REPLY, dh::parse_kexdh_reply as ParseReply),
            (
                dh::SSH_MSG_KEX_DH_GEX_REPLY,
                dh::parse_gex_reply as ParseReply,
            ),
        ] {
            if let Ok(reply) = parse(data) {
                assert_eq!(data.first(), Some(&number));
                assert!(reply.f.first() != Some(&0));
                let mut again = vec![number];
                put_string(&mut again, reply.host_key).expect("read");
                put_mpint(&mut again, reply.f).expect("read");
                put_string(&mut again, reply.signature).expect("read");
                assert!(again == data, "a DH reply's fields are not the payload");
            }
        }
        assert!(
            dh::parse_kexdh_reply(data).is_err() || dh::parse_gex_reply(data).is_err(),
            "one payload is both message 31 and message 33"
        );
        // SSH_MSG_KEX_DH_GEX_GROUP (31), and the same two numbers given to
        // Group::from_peer directly.
        for request in gex_requests() {
            if let Ok(group) = dh::parse_gex_group(data, request) {
                group_invariants(&group, request);
                let mut again = vec![dh::SSH_MSG_KEX_DH_GEX_GROUP];
                put_mpint(&mut again, group.p()).expect("read");
                put_mpint(&mut again, group.g()).expect("read");
                assert!(again == data, "a group's numbers are not the payload");
            }
            // The input cut in two at its first byte's fraction: p and g
            // with whatever leading zero bytes the fuzzer gives them.
            if let Some((&cut, rest)) = data.split_first() {
                let at = rest.len() * usize::from(cut) / 256;
                let (g, p) = rest.split_at(at);
                if let Ok(group) = Group::from_peer(p, g, request) {
                    group_invariants(&group, request);
                    assert_eq!((group.p(), group.g()), (strip(p), strip(g)));
                }
            }
        }

        // The messages we write, with the input as the number: each reads
        // back as the number without its leading zero bytes.
        for (number, message) in [
            (dh::SSH_MSG_KEXDH_INIT, dh::kexdh_init(data)),
            (dh::SSH_MSG_KEX_DH_GEX_INIT, dh::gex_init(data)),
        ] {
            let message = message.expect("a number of this size encodes");
            let mut r = Reader::new(&message);
            assert_eq!(r.u8().ok(), Some(number));
            assert_eq!(r.mpint().ok(), Some(strip(data)));
            assert!(r.is_empty());
        }
        let init = encode_init(data).expect("a string of this size encodes");
        let mut r = Reader::new(&init);
        assert_eq!(r.u8().ok(), Some(fsfast_ssh::kex::SSH_MSG_KEX_INIT_STRING));
        assert_eq!(r.string().ok(), Some(data));
        assert!(r.is_empty());
        for request in gex_requests() {
            let message = dh::gex_request(request);
            let mut r = Reader::new(&message);
            assert_eq!(r.u8().ok(), Some(dh::SSH_MSG_KEX_DH_GEX_REQUEST));
            assert_eq!(
                [r.u32().ok(), r.u32().ok(), r.u32().ok()],
                [Some(request.min()), Some(request.n()), Some(request.max())]
            );
            assert!(r.is_empty());
        }
        // K in its two encodings.
        let k = SharedSecret::from_mpint_magnitude(data).expect("encodes");
        assert_eq!(Reader::new(k.encoded()).mpint().ok(), Some(strip(data)));
        let k = SharedSecret::from_string(data).expect("encodes");
        assert_eq!(Reader::new(k.encoded()).string().ok(), Some(data));
        0
    });
}

// ---------------------------------------------------------------------
// The finish step of the key exchange methods
// ---------------------------------------------------------------------

/// A fixed private exponent for the finite-field methods: 64 bytes, so
/// 512 bits ([`dh::MIN_EXPONENT_BITS`]), not a secret of anything.
static EXPONENT: LazyLock<Vec<u8>> = LazyLock::new(|| {
    (0..64u8)
        .map(|i| i.wrapping_mul(37).wrapping_add(0x8b))
        .collect()
});

/// The client of `diffie-hellman-group14-sha256` with [`EXPONENT`], made
/// once: its public value is not part of what the fuzzer varies.
static GROUP14_CLIENT: LazyLock<DhClient> = LazyLock::new(|| {
    let group = dh::fixed_group(Method::DhGroup14Sha256).expect("group 14 is a fixed group");
    DhClient::from_private_exponent(group, &EXPONENT).expect("a usable exponent")
});

/// K is an `mpint` of a number that is not zero.
fn secret_is_mpint(k: &SharedSecret, at_most: usize) {
    let mut r = Reader::new(k.encoded());
    let magnitude = r.mpint().expect("K is not a valid mpint");
    assert!(r.is_empty());
    assert!(!magnitude.is_empty(), "K is zero");
    assert!(magnitude.len() <= at_most, "K is longer than the field");
}

/// `f^x mod p` for a client: the result is an error or a secret that is
/// in range and equal to what the plain exponentiation gives, computed
/// here by other code and another method ([`naive::mod_exp`]; the crate's
/// own `bignum::mod_exp` is what the client computes with). Returns
/// whether there was a secret.
fn dh_finish(client: &DhClient, f: &[u8]) -> bool {
    let p = client.group().p();
    match client.shared_secret(f) {
        Ok(k) => {
            assert_eq!(k.len(), p.len(), "K is not as long as p");
            let expected = naive::mod_exp(f, &EXPONENT, p);
            assert!(*k == expected, "K is not f^x mod p");
            let encoded = client.finish(f).expect("finish after shared_secret");
            secret_is_mpint(&encoded, p.len());
            assert_eq!(Reader::new(encoded.encoded()).mpint().ok(), Some(strip(&k)));
            true
        }
        Err(e) => {
            assert_eq!(e.kind(), ErrorKind::InvalidPeerValue, "{e}");
            assert!(client.finish(f).is_err());
            false
        }
    }
}

/// `ssh_kex`: the elliptic-curve and ML-KEM methods. Byte 0 selects the
/// method; the rest is the server's reply (the payload of message 31 if it
/// parses as one, else the bare server value).
///
/// The clients are generated for every input: the crate has no public
/// constructor from a fixed private key (the ones it has are
/// `#[cfg(test)]`), and `finish` consumes the client.
pub fn ssh_kex(data: &[u8]) {
    check("ssh_kex", data.len(), Budget::DEFAULT, || {
        run_kex(data);
        0
    });
}

/// The body of `ssh_kex`; returns whether the method took the fuzzer's
/// value (`None`: no input).
fn run_kex(data: &[u8]) -> Option<bool> {
    let (&selector, rest) = data.split_first()?;
    {
        let server_value = Reply::parse(rest).map_or(rest, |reply| reply.server_value);
        match selector % 6 {
            method @ 0..=4 => {
                let (method, field_len) = [
                    (Method::Curve25519Sha256, 32),
                    (Method::Curve25519Sha256Libssh, 32),
                    (Method::EcdhSha2Nistp256, 32),
                    (Method::EcdhSha2Nistp384, 48),
                    (Method::EcdhSha2Nistp521, 66),
                ][usize::from(method)];
                let client = EcdhClient::new(method).expect("key generation");
                assert_eq!(client.method(), method);
                let taken = match client.finish(server_value) {
                    Ok(k) => {
                        secret_is_mpint(&k, field_len);
                        true
                    }
                    Err(e) => {
                        assert_eq!(e.kind(), ErrorKind::InvalidPeerValue, "{e}");
                        false
                    }
                };
                // Two clients of ours agree: each takes the other's
                // public value and both come to the same K (the fuzzer's
                // bytes play no part; this keeps the accepting path
                // covered for every curve).
                let one = EcdhClient::new(method).expect("key generation");
                let other = EcdhClient::new(method).expect("key generation");
                let (public_one, public_other) =
                    (one.public_key().to_vec(), other.public_key().to_vec());
                let k_one = one.finish(&public_other).expect("a public key of ours");
                let k_other = other.finish(&public_one).expect("a public key of ours");
                secret_is_mpint(&k_one, field_len);
                assert!(
                    k_one.encoded() == k_other.encoded(),
                    "the two sides of an exchange disagree about K"
                );
                Some(taken)
            }
            _ => {
                let client = MlKem768X25519Client::new().expect("key generation");
                assert_eq!(client.c_init().len(), hybrid_mlkem::C_INIT_LEN);
                match client.finish(server_value) {
                    Ok(k) => {
                        assert_eq!(server_value.len(), hybrid_mlkem::S_REPLY_LEN);
                        let mut r = Reader::new(k.encoded());
                        assert_eq!(r.string().map(<[u8]>::len).ok(), Some(32));
                        assert!(r.is_empty());
                        Some(true)
                    }
                    Err(e) => {
                        assert_eq!(e.kind(), ErrorKind::InvalidPeerValue, "{e}");
                        Some(false)
                    }
                }
            }
        }
    }
}

/// `ssh_kex_dh`: the finite-field methods. Byte 0 even: the client of
/// group 14 (made once, with a fixed exponent) and the server's reply (the
/// payload of message 31 if it parses as one, else the bare `f`). Byte 0
/// odd: group exchange, a 16-bit length, `SSH_MSG_KEX_DH_GEX_GROUP` of that
/// length, then the reply (message 33, or the bare `f`).
///
/// A target of its own because it is slow: every input that passes the
/// range checks costs exponentiations of 2048 bits or more, in a build
/// with overflow checks and coverage counters in the inner loops.
pub fn ssh_kex_dh(data: &[u8]) {
    check("ssh_kex_dh", data.len(), Budget::DEFAULT, || {
        run_kex_dh(data);
        0
    });
}

/// The body of `ssh_kex_dh`; returns whether a secret was computed.
fn run_kex_dh(data: &[u8]) -> bool {
    let Some((&selector, rest)) = data.split_first() else {
        return false;
    };
    {
        if selector % 2 == 0 {
            let f = dh::parse_kexdh_reply(rest).map_or(rest, |reply| reply.f);
            return dh_finish(&GROUP14_CLIENT, f);
        }
        let Some((len, tail)) = rest.split_first_chunk::<2>() else {
            return false;
        };
        let at = usize::from(u16::from_be_bytes(*len)).min(tail.len());
        let (group, reply) = tail.split_at(at);
        // Up to 3072 bits: the cost grows with the square of the size.
        let request = GexRequest::new(2048, 2048, 3072).expect("a valid request");
        let Ok(group) = dh::parse_gex_group(group, request) else {
            return false;
        };
        group_invariants(&group, request);
        // The server's group may be anything odd; a client either refuses
        // the exponent for it or computes with it.
        if let Ok(client) = DhClient::from_private_exponent(&group, &EXPONENT) {
            assert_eq!(client.e().len(), group.p().len());
            let e = naive::mod_exp(group.g(), &EXPONENT, group.p());
            assert!(client.e() == e, "e is not g^x mod p");
            let f = dh::parse_gex_reply(reply).map_or(reply, |reply| reply.f);
            return dh_finish(&client, f);
        }
        false
    }
}

// ---------------------------------------------------------------------
// Seeds
// ---------------------------------------------------------------------

macro_rules! key_files {
    ($($name:literal),+ $(,)?) => {
        &[$(include_bytes!(concat!(
            "../../../crates/fsfast-ssh/tests/data/keys/", $name
        )) as &[u8]),+]
    };
}

/// A selection of the committed test keys: every format, every key type
/// once per format, each cipher and key derivation, and the files we
/// refuse (a small RSA key, 3DES, scrypt).
const PRIVATE_KEY_FILES: &[&[u8]] = key_files![
    "openssh_ed25519",
    "openssh_ecdsa_p256",
    "openssh_ecdsa_p384",
    "openssh_ecdsa_p521",
    "openssh_rsa_2048",
    "openssh_rsa_1024",
    "openssh_ecdsa_p256_enc",
    "openssh_ed25519_rounds16",
    "openssh_ed25519_enc_aes256-ctr",
    "openssh_ed25519_enc_aes128-cbc",
    "openssh_ed25519_enc_aes256-gcm",
    "openssh_ed25519_enc_chacha20-poly1305",
    "openssh_ed25519_enc_3des-cbc",
    "pem_rsa_2048",
    "pem_rsa_2048_enc",
    "pem_ecdsa_p256",
    "pem_ecdsa_p256_enc",
    "pkcs8_ecdsa_p256",
    "pkcs8_ecdsa_p256_enc",
    "pkcs8_rsa_2048_enc",
    "openssl_pkcs8_ed25519",
    "openssl_pkcs8_ed25519_enc_aes256_sha256",
    "openssl_pkcs8_rsa_enc_scrypt",
    "openssl_pkcs8_rsa_enc_des3",
    "openssl_sec1_p256_explicit_params",
    "openssl_sec1_p256_no_public",
    "openssl_sec1_p384",
    "openssl_legacy_ecdsa_p521_aes256",
    "openssl_legacy_rsa_aes128",
];

macro_rules! key_lines {
    ($($name:literal),+ $(,)?) => {
        [$(include_str!(concat!(
            "../../../crates/fsfast-ssh/tests/data/keys/", $name, ".pub"
        ))),+]
    };
}

/// The `.pub` lines of one key per type; [`TEST_KEYS`] in this order.
const PUBLIC_KEY_LINES: [&str; 5] = key_lines![
    "openssh_ed25519",
    "openssh_ecdsa_p256",
    "openssh_ecdsa_p384",
    "openssh_ecdsa_p521",
    "openssh_rsa_2048",
];

/// The unencrypted private keys that belong to [`PUBLIC_KEY_LINES`], for
/// signatures as seeds (Ed25519 and RSA signatures are deterministic).
const SIGNING_KEY_FILES: &[&[u8]] = key_files!["openssh_ed25519", "openssh_rsa_2048"];

/// The point Q of an ECDSA public key blob: a valid point of its curve.
fn point_of(key: &PublicKey) -> Vec<u8> {
    let mut r = Reader::new(key.blob());
    r.string().expect("name");
    r.string().expect("curve");
    r.string().expect("point").to_vec()
}

/// Seed inputs: the committed test keys, replies built from them and from
/// group 14, and the edges of the wire types.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    let mut out: Vec<(&'static str, Vec<u8>)> = Vec::new();
    for file in PRIVATE_KEY_FILES {
        out.push(("ssh_private_key", file.to_vec()));
    }
    out.push((
        "ssh_private_key",
        b"PuTTY-User-Key-File-3: ssh-ed25519\nEncryption: none\n".to_vec(),
    ));

    for (line, key) in PUBLIC_KEY_LINES.iter().zip(TEST_KEYS.iter()) {
        out.push(("ssh_public_key", line.as_bytes().to_vec()));
        out.push(("ssh_public_key", key.blob().to_vec()));
    }
    for file in SIGNING_KEY_FILES {
        let key = PrivateKey::from_bytes(file, None).expect("a committed test key");
        for algorithm in key.algorithm().signature_algorithms() {
            out.push((
                "ssh_public_key",
                key.sign(algorithm, MESSAGE).expect("sign"),
            ));
        }
    }
    // An ECDSA signature's shape: string name, string (mpint r, mpint s).
    let mut numbers = Vec::new();
    put_mpint(&mut numbers, &[0x7f; 32]).expect("r");
    put_mpint(&mut numbers, &[0x80; 32]).expect("s");
    let mut signature = Vec::new();
    put_string(&mut signature, b"ecdsa-sha2-nistp256").expect("name");
    put_string(&mut signature, &numbers).expect("blob");
    out.push(("ssh_public_key", signature.clone()));

    // Replies. The host key is the Ed25519 test key; f and the signature
    // are well formed and not valid.
    let host_key = TEST_KEYS[0].blob();
    let group14 = dh::fixed_group(Method::DhGroup14Sha256).expect("group 14");
    let f: Vec<u8> = (0..=255u8)
        .map(|i| i.wrapping_mul(29).wrapping_add(3))
        .collect();
    let reply = |number: u8, value: &[u8], mpint: bool| {
        let mut m = vec![number];
        put_string(&mut m, host_key).expect("K_S");
        if mpint {
            put_mpint(&mut m, value).expect("f");
        } else {
            put_string(&mut m, value).expect("Q_S");
        }
        put_string(&mut m, &signature).expect("signature");
        m
    };
    let gex_group = {
        let mut m = vec![dh::SSH_MSG_KEX_DH_GEX_GROUP];
        put_mpint(&mut m, group14.p()).expect("p");
        put_mpint(&mut m, group14.g()).expect("g");
        m
    };
    let x25519_base = {
        let mut u = [0u8; 32];
        u[0] = 9;
        u
    };
    out.push(("ssh_wire", reply(31, &f, true)));
    out.push(("ssh_wire", reply(33, &f, true)));
    out.push(("ssh_wire", reply(31, &x25519_base, false)));
    out.push(("ssh_wire", gex_group.clone()));
    // p and g for Group::from_peer: byte 0 cuts off one byte for g.
    out.push(("ssh_wire", [&[1u8, 2][..], group14.p()].concat()));
    for edge in [
        &b""[..],
        // mpints: zero, 0x80 with its padding byte, a needless zero byte,
        // a negative number, a length beyond the data.
        &[0, 0, 0, 0],
        &[0, 0, 0, 2, 0, 0x80],
        &[0, 0, 0, 2, 0, 0x7f],
        &[0, 0, 0, 1, 0xff],
        &[0xff, 0xff, 0xff, 0xff, 1],
    ] {
        out.push(("ssh_wire", edge.to_vec()));
    }

    // Key exchange: byte 0 is the method.
    out.push(("ssh_kex", [&[0u8][..], &x25519_base].concat()));
    out.push((
        "ssh_kex",
        [&[1u8][..], &reply(31, &x25519_base, false)].concat(),
    ));
    out.push(("ssh_kex", [&[0u8][..], &[0u8; 32]].concat()));
    for (selector, key) in [(2u8, &TEST_KEYS[1]), (3, &TEST_KEYS[2]), (4, &TEST_KEYS[3])] {
        out.push(("ssh_kex", [&[selector][..], &point_of(key)].concat()));
    }
    let mut s_reply = vec![0x5au8; hybrid_mlkem::MLKEM768_CIPHERTEXT_LEN];
    s_reply.extend_from_slice(&x25519_base);
    out.push(("ssh_kex", [&[5u8][..], &s_reply].concat()));
    out.push(("ssh_kex", vec![5u8; 40]));
    // Finite field: a reply, then values at the edges of the range
    // 1 < f < p - 1 and of "at least four bits set".
    out.push(("ssh_kex_dh", [&[0u8][..], &reply(31, &f, true)].concat()));
    let p = group14.p();
    let mut p_minus_1 = p.to_vec();
    *p_minus_1.last_mut().expect("p is not empty") -= 1;
    let mut p_minus_2 = p.to_vec();
    *p_minus_2.last_mut().expect("p is not empty") -= 2;
    for edge in [
        &[1u8][..],
        &[2],
        &[0x0e],
        &[0x0f],
        &p_minus_2,
        &p_minus_1,
        p,
    ] {
        out.push(("ssh_kex_dh", [&[0u8][..], edge].concat()));
    }
    out.push((
        "ssh_kex_dh",
        [
            &[1u8][..],
            &(gex_group.len() as u16).to_be_bytes(),
            &gex_group,
            &reply(33, &f, true),
        ]
        .concat(),
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(target: &str) -> Vec<Vec<u8>> {
        seeds()
            .into_iter()
            .filter(|(name, _)| *name == target)
            .map(|(_, seed)| seed)
            .collect()
    }

    // The key files are what their names say, in the order of
    // `PRIVATE_KEY_FILES`: the unencrypted ones load, the encrypted ones
    // open with the test passphrase (so the target's "right passphrase"
    // branch is reached with a file it opens), and the ones we refuse are
    // refused as unsupported.
    #[test]
    fn private_key_seeds_reach_what_they_are_for() {
        use KeyFile::{NotTried, Opened, Plain, Refused};
        let unsupported = Refused(ErrorKind::Unsupported);
        let expected = [
            Plain,       // openssh_ed25519
            Plain,       // openssh_ecdsa_p256
            Plain,       // openssh_ecdsa_p384
            Plain,       // openssh_ecdsa_p521
            Plain,       // openssh_rsa_2048
            unsupported, // openssh_rsa_1024: below the minimum
            Opened,      // openssh_ecdsa_p256_enc
            NotTried,    // openssh_ed25519_rounds16: above FUZZ_MAX_BCRYPT_ROUNDS
            Opened,      // openssh_ed25519_enc_aes256-ctr
            Opened,      // openssh_ed25519_enc_aes128-cbc
            Opened,      // openssh_ed25519_enc_aes256-gcm
            Opened,      // openssh_ed25519_enc_chacha20-poly1305
            unsupported, // openssh_ed25519_enc_3des-cbc
            Plain,       // pem_rsa_2048
            Opened,      // pem_rsa_2048_enc
            Plain,       // pem_ecdsa_p256
            Opened,      // pem_ecdsa_p256_enc
            Plain,       // pkcs8_ecdsa_p256
            Opened,      // pkcs8_ecdsa_p256_enc
            Opened,      // pkcs8_rsa_2048_enc
            Plain,       // openssl_pkcs8_ed25519
            Opened,      // openssl_pkcs8_ed25519_enc_aes256_sha256
            unsupported, // openssl_pkcs8_rsa_enc_scrypt
            unsupported, // openssl_pkcs8_rsa_enc_des3
            Plain,       // openssl_sec1_p256_explicit_params
            Plain,       // openssl_sec1_p256_no_public
            Plain,       // openssl_sec1_p384
            Opened,      // openssl_legacy_ecdsa_p521_aes256
            Opened,      // openssl_legacy_rsa_aes128
            unsupported, // a PuTTY file
        ];
        let seeds = of("ssh_private_key");
        assert_eq!(seeds.len(), PRIVATE_KEY_FILES.len() + 1);
        let outcomes: Vec<_> = seeds.iter().map(|s| run_private_key(s)).collect();
        assert_eq!(outcomes, expected);
    }

    // The key exchange seeds: which server values the methods take. For
    // the finite-field ones a value that is taken is also one whose K was
    // compared with the oracle's own exponentiation (`naive`).
    #[test]
    fn kex_seeds_reach_what_they_are_for() {
        let taken: Vec<_> = of("ssh_kex").iter().map(|s| run_kex(s)).collect();
        assert_eq!(
            taken,
            [
                Some(true),  // X25519: the base point
                Some(true),  // the same inside a reply
                Some(false), // X25519: zero, a point of small order
                Some(true),  // a point of P-256
                Some(true),  // of P-384
                Some(true),  // of P-521
                Some(true),  // ML-KEM-768 with X25519: a reply of the right length
                Some(false), // and one of 39 bytes
            ]
        );
        let computed: Vec<_> = of("ssh_kex_dh").iter().map(|s| run_kex_dh(s)).collect();
        assert_eq!(
            computed,
            [
                true,  // group 14: a reply with f
                false, // f = 1
                false, // f = 2: fewer than four bits set
                false, // f = 0x0e
                true,  // f = 0x0f
                true,  // f = p - 2
                false, // f = p - 1
                false, // f = p
                true,  // group exchange with group 14
            ]
        );
    }

    // The plain exponentiation and the client agree where the answer is
    // known without either: 2^x mod p is the client's own public value e
    // (group 14 has the generator 2).
    #[test]
    fn the_plain_exponentiation_agrees_with_the_client() {
        let client = &*GROUP14_CLIENT;
        let p = client.group().p();
        assert_eq!(client.group().g(), [2]);
        assert!(client.e() == naive::mod_exp(&[2], &EXPONENT, p));
    }
}
