//! The method table, the two messages and the exchange hash of the key
//! exchanges whose values are strings, through the public API.

// The whole file is test code, helper functions included: this tells
// clippy so (clippy.toml allows unwrap and indexing in tests).
#![cfg(test)]

use aws_lc_rs::agreement::{self, PrivateKey, UnparsedPublicKey};
use fsfast_ssh::ErrorKind;
use fsfast_ssh::kex::ecdh::{
    self, EcdhClient, NISTP256_POINT_LEN, NISTP384_POINT_LEN, NISTP521_POINT_LEN,
    X25519_PUBLIC_KEY_LEN,
};
use fsfast_ssh::kex::{
    HashAlg, Method, Reply, SSH_MSG_KEX_INIT_STRING, SSH_MSG_KEX_REPLY_STRING, Secret,
    SharedSecret, Transcript, encode_init,
};
use sha2::{Digest, Sha256, Sha384, Sha512};

const ECDH_METHODS: [(Method, &agreement::Algorithm, usize); 5] = [
    (
        Method::Curve25519Sha256,
        &agreement::X25519,
        X25519_PUBLIC_KEY_LEN,
    ),
    (
        Method::Curve25519Sha256Libssh,
        &agreement::X25519,
        X25519_PUBLIC_KEY_LEN,
    ),
    (
        Method::EcdhSha2Nistp256,
        &agreement::ECDH_P256,
        NISTP256_POINT_LEN,
    ),
    (
        Method::EcdhSha2Nistp384,
        &agreement::ECDH_P384,
        NISTP384_POINT_LEN,
    ),
    (
        Method::EcdhSha2Nistp521,
        &agreement::ECDH_P521,
        NISTP521_POINT_LEN,
    ),
];

