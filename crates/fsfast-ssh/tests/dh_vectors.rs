//! Known answers from independent implementations.
//!
//! `data/dh_vectors.txt` was written by `data/dh_vectors.py`: OpenSSL 4.1.1
//! (the `openssl` command, with its own built-in copies of the groups)
//! generated the key pairs of both sides and derived the shared secret;
//! Python's `pow()` recomputed `e`, `f` and `K` with the primes read from
//! `specs/text/RFC3526.txt` and the script asserts that they agree;
//! `hashlib` computed the exchange hash over an encoding built by hand in
//! the script. The server's host key, identification strings and KEXINIT
//! payloads are the constants below, the same as in the script.

// Test code: a panic is a test failure. clippy.toml allows these in `#[test]`
// functions only, so the helpers of an integration test need it spelled out
// (as crates/fsfast-ftp/tests do).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use fsfast_ssh::ErrorKind;
use fsfast_ssh::kex::dh::{
    DhClient, GROUP14, GROUP15, GROUP16, GROUP17, GROUP18, GexRequest, Group, exchange_hash,
    gex_exchange_hash,
};
use fsfast_ssh::kex::{HashAlg, SharedSecret, Transcript};

fn unhex(field: &str) -> Vec<u8> {
    let padded = if field.len() % 2 == 1 {
        format!("0{field}")
    } else {
        field.to_owned()
    };
    (0..padded.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&padded[i..i + 2], 16).unwrap())
        .collect()
}

fn rows(kind: &str) -> Vec<Vec<&'static str>> {
    include_str!("data/dh_vectors.txt")
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| line.split(' ').collect::<Vec<_>>())
        .filter(|row| row[0] == kind)
        .collect()
}

fn string(bytes: &[u8]) -> Vec<u8> {
    let mut out = (bytes.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(bytes);
    out
}

struct Inputs {
    i_c: Vec<u8>,
    i_s: Vec<u8>,
    k_s: Vec<u8>,
}

impl Inputs {
    fn new() -> Self {
        let mut i_c = vec![20u8];
        i_c.extend(0u8..16);
        i_c.extend_from_slice(b"client kexinit payload");
        let mut i_s = vec![20u8];
        i_s.extend(16u8..32);
        i_s.extend_from_slice(b"server kexinit payload");
        let mut k_s = string(b"ssh-ed25519");
        k_s.extend(string(&(100u8..132).collect::<Vec<_>>()));
        Self { i_c, i_s, k_s }
    }

    fn transcript(&self) -> Transcript<'_> {
        Transcript {
            client_id: b"SSH-2.0-fsfast_0.1 vectors",
            server_id: b"SSH-2.0-OpenSSH_10.0 comment with spaces",
            client_kexinit: &self.i_c,
            server_kexinit: &self.i_s,
            host_key: &self.k_s,
        }
    }
}

fn hash_named(name: &str) -> HashAlg {
    match name {
        "sha1" => HashAlg::Sha1,
        "sha256" => HashAlg::Sha256,
        "sha512" => HashAlg::Sha512,
        other => panic!("unknown hash {other}"),
    }
}

/// Runs the fixed-group vectors named `name`; returns how many.
fn run_fixed(name: &str, group: &Group) -> usize {
    let inputs = Inputs::new();
    let mut count = 0;
    for row in rows("fixed") {
        let [_, row_name, hash, x, e, f, k, h] = row[..] else {
            panic!("malformed vector line");
        };
        if row_name != name {
            continue;
        }
        let client = DhClient::from_private_exponent(group, &unhex(x)).unwrap();
        assert_eq!(client.e(), unhex(e), "{name}: e = g^x mod p");
        let secret = client.shared_secret(&unhex(f)).unwrap();
        assert_eq!(&secret[..], unhex(k), "{name}: K = f^x mod p");
        // The residues are below p (and as long as p).
        assert_eq!(client.e().len(), group.p().len());
        assert_eq!(secret.len(), group.p().len());
        assert!(client.e() < group.p() && &secret[..] < group.p());
        // `finish` is the same secret in the mpint encoding.
        let k = client.finish(&unhex(f)).unwrap();
        assert_eq!(
            k.encoded(),
            SharedSecret::from_mpint_magnitude(&secret)
                .unwrap()
                .encoded()
        );
        let transcript = inputs.transcript();
        let hash = hash_named(hash);
        let got = exchange_hash(hash, &transcript, client.e(), &unhex(f), &k).unwrap();
        assert_eq!(got.as_bytes(), unhex(h), "{name}: exchange hash");
        // Leading zero bytes of f do not change H: it is hashed as an mpint.
        let mut padded_f = vec![0u8; 2];
        padded_f.extend(unhex(f));
        let again = exchange_hash(hash, &transcript, client.e(), &padded_f, &k).unwrap();
        assert_eq!(again.as_bytes(), got.as_bytes());
        count += 1;
    }
    count
}

// spec: RFC4253:8:2 RFC4253:8:4 RFC4253:8:20 RFC4253:8:21 RFC4253:8.2:1 RFC4253:6.5:3 RFC4251:5:23 RFC9142:3.2.2:1 RFC9142:4:7 RFC9142:4:8 RFC8268:3:6 RFC8268:3:7
// RFC 4253, 8 "Diffie-Hellman Key Exchange": e = g^x mod p, K = f^x mod p
// and H = hash(V_C || V_S || I_C || I_S || K_S || e || f || K) for group 14
// with SHA-1 (8.2) and with SHA-256 (RFC 8268, 3). RFC 4251, 5: the
// residues are in 0 <= x < p. Expected values: OpenSSL, Python, hashlib.
#[test]
fn group14_matches_openssl_and_hashlib() {
    assert_eq!(run_fixed("group14", &GROUP14), 2);
}

