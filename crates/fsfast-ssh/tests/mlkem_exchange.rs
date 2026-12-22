//! `mlkem768x25519-sha256` through the public API, against a server made
//! of aws-lc-rs.
//!
//! The server here shares the ML-KEM and X25519 implementation with the
//! client, so these tests show that the two halves fit and that the
//! lengths, the layout and the checks are right; that the arithmetic is
//! right is shown by the known answer from OpenSSL in
//! `src/kex/hybrid_mlkem.rs`. The combiner and the exchange hash are
//! recomputed here with the sha2 crate from the server's own secrets.

// The whole file is test code, helper functions included: this tells
// clippy so (clippy.toml allows unwrap and indexing in tests).
#![cfg(test)]

use aws_lc_rs::agreement::{self, PrivateKey, UnparsedPublicKey};
use aws_lc_rs::kem::{self, EncapsulationKey};
use fsfast_ssh::ErrorKind;
use fsfast_ssh::kex::hybrid_mlkem::{
    self, C_INIT_LEN, HASH, MLKEM_SHARED_SECRET_LEN, MLKEM768_CIPHERTEXT_LEN,
    MLKEM768_ENCAPSULATION_KEY_LEN, MlKem768X25519Client, S_REPLY_LEN,
};
use fsfast_ssh::kex::{HashAlg, Transcript, encode_init};
use sha2::{Digest, Sha256};

/// What a server computes from C_INIT.
struct Server {
    s_reply: Vec<u8>,
    k_pq: Vec<u8>,
    k_cl: Vec<u8>,
}

impl Server {
    fn answer(c_init: &[u8]) -> Self {
        assert_eq!(c_init.len(), 1184 + 32);
        let (c_pk2, c_pk1) = c_init.split_at(1184);
        let (ciphertext, k_pq) = EncapsulationKey::new(&kem::ML_KEM_768, c_pk2)
            .unwrap()
            .encapsulate()
            .unwrap();
        let x25519 = PrivateKey::generate(&agreement::X25519).unwrap();
        let k_cl = agreement::agree(
            &x25519,
            UnparsedPublicKey::new(&agreement::X25519, c_pk1),
            (),
            |secret| Ok(secret.to_vec()),
        )
        .unwrap();
        let mut s_reply = ciphertext.as_ref().to_vec();
        s_reply.extend_from_slice(x25519.compute_public_key().unwrap().as_ref());
        Self {
            s_reply,
            k_pq: k_pq.as_ref().to_vec(),
            k_cl,
        }
    }

    /// K = SHA-256(K_PQ || K_CL).
    fn k(&self) -> Vec<u8> {
        let mut hasher = Sha256::new();
        hasher.update(&self.k_pq);
        hasher.update(&self.k_cl);
        hasher.finalize().to_vec()
    }
}