fn string(bytes: &[u8]) -> Vec<u8> {
    let mut out = (bytes.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(bytes);
    out
}

// spec: RFC8731:3:3 RFC5656:6.3:1 RFC9142:3:2 RFC9142:3.1.1:1 RFC9142:3.1.1:3 RFC9142:3.1.3:1 RFC9142:3.1.3:7 RFC9142:3.1.3:9 RFC9142:3.1.3:11 RFC9142:4:2 RFC9142:4:14 RFC9142:4:15 RFC9142:4:16 RFC9142:4:36 OPENSSH-PROTOCOL:1.8:1 SSH-MLKEM:2.3:1
// The method names as registered: "curve25519-sha256" (RFC 8731, 3; not
// curve448-sha512, which nothing we build on implements), "ecdh-sha2-"
// with the curve identifier (RFC 5656, 6.3), the name OpenSSH used before
// RFC 8731 (PROTOCOL, 1.8), "mlkem768x25519-sha256"
// (draft-ietf-sshm-mlkem-hybrid-kex-10, 2.3) and the Diffie-Hellman names
// another module implements.
#[test]
fn every_method_has_its_registered_name() {
    let names: Vec<&str> = Method::ALL.iter().map(|m| m.name()).collect();
    assert_eq!(
        names,
        [
            "mlkem768x25519-sha256",
            "curve25519-sha256",
            "curve25519-sha256@libssh.org",
            "diffie-hellman-group-exchange-sha256",
            "diffie-hellman-group18-sha512",
            "diffie-hellman-group17-sha512",
            "diffie-hellman-group16-sha512",
            "diffie-hellman-group15-sha512",
            "diffie-hellman-group14-sha256",
            "ecdh-sha2-nistp256",
            "ecdh-sha2-nistp384",
            "ecdh-sha2-nistp521",
            "diffie-hellman-group14-sha1",
        ]
    );
    for method in Method::ALL {
        assert_eq!(Method::from_name(method.name()), Some(method));
        assert_eq!(method.to_string(), method.name());
    }
    for absent in [
        "curve448-sha512",
        "mlkem768nistp256-sha256",
        "mlkem1024nistp384-sha384",
        "sntrup761x25519-sha512",
        "diffie-hellman-group1-sha1",
        "ecmqv-sha2",
    ] {
        assert_eq!(Method::from_name(absent), None, "{absent}");
    }
}

// spec: RFC4250:4.10:1
// RFC 4250, 4.10: names are opaque identifiers. A name is matched whole
// and exactly; nothing is read out of a part of it.
#[test]
fn names_are_compared_whole_and_exactly() {
    for near in [
        "",
        "curve25519-sha256 ",
        "Curve25519-SHA256",
        "curve25519-sha256@libssh.org.",
        "curve25519-sha256@openssh.com",
        "ecdh-sha2-nistp25",
        "ecdh-sha2-nistp2561",
        "ecdh-sha2-1.2.840.10045.3.1.7",
        "diffie-hellman-group14",
        "mlkem768x25519-sha256\0",
        "curve25519-sha256,ecdh-sha2-nistp256",
    ] {
        assert_eq!(Method::from_name(near), None, "{near:?}");
    }
}

// spec: RFC4253:8:9 RFC8731:3:16 RFC5656:6.3:2 SSH-MLKEM:2.3.3:7 RFC4253:6.5:1
// RFC 4253, 8: the hash is defined by the method name. RFC 8731, 3:
// SHA-256 for curve25519-sha256. RFC 5656, 6.3 with the table of 6.2.1:
// SHA-256, SHA-384, SHA-512 by curve size. The hybrid draft, 2.3.3:
// SHA-256. For the Diffie-Hellman names the hash is in the name.
#[test]
fn every_method_has_the_hash_of_its_specification() {
    let expected = [
        (Method::MlKem768X25519Sha256, HashAlg::Sha256, 32),
        (Method::Curve25519Sha256, HashAlg::Sha256, 32),
        (Method::Curve25519Sha256Libssh, HashAlg::Sha256, 32),
        (Method::EcdhSha2Nistp256, HashAlg::Sha256, 32),
        (Method::EcdhSha2Nistp384, HashAlg::Sha384, 48),
        (Method::EcdhSha2Nistp521, HashAlg::Sha512, 64),
        (Method::DhGroupExchangeSha256, HashAlg::Sha256, 32),
        (Method::DhGroup18Sha512, HashAlg::Sha512, 64),
        (Method::DhGroup17Sha512, HashAlg::Sha512, 64),
        (Method::DhGroup16Sha512, HashAlg::Sha512, 64),
        (Method::DhGroup15Sha512, HashAlg::Sha512, 64),
        (Method::DhGroup14Sha256, HashAlg::Sha256, 32),
        (Method::DhGroup14Sha1, HashAlg::Sha1, 20),
    ];
    assert_eq!(expected.len(), Method::ALL.len());
    for (method, hash, len) in expected {
        assert_eq!(method.hash(), hash, "{method}");
        assert_eq!(hash.output_len(), len);
        let mut hasher = hash.hasher();
        hasher.update(b"abc");
        assert_eq!(hasher.finish().len(), len);
    }
}

// spec: RFC9142:4:1
// RFC 9142, 4 gives recommendations, not an order. The order is russh
// 0.65.4's default (`SAFE_KEX_ORDER` in its negotiation.rs, read on
// 2026-12-22) without its two marker names, so that replacing russh does
// not change what a connection negotiates. The NIST curves, which russh does
// not offer, come last: only a server with none of the others uses them.
#[test]
fn the_default_order_is_the_one_of_russh_then_the_nist_curves() {
    let names: Vec<&str> = Method::DEFAULT_ORDER.iter().map(|m| m.name()).collect();
    assert_eq!(
        names,
        [
            "mlkem768x25519-sha256",
            "curve25519-sha256",
            "curve25519-sha256@libssh.org",
            "diffie-hellman-group-exchange-sha256",
            "diffie-hellman-group18-sha512",
            "diffie-hellman-group17-sha512",
            "diffie-hellman-group16-sha512",
            "diffie-hellman-group15-sha512",
            "diffie-hellman-group14-sha256",
            "ecdh-sha2-nistp256",
            "ecdh-sha2-nistp384",
            "ecdh-sha2-nistp521",
        ]
    );
    // Every default method is a method, and `ALL` begins with them.
    assert_eq!(Method::ALL[..12], Method::DEFAULT_ORDER);
}

// spec: RFC5656:4:16 RFC5656:4:17 RFC5656:7:1 RFC5656:7.1:1 RFC8731:3:1 SSH-MLKEM:2.1:1 SSH-MLKEM:2.1:2 SSH-MLKEM:2.1:3 SSH-MLKEM:2.2:1 SSH-MLKEM:2.2:2
// RFC 5656, 4 and 7.1: byte SSH_MSG_KEX_ECDH_INIT (30), string Q_C.
// RFC 8731, 3: the key is sent as a standard SSH string. The hybrid
// draft, 2.1 and 2.2: byte SSH_MSG_KEX_HYBRID_INIT (30), string C_INIT.
#[test]
fn the_init_message_is_byte_30_and_one_string() {
    assert_eq!(SSH_MSG_KEX_INIT_STRING, 30);
    assert_eq!(encode_init(&[]).unwrap(), [30, 0, 0, 0, 0]);
    assert_eq!(encode_init(&[7, 8, 9]).unwrap(), [30, 0, 0, 0, 3, 7, 8, 9]);
    let client = EcdhClient::new(Method::Curve25519Sha256).unwrap();
    let message = encode_init(client.public_key()).unwrap();
    assert_eq!(message.len(), 1 + 4 + 32);
    assert_eq!(message[..5], [30, 0, 0, 0, 32]);
    assert_eq!(&message[5..], client.public_key());
}

// spec: RFC5656:4:18 RFC5656:4:19 RFC5656:4:20 RFC5656:4:21 RFC5656:7.1:2 SSH-MLKEM:2.1:7 SSH-MLKEM:2.1:8 SSH-MLKEM:2.1:9 SSH-MLKEM:2.2:3 RFC5656:2:2
// RFC 5656, 4 and 7.1: byte SSH_MSG_KEX_ECDH_REPLY (31), string K_S,
// string Q_S, string signature. The hybrid draft, 2.1 and 2.2: byte
// SSH_MSG_KEX_HYBRID_REPLY (31), string K_S, string S_REPLY, string
// signature.
#[test]
fn the_reply_is_byte_31_and_three_strings() {
    assert_eq!(SSH_MSG_KEX_REPLY_STRING, 31);
    let mut payload = vec![31];
    payload.extend(string(b"host key blob"));
    payload.extend(string(&[1, 2, 3, 4]));
    payload.extend(string(b"signature blob"));
    let reply = Reply::parse(&payload).unwrap();
    assert_eq!(reply.host_key, b"host key blob");
    assert_eq!(reply.server_value, [1, 2, 3, 4]);
    assert_eq!(reply.signature, b"signature blob");

    // Empty fields are fields; the method refuses an empty value later.
    let empty = [31, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let reply = Reply::parse(&empty).unwrap();
    assert!(reply.host_key.is_empty() && reply.signature.is_empty());
}

// spec: none
// Our own parser's strictness: another message number, a length beyond
// the payload at every field, a payload that ends early and bytes after
// the signature are malformed, not a panic and not a short read.
#[test]
fn a_malformed_reply_is_an_error() {
    let mut good = vec![31];
    good.extend(string(b"key"));
    good.extend(string(b"value"));
    good.extend(string(b"sig"));
    assert!(Reply::parse(&good).is_ok());

    let mut wrong_number = good.clone();
    wrong_number[0] = 30;
    let mut trailing = good.clone();
    trailing.push(0);
    let mut long_first = good.clone();
    long_first[1..5].copy_from_slice(&u32::MAX.to_be_bytes());
    let mut long_last = good.clone();
    let at = good.len() - 3 - 4;
    long_last[at..at + 4].copy_from_slice(&4u32.to_be_bytes());
    let mut cases = vec![wrong_number, trailing, long_first, long_last, Vec::new()];
    // Every proper prefix ends inside a field.
    cases.extend((1..good.len()).map(|n| good[..n].to_vec()));
    for case in cases {
        let err = Reply::parse(&case).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Malformed, "{case:?}");
    }
}

/// The server's half with aws-lc-rs: its public value and the raw secret.
fn server(alg: &'static agreement::Algorithm, q_c: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let key = PrivateKey::generate(alg).unwrap();
    let q_s = key.compute_public_key().unwrap().as_ref().to_vec();
    let secret = agreement::agree(&key, UnparsedPublicKey::new(alg, q_c), (), |s| {
        Ok(s.to_vec())
    })
    .unwrap();
    (q_s, secret)
}

fn mpint(magnitude: &[u8]) -> Vec<u8> {
    let digits: Vec<u8> = magnitude.iter().copied().skip_while(|b| *b == 0).collect();
    let mut body = Vec::new();
    if digits.first().is_some_and(|b| b & 0x80 != 0) {
        body.push(0);
    }
    body.extend(digits);
    string(&body)
}

// spec: RFC8731:3:4 RFC5656:9:8
// RFC 8731, 3: keys are generated as RFC 7748 describes; RFC 5656, 9:
// ephemeral keys come from a random number generator. What can be seen
// from outside: every client has another key, of the wire length of its
// method, and a server that got only Q_C computes the same K. The server
// here is aws-lc-rs too, so this shows that the two halves fit, not that
// the arithmetic is right: the known answers in `src/kex/ecdh.rs` do that.
#[test]
fn fresh_keys_agree_with_a_server_for_every_method() {
    for (method, alg, len) in ECDH_METHODS {
        let mut seen = Vec::new();
        for _ in 0..8 {
            let client = EcdhClient::new(method).unwrap();
            assert_eq!(client.method(), method);
            let q_c = client.public_key().to_vec();
            assert_eq!(q_c.len(), len, "{method}");
            assert!(!seen.contains(&q_c), "{method}: a key was used twice");
            let (q_s, secret) = server(alg, &q_c);
            let k = client.finish(&q_s).unwrap();
            assert_eq!(k.encoded(), mpint(&secret), "{method}");
            seen.push(q_c);
        }
    }
}

// spec: RFC8731:3:10 RFC5656:4:6
// RFC 8731, 3 and RFC 5656, 4: a value of another length fails the
// exchange. At the limit through the public API: exactly the length is
// accepted, one byte less and one byte more are not.
#[test]
fn the_server_value_has_exactly_the_length_of_its_method() {
    for (method, alg, len) in ECDH_METHODS {
        let client = EcdhClient::new(method).unwrap();
        let (q_s, _) = server(alg, client.public_key());
        assert_eq!(q_s.len(), len);
        assert!(client.finish(&q_s).is_ok());
        let mut long = q_s.clone();
        long.push(0);
        for bad in [&q_s[..len - 1], &long[..]] {
            let err = EcdhClient::new(method).unwrap().finish(bad).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::InvalidPeerValue, "{method}");
        }
    }
}