// spec: RFC4253:8:22
// RFC 4253, 8: K enters the hash as an mpint. A K with a leading zero byte
// is encoded one byte shorter, one with the top bit set gets a zero byte in
// front; hashlib over the hand-built encoding gives the expected H.
#[test]
fn the_shared_secret_is_hashed_as_an_mpint() {
    assert_eq!(run_fixed("group14-k-leading-zero", &GROUP14), 1);
    assert_eq!(run_fixed("group14-k-top-bit", &GROUP14), 1);
    let row = &rows("fixed")
        .into_iter()
        .find(|row| row[1] == "group14-k-leading-zero")
        .unwrap();
    assert!(row[6].starts_with("00"), "the vector's K starts with zero");
}

// spec: RFC9142:3.2.2:4 RFC9142:4:9
// RFC 8268, 3: diffie-hellman-group15-sha512; OpenSSL, Python, hashlib.
#[test]
fn group15_matches_openssl_and_hashlib() {
    assert_eq!(run_fixed("group15", &GROUP15), 1);
}

// spec: RFC9142:3.2.2:6 RFC9142:4:10
// RFC 8268, 3: diffie-hellman-group16-sha512; OpenSSL, Python, hashlib.
#[test]
fn group16_matches_openssl_and_hashlib() {
    assert_eq!(run_fixed("group16", &GROUP16), 1);
}

// spec: RFC9142:3.2.2:8 RFC9142:4:11
// RFC 8268, 3: diffie-hellman-group17-sha512; OpenSSL, Python, hashlib.
#[test]
fn group17_matches_openssl_and_hashlib() {
    assert_eq!(run_fixed("group17", &GROUP17), 1);
}

// spec: RFC9142:3.2.2:10 RFC9142:4:12
// RFC 8268, 3: diffie-hellman-group18-sha512; OpenSSL, Python, hashlib.
#[test]
fn group18_matches_openssl_and_hashlib() {
    assert_eq!(run_fixed("group18", &GROUP18), 1);
}

// spec: RFC4419:3:6 RFC4419:3:8 RFC4419:3:9 RFC4419:3:33 RFC4419:3:34 RFC4419:3:35 RFC4419:3:36 RFC4419:3:37 RFC4419:3:38 RFC4419:3:39 RFC4419:3:40 RFC4419:3:41 RFC4419:4:1 RFC9142:3.2.1:4 RFC9142:4:5
// RFC 4419, 3 "Diffie-Hellman Group and Key Exchange": e = g^x mod p and
// K = f^x mod p in a group the server sent, and H = hash(V_C || V_S || I_C
// || I_S || K_S || min || n || max || p || g || e || f || K). The group is
// from `openssl dhparam`; e, K by Python's pow, H by hashlib.
#[test]
fn group_exchange_matches_python_and_hashlib() {
    let inputs = Inputs::new();
    let all = rows("gex");
    assert_eq!(all.len(), 1);
    let [_, _, hash, min, n, max, p, g, x, e, f, k, h] = all[0][..] else {
        panic!("malformed vector line");
    };
    let request = GexRequest::new(
        min.parse().unwrap(),
        n.parse().unwrap(),
        max.parse().unwrap(),
    )
    .unwrap();
    let group = Group::from_peer(&unhex(p), &unhex(g), request).unwrap();
    let client = DhClient::from_private_exponent(&group, &unhex(x)).unwrap();
    assert_eq!(client.e(), unhex(e));
    let secret = client.shared_secret(&unhex(f)).unwrap();
    assert_eq!(&secret[..], unhex(k));
    let secret = client.finish(&unhex(f)).unwrap();
    let got = gex_exchange_hash(
        hash_named(hash),
        &inputs.transcript(),
        request,
        &group,
        client.e(),
        &unhex(f),
        &secret,
    )
    .unwrap();
    assert_eq!(got.as_bytes(), unhex(h));
    // The three sizes are part of the hash: another request, another H.
    let other = GexRequest::new(2048, 4096, 8192).unwrap();
    let changed = gex_exchange_hash(
        HashAlg::Sha256,
        &inputs.transcript(),
        other,
        &group,
        client.e(),
        &unhex(f),
        &secret,
    )
    .unwrap();
    assert_ne!(changed.as_bytes(), got.as_bytes());
}

// spec: RFC4419:3:18
// RFC 4419, 3: "they MUST accept the shared secret K only if 1 < K < p -
// 1". The vector (made by data/dh_vectors.py) is a 2048-bit composite
// modulus and an f of order 2, which passes every check on f; with the
// even exponent of the vector K is 1 and must be refused, with the next,
// odd exponent K is f and is accepted. It also pins that a modulus that is
// not prime is accepted as a group (RFC 4419, 7 asks for safe primes;
// OpenSSH's client does not test for them either).
#[test]
fn a_shared_secret_of_one_is_refused() {
    let all = rows("confine");
    assert_eq!(all.len(), 1);
    let [_, p, g, x, f] = all[0][..] else {
        panic!("malformed vector line");
    };
    let request = GexRequest::for_security_bits(128);
    let group = Group::from_peer(&unhex(p), &unhex(g), request).unwrap();
    let even = unhex(x);
    assert_eq!(even.last().unwrap() & 1, 0);
    let client = DhClient::from_private_exponent(&group, &even).unwrap();
    let err = client.shared_secret(&unhex(f)).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidPeerValue);

    let mut odd = even;
    *odd.last_mut().unwrap() |= 1;
    let client = DhClient::from_private_exponent(&group, &odd).unwrap();
    assert_eq!(&client.shared_secret(&unhex(f)).unwrap()[..], unhex(f));
}