fn string(bytes: &[u8]) -> Vec<u8> {
    let mut out = (bytes.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(bytes);
    out
}

// spec: SSH-MLKEM:2.3.3:3 SSH-MLKEM:2.3.3:5 SSH-MLKEM:3:1
// draft-ietf-sshm-mlkem-hybrid-kex-10, 2.3.3: an ML-KEM-768 public key
// and ciphertext as octet strings (1184 and 1088 bytes, FIPS 203) and
// X25519 public keys of 32 bytes. Section 3: the messages stay below the
// 32768 bytes of payload every implementation supports.
#[test]
fn the_lengths_are_those_of_ml_kem_768_and_x25519() {
    assert_eq!(MLKEM768_ENCAPSULATION_KEY_LEN, 1184);
    assert_eq!(MLKEM768_CIPHERTEXT_LEN, 1088);
    assert_eq!(MLKEM_SHARED_SECRET_LEN, 32);
    assert_eq!(C_INIT_LEN, 1216);
    assert_eq!(S_REPLY_LEN, 1120);
    assert_eq!(HASH, HashAlg::Sha256);
    let client = MlKem768X25519Client::new().unwrap();
    assert_eq!(client.c_init().len(), C_INIT_LEN);
    let init = encode_init(client.c_init()).unwrap();
    assert_eq!(init.len(), 1 + 4 + 1216);
    assert_eq!(init[..5], [30, 0, 0, 0x04, 0xc0]);
    assert!(init.len() < 32768);
    let server = Server::answer(client.c_init());
    assert_eq!(server.s_reply.len(), S_REPLY_LEN);
    assert_eq!(server.k_pq.len(), 32);
    assert_eq!(server.k_cl.len(), 32);
}

// spec: SSH-MLKEM:2.1:4 SSH-MLKEM:2.1:10 SSH-MLKEM:2.4:2 SSH-MLKEM:2.5:11
// draft-ietf-sshm-mlkem-hybrid-kex-10, 2.1, 2.4, 2.5: C_INIT = C_PK2 ||
// C_PK1 and S_REPLY = S_CT2 || S_PK1 (a server that splits C_INIT that
// way and answers in that layout gets the client's K); K = HASH(K_PQ ||
// K_CL); K is encoded as a string.
#[test]
fn client_and_server_compute_the_same_k() {
    for _ in 0..16 {
        let client = MlKem768X25519Client::new().unwrap();
        let server = Server::answer(client.c_init());
        let k = client.finish(&server.s_reply).unwrap();
        assert_eq!(k.encoded(), string(&server.k()));
        // Not the other order, and not one secret alone.
        let mut reversed = Sha256::new();
        reversed.update(&server.k_cl);
        reversed.update(&server.k_pq);
        assert_ne!(&k.encoded()[4..], reversed.finalize().as_slice());
    }
}

// spec: SSH-MLKEM:2.5:11 SSH-MLKEM:6:5 SSH-MLKEM:6:6
// draft-ietf-sshm-mlkem-hybrid-kex-10, 2.5 and 6: K is a string of 32
// bytes whatever its value, never an mpint: with a first byte of 0x80 or
// more no zero byte is added, and a leading zero byte is not removed.
// Exchanges are repeated until K has had both shapes (a leading zero
// byte takes about 256 exchanges).
#[test]
fn k_is_a_string_of_32_bytes_whatever_its_value() {
    let (mut top_bit, mut leading_zero) = (false, false);
    for _ in 0..20_000 {
        let client = MlKem768X25519Client::new().unwrap();
        let server = Server::answer(client.c_init());
        let k = client.finish(&server.s_reply).unwrap();
        assert_eq!(k.encoded().len(), 4 + 32);
        assert_eq!(k.encoded()[..4], [0, 0, 0, 32]);
        assert_eq!(&k.encoded()[4..], server.k());
        top_bit |= k.encoded()[4] >= 0x80;
        leading_zero |= k.encoded()[4] == 0;
        if top_bit && leading_zero {
            return;
        }
    }
    panic!("no K with a leading zero byte in 20000 exchanges");
}

// spec: SSH-MLKEM:2.1:17
// draft-ietf-sshm-mlkem-hybrid-kex-10, 2.1: "the client MUST check that
// the length of the S_REPLY is the sum of the expected length of the
// traditional public key, S_PK1, and the ML-KEM ciphertext, S_CT2". At
// the limit: 1120 bytes are accepted, 1119 and 1121 are not, nor is one
// part alone or nothing.
#[test]
fn s_reply_has_exactly_1120_bytes() {
    let client = MlKem768X25519Client::new().unwrap();
    let server = Server::answer(client.c_init());
    let good = server.s_reply.clone();
    assert!(client.finish(&good).is_ok());
    let mut long = good.clone();
    long.push(0);
    for bad in [
        &good[..1119],
        &long[..],
        &good[..1088],
        &good[1088..],
        &[][..],
    ] {
        let err = MlKem768X25519Client::new()
            .unwrap()
            .finish(bad)
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidPeerValue, "{}", bad.len());
        assert!(err.message().contains("not 1120"));
    }
}

// spec: SSH-MLKEM:2.1:20 RFC8731:3:8
// draft-ietf-sshm-mlkem-hybrid-kex-10, 2.1: S_PK1 is processed as RFC
// 8731, 3, says, "including validity and length checks": an X25519 value
// that gives the all-zero secret (u = 0, u = 1, u = p - 1) fails the
// exchange, with a ciphertext that is valid.
#[test]
fn a_small_order_x25519_value_in_s_reply_is_refused() {
    let mut p_minus_one = [0xffu8; 32];
    p_minus_one[0] = 0xec;
    p_minus_one[31] = 0x7f;
    let mut one = [0u8; 32];
    one[0] = 1;
    for u in [[0u8; 32], one, p_minus_one] {
        let client = MlKem768X25519Client::new().unwrap();
        let mut s_reply = Server::answer(client.c_init()).s_reply;
        s_reply[1088..].copy_from_slice(&u);
        let err = client.finish(&s_reply).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidPeerValue);
    }
}