fn digest(hash: HashAlg, data: &[u8]) -> Vec<u8> {
    match hash {
        HashAlg::Sha256 => Sha256::digest(data).to_vec(),
        HashAlg::Sha384 => Sha384::digest(data).to_vec(),
        HashAlg::Sha512 => Sha512::digest(data).to_vec(),
        HashAlg::Sha1 => unreachable!("no elliptic-curve method uses SHA-1"),
    }
}

// spec: RFC5656:4:23 RFC5656:4:24 RFC5656:4:25 RFC5656:4:26 RFC5656:4:27 RFC5656:4:28 RFC5656:4:29 RFC8731:3:2
// RFC 5656, 4: H is the hash of string V_C, string V_S, string I_C,
// string I_S, string K_S, string Q_C, string Q_S, mpint K, in this order
// (RFC 8731, 3: the same structure). The expected value is the hash of
// the concatenation built here field by field; each input is then changed
// or swapped with its neighbour to show that it is hashed at its place.
#[test]
fn the_exchange_hash_takes_the_eight_inputs_in_order() {
    let inputs: [&[u8]; 7] = [
        b"SSH-2.0-client",
        b"SSH-2.0-server comment",
        b"\x14client kexinit",
        b"\x14server kexinit",
        b"host key",
        b"client value",
        b"server value",
    ];
    let hash_with = |method: Method, f: [&[u8]; 7], k: &SharedSecret| -> Secret {
        let transcript = Transcript {
            client_id: f[0],
            server_id: f[1],
            client_kexinit: f[2],
            server_kexinit: f[3],
            host_key: f[4],
        };
        ecdh::exchange_hash(method, &transcript, f[5], f[6], k).unwrap()
    };
    for (method, _, _) in ECDH_METHODS {
        let k = SharedSecret::from_mpint_magnitude(&[0x80, 1, 2, 3]).unwrap();
        assert_eq!(k.encoded(), [0, 0, 0, 5, 0, 0x80, 1, 2, 3]);
        let mut expected = Vec::new();
        for field in inputs {
            expected.extend(string(field));
        }
        expected.extend_from_slice(k.encoded());
        let h = hash_with(method, inputs, &k);
        assert_eq!(h.as_bytes(), digest(method.hash(), &expected), "{method}");

        for i in 0..7 {
            let mut changed = inputs;
            changed[i] = b"another value";
            assert_ne!(hash_with(method, changed, &k).as_bytes(), h.as_bytes());
        }
        for i in 0..6 {
            let mut swapped = inputs;
            swapped.swap(i, i + 1);
            assert_ne!(hash_with(method, swapped, &k).as_bytes(), h.as_bytes());
        }
        let other = SharedSecret::from_mpint_magnitude(&[0x80, 1, 2, 4]).unwrap();
        assert_ne!(hash_with(method, inputs, &other).as_bytes(), h.as_bytes());
    }
    let k = SharedSecret::from_mpint_magnitude(&[1]).unwrap();
    let transcript = Transcript {
        client_id: b"",
        server_id: b"",
        client_kexinit: b"",
        server_kexinit: b"",
        host_key: b"",
    };
    let err = ecdh::exchange_hash(Method::DhGroup14Sha256, &transcript, b"", b"", &k).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Unsupported);
}

// spec: RFC5656:9:7 RFC5656:9:9
// Our own rule (CLAUDE.md of the plan: secrets are never logged), and RFC
// 4253, 8, "The exchange hash SHOULD be kept secret": the types that hold
// K, H and derived keys print their length, not their bytes.
#[test]
fn secrets_do_not_print_their_bytes() {
    let k = SharedSecret::from_mpint_magnitude(&[0xab; 32]).unwrap();
    let text = format!("{k:?}");
    assert!(!text.to_lowercase().contains("ab"), "{text}");
    assert!(!text.contains("171"), "{text}");
    let secret = Secret::new(vec![0xcd; 20]);
    assert_eq!(format!("{secret:?}"), "Secret(20 bytes)");
    assert_eq!(secret.len(), 20);
    assert!(!secret.is_empty());
    let client = EcdhClient::new(Method::EcdhSha2Nistp256).unwrap();
    assert_eq!(
        format!("{client:?}"),
        "EcdhClient { method: EcdhSha2Nistp256, .. }"
    );
}