// spec: none
// FIPS 203 (not in the tree), implicit rejection: a ciphertext of the
// right length that was changed does not fail decapsulation; it gives
// another secret, so K differs from the server's and the signature check
// of the transport fails. Changing S_PK1 changes K too.
#[test]
fn a_changed_reply_gives_another_k() {
    for at in [0, 1087, 1088, 1119] {
        let client = MlKem768X25519Client::new().unwrap();
        let server = Server::answer(client.c_init());
        let mut s_reply = server.s_reply.clone();
        s_reply[at] ^= 1;
        let k = client.finish(&s_reply).unwrap();
        assert_ne!(k.encoded(), string(&server.k()), "byte {at}");
        assert_eq!(k.encoded().len(), 36);
    }
}

// spec: SSH-MLKEM:2.1:5 SSH-MLKEM:6:2
// draft-ietf-sshm-mlkem-hybrid-kex-10, 6: "generating an ephemeral key
// exchange keypair for ECDH and ML-KEM per connection is REQUIRED". Every
// client has another ML-KEM key and another X25519 key, and `finish`
// consumes the client, so a key pair cannot serve two exchanges.
#[test]
fn every_exchange_has_new_keys() {
    let mut mlkem = Vec::new();
    let mut x25519 = Vec::new();
    for _ in 0..8 {
        let client = MlKem768X25519Client::new().unwrap();
        let (pk2, pk1) = client.c_init().split_at(1184);
        assert!(!mlkem.contains(&pk2.to_vec()));
        assert!(!x25519.contains(&pk1.to_vec()));
        mlkem.push(pk2.to_vec());
        x25519.push(pk1.to_vec());
        assert_eq!(format!("{client:?}"), "MlKem768X25519Client { .. }");
    }
}

// spec: SSH-MLKEM:2.5:3 SSH-MLKEM:2.5:4 SSH-MLKEM:2.5:5 SSH-MLKEM:2.5:6 SSH-MLKEM:2.5:7 SSH-MLKEM:2.5:8 SSH-MLKEM:2.5:9 SSH-MLKEM:2.5:10
// draft-ietf-sshm-mlkem-hybrid-kex-10, 2.5: H is SHA-256 over string V_C,
// string V_S, string I_C, string I_S, string K_S, string C_INIT, string
// S_REPLY, string K. The expected value is the hash of the concatenation
// built here; each input is then changed to show that it is hashed.
#[test]
fn the_exchange_hash_takes_the_eight_strings_in_order() {
    let client = MlKem768X25519Client::new().unwrap();
    let c_init = client.c_init().to_vec();
    let server = Server::answer(&c_init);
    let k = client.finish(&server.s_reply).unwrap();
    let inputs: [&[u8]; 7] = [
        b"SSH-2.0-client",
        b"SSH-2.0-server",
        b"\x14client kexinit",
        b"\x14server kexinit",
        b"host key",
        &c_init,
        &server.s_reply,
    ];
    let hash_of = |f: [&[u8]; 7]| {
        let transcript = Transcript {
            client_id: f[0],
            server_id: f[1],
            client_kexinit: f[2],
            server_kexinit: f[3],
            host_key: f[4],
        };
        hybrid_mlkem::exchange_hash(&transcript, f[5], f[6], &k)
            .unwrap()
            .as_bytes()
            .to_vec()
    };
    let mut expected = Vec::new();
    for field in inputs {
        expected.extend(string(field));
    }
    expected.extend(string(&server.k()));
    let h = hash_of(inputs);
    assert_eq!(h, Sha256::digest(&expected).to_vec());
    for i in 0..7 {
        let mut changed = inputs;
        changed[i] = b"another value";
        assert_ne!(hash_of(changed), h);
    }
    for i in 0..6 {
        let mut swapped = inputs;
        swapped.swap(i, i + 1);
        assert_ne!(hash_of(swapped), h);
    }
}
