//! `mlkem768x25519-sha256`, client side: the ML-KEM-768 and X25519 hybrid
//! of draft-ietf-sshm-mlkem-hybrid-kex (revision 10), as OpenSSH 10.0 and
//! russh 0.65.4 implement it.
//!
//! The client sends `C_INIT = C_PK2 || C_PK1`: an ML-KEM-768 encapsulation
//! key (1184 bytes) and an X25519 public value (32 bytes). The server
//! answers `S_REPLY = S_CT2 || S_PK1`: an ML-KEM-768 ciphertext (1088
//! bytes) and its X25519 public value. With K_PQ decapsulated from S_CT2
//! and K_CL the X25519 result, `K = SHA-256(K_PQ || K_CL)`, and K enters
//! the exchange hash and the key derivation as a `string`, not an `mpint`.
//!
//! ML-KEM is `aws_lc_rs::kem`, X25519 is `aws_lc_rs::agreement`. Ours are
//! the exact length check on S_REPLY, the X25519 checks of RFC 8731
//! (shared with `curve25519-sha256`) and the combiner.
//!
//! A ciphertext of the right length that the server did not make is not
//! an error of ML-KEM: decapsulation then returns a pseudorandom secret
//! (FIPS 203, "implicit rejection"), the two sides compute different
//! exchange hashes and the signature check of the transport fails.
//!
//! Secret: both private keys (inside aws-lc-rs, wiped on drop), K_PQ, K_CL
//! and K. Public: C_INIT, S_REPLY and all lengths, which are constants.
//! Nothing here branches on a secret except the all-zero check of X25519,
//! whose outcome the peer learns anyway.

use std::fmt;

use aws_lc_rs::agreement::{self, PrivateKey};
use aws_lc_rs::kem::{self, Ciphertext, DecapsulationKey};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use super::ecdh::{X25519_PUBLIC_KEY_LEN, x25519_agree};
use super::{HashAlg, Secret, SharedSecret, Transcript};
use crate::{Error, ErrorKind, Result};

/// The length of an ML-KEM-768 encapsulation key, C_PK2 (FIPS 203,
/// table 3).
pub const MLKEM768_ENCAPSULATION_KEY_LEN: usize = 1184;

/// The length of an ML-KEM-768 ciphertext, S_CT2 (FIPS 203, table 3).
pub const MLKEM768_CIPHERTEXT_LEN: usize = 1088;

/// The length of an ML-KEM shared secret, K_PQ.
pub const MLKEM_SHARED_SECRET_LEN: usize = 32;

/// The exact length of C_INIT: 1184 + 32.
pub const C_INIT_LEN: usize = MLKEM768_ENCAPSULATION_KEY_LEN + X25519_PUBLIC_KEY_LEN;

/// The exact length of S_REPLY: 1088 + 32.
pub const S_REPLY_LEN: usize = MLKEM768_CIPHERTEXT_LEN + X25519_PUBLIC_KEY_LEN;

/// The hash of the method: of the combiner, of the exchange hash and of
/// the key derivation.
pub const HASH: HashAlg = HashAlg::Sha256;

fn crypto(what: &'static str) -> Error {
    Error::new(ErrorKind::Crypto, what)
}

/// The client's half of one `mlkem768x25519-sha256` key exchange: an
/// ephemeral ML-KEM-768 key pair and an ephemeral X25519 key pair, used
/// once.
pub struct MlKem768X25519Client {
    /// Secret; wiped by aws-lc-rs on drop.
    decapsulation: DecapsulationKey,
    /// Secret; wiped by aws-lc-rs on drop.
    x25519: PrivateKey,
    /// C_INIT as it goes on the wire. Public.
    c_init: Vec<u8>,
}

impl fmt::Debug for MlKem768X25519Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MlKem768X25519Client")
            .finish_non_exhaustive()
    }
}

impl MlKem768X25519Client {
    /// New ephemeral key pairs from the system's random number generator.
    /// Call it once per key exchange, also when rekeying.
    pub fn new() -> Result<Self> {
        let decapsulation = DecapsulationKey::generate(&kem::ML_KEM_768)
            .map_err(|_| crypto("generating the ML-KEM-768 key failed"))?;
        let x25519 = PrivateKey::generate(&agreement::X25519)
            .map_err(|_| crypto("generating the X25519 key failed"))?;
        let encapsulation = decapsulation
            .encapsulation_key()
            .and_then(|key| key.key_bytes())
            .map_err(|_| crypto("reading the ML-KEM-768 encapsulation key failed"))?;
        Self::with_keys(decapsulation, encapsulation.as_ref(), x25519)
    }

    /// Key pairs from fixed bytes, for known-answer tests: the expanded
    /// 2400-byte ML-KEM-768 decapsulation key and the 32-byte X25519
    /// private key.
    #[cfg(test)]
    pub(crate) fn from_private_keys(decapsulation: &[u8], x25519: &[u8]) -> Result<Self> {
        // A key that aws-lc-rs builds from bytes cannot give its public
        // half. FIPS 203, algorithm 16: dk = dk_PKE (1152 bytes for
        // ML-KEM-768) || ek || H(ek) || z.
        let encapsulation = &decapsulation[1152..1152 + MLKEM768_ENCAPSULATION_KEY_LEN];
        let decapsulation = DecapsulationKey::new(&kem::ML_KEM_768, decapsulation)
            .map_err(|_| crypto("the ML-KEM-768 key was refused"))?;
        let x25519 = PrivateKey::from_private_key(&agreement::X25519, x25519)
            .map_err(|_| crypto("the X25519 key was refused"))?;
        Self::with_keys(decapsulation, encapsulation, x25519)
    }

    fn with_keys(
        decapsulation: DecapsulationKey,
        encapsulation: &[u8],
        x25519: PrivateKey,
    ) -> Result<Self> {
        let x25519_public = x25519
            .compute_public_key()
            .map_err(|_| crypto("computing the X25519 public key failed"))?;
        // C_INIT = C_PK2 || C_PK1: the post-quantum key first.
        let mut c_init = Vec::with_capacity(C_INIT_LEN);
        c_init.extend_from_slice(encapsulation);
        c_init.extend_from_slice(x25519_public.as_ref());
        if encapsulation.len() != MLKEM768_ENCAPSULATION_KEY_LEN || c_init.len() != C_INIT_LEN {
            return Err(crypto("a public key has an unexpected length"));
        }
        Ok(Self {
            decapsulation,
            x25519,
            c_init,
        })
    }

    /// C_INIT, the content of the `string` of `SSH_MSG_KEX_HYBRID_INIT`:
    /// the ML-KEM-768 encapsulation key followed by the X25519 public
    /// value, [`C_INIT_LEN`] bytes.
    pub fn c_init(&self) -> &[u8] {
        &self.c_init
    }

    /// Takes S_REPLY from `SSH_MSG_KEX_HYBRID_REPLY` and returns the
    /// shared secret K = SHA-256(K_PQ || K_CL) as a `string`.
    ///
    /// An S_REPLY that is not exactly [`S_REPLY_LEN`] bytes, and an
    /// X25519 value that gives the all-zero result, are
    /// [`ErrorKind::InvalidPeerValue`]: the key exchange must fail with
    /// `SSH_DISCONNECT_KEY_EXCHANGE_FAILED`. The length is checked before
    /// anything is decapsulated.
    pub fn finish(self, s_reply: &[u8]) -> Result<SharedSecret> {
        if s_reply.len() != S_REPLY_LEN {
            return Err(Error::new(
                ErrorKind::InvalidPeerValue,
                format!(
                    "the server's hybrid reply has {} bytes, not {S_REPLY_LEN}",
                    s_reply.len()
                ),
            ));
        }
        let (ciphertext, x25519_public) = s_reply
            .split_at_checked(MLKEM768_CIPHERTEXT_LEN)
            .ok_or_else(|| crypto("the reply is shorter than a ciphertext"))?;
        let k_pq = self
            .decapsulation
            .decapsulate(Ciphertext::from(ciphertext))
            .map_err(|_| {
                Error::new(
                    ErrorKind::InvalidPeerValue,
                    "ML-KEM-768 decapsulation of the server's ciphertext failed",
                )
            })?;
        if k_pq.as_ref().len() != MLKEM_SHARED_SECRET_LEN {
            return Err(crypto("the ML-KEM shared secret has an unexpected length"));
        }
        x25519_agree(&self.x25519, x25519_public, |k_cl| {
            // K = HASH(K_PQ || K_CL), both as the fixed-length byte arrays
            // they are: 32 bytes each, no mpint, nothing stripped.
            let mut hasher = Sha256::new();
            hasher.update(k_pq.as_ref());
            hasher.update(k_cl);
            let mut k = sha2::digest::Output::<Sha256>::default();
            hasher.finalize_into(&mut k);
            let secret = SharedSecret::from_string(k.as_slice());
            k.as_mut_slice().zeroize();
            secret
        })
    }
}

/// The exchange hash H of the method (section 2.5 of the draft), SHA-256
/// over
///
/// ```text
/// string V_C, string V_S, string I_C, string I_S, string K_S,
/// string C_INIT, string S_REPLY, string K
/// ```
pub fn exchange_hash(
    transcript: &Transcript<'_>,
    c_init: &[u8],
    s_reply: &[u8],
    k: &SharedSecret,
) -> Result<Secret> {
    super::exchange_hash(HASH, transcript, c_init, s_reply, k)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::kex::{KeyUse, derive_key};

    /// `tests/mlkem_openssl_vector.txt`: ML-KEM-768 by OpenSSL 4.1.1,
    /// X25519 by Python integers checked against OpenSSL, the hashes by
    /// hashlib (gen_vectors.py).
    fn vector() -> HashMap<&'static str, Vec<u8>> {
        include_str!("../../tests/mlkem_openssl_vector.txt")
            .lines()
            .filter(|line| !line.starts_with('#') && !line.is_empty())
            .map(|line| {
                let (name, value) = line.split_once('=').unwrap();
                let digits: Vec<u8> = value
                    .bytes()
                    .map(|b| (b as char).to_digit(16).unwrap() as u8)
                    .collect();
                let bytes = digits
                    .chunks(2)
                    .map(|pair| pair[0] << 4 | pair[1])
                    .collect();
                (name, bytes)
            })
            .collect()
    }

    fn client(v: &HashMap<&'static str, Vec<u8>>) -> MlKem768X25519Client {
        MlKem768X25519Client::from_private_keys(&v["decapsulation_key"], &v["x25519_private"])
            .unwrap()
    }

    /// The transcript of gen_vectors.py (`TRANSCRIPT`).
    fn vector_hash(c_init: &[u8], s_reply: &[u8], k: &SharedSecret) -> Vec<u8> {
        let mut i_c = vec![20];
        i_c.extend(0u8..16);
        i_c.extend_from_slice(b"client kexinit payload");
        let mut i_s = vec![20];
        i_s.extend(16u8..32);
        i_s.extend_from_slice(b"server kexinit payload, longer");
        let mut k_s = Vec::new();
        crate::wire::put_string(&mut k_s, b"ssh-ed25519").unwrap();
        let key: Vec<u8> = (100u8..132).collect();
        crate::wire::put_string(&mut k_s, &key).unwrap();
        let transcript = Transcript {
            client_id: b"SSH-2.0-fsfast_0.1",
            server_id: b"SSH-2.0-OpenSSH_10.0 vector",
            client_kexinit: &i_c,
            server_kexinit: &i_s,
            host_key: &k_s,
        };
        exchange_hash(&transcript, c_init, s_reply, k)
            .unwrap()
            .as_bytes()
            .to_vec()
    }

    fn string(bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        crate::wire::put_string(&mut out, bytes).unwrap();
        out
    }

    // spec: SSH-MLKEM:1:3 SSH-MLKEM:2.1:4 SSH-MLKEM:2.1:6 SSH-MLKEM:2.1:10 SSH-MLKEM:2.1:11 SSH-MLKEM:2.1:15 SSH-MLKEM:2.1:16 SSH-MLKEM:2.1:19 SSH-MLKEM:2.3.3:1 SSH-MLKEM:2.3.3:2 SSH-MLKEM:2.3.3:4 SSH-MLKEM:2.3.3:5 SSH-MLKEM:2.3.3:6 SSH-MLKEM:2.3.3:7 SSH-MLKEM:2.4:1 SSH-MLKEM:2.4:2 SSH-MLKEM:2.5:1 SSH-MLKEM:2.5:2 SSH-MLKEM:2.5:3 SSH-MLKEM:2.5:4 SSH-MLKEM:2.5:5 SSH-MLKEM:2.5:6 SSH-MLKEM:2.5:7 SSH-MLKEM:2.5:8 SSH-MLKEM:2.5:9 SSH-MLKEM:2.5:10 SSH-MLKEM:2.5:11 SSH-MLKEM:2.5:12
    // draft-ietf-sshm-mlkem-hybrid-kex-10, 2.1, 2.3.3, 2.4, 2.5: C_INIT is
    // the ML-KEM-768 encapsulation key followed by the X25519 public key;
    // K_PQ is decapsulated from the first 1088 bytes of S_REPLY, K_CL is
    // X25519 with the last 32; K = SHA-256(K_PQ || K_CL) enters H and the
    // key derivation as a string. Known answer made without AWS-LC: the
    // key pair and the ciphertext are OpenSSL's, K_CL is Python's and
    // OpenSSL's, K, H and the derived key are hashlib's.
    #[test]
    fn known_answer_from_openssl() {
        let v = vector();
        let client = client(&v);
        assert_eq!(client.c_init(), v["c_init"]);
        let k = client.finish(&v["s_reply"]).unwrap();
        assert_eq!(k.encoded(), string(&v["k"]));
        let h = vector_hash(&v["c_init"], &v["s_reply"], &k);
        assert_eq!(h, v["h"]);
        let key = derive_key(
            HASH,
            k.encoded(),
            &h,
            KeyUse::EncryptionClientToServer,
            &h,
            64,
        )
        .unwrap();
        assert_eq!(key.as_bytes(), v["key_c_64"]);

        // The combiner, spelled out: K_PQ first, then K_CL, nothing else.
        let mut combiner = Sha256::new();
        combiner.update(&v["k_pq"]);
        combiner.update(&v["k_cl"]);
        assert_eq!(combiner.finalize().as_slice(), v["k"]);
    }

    // spec: SSH-MLKEM:2.4:3 SSH-MLKEM:2.4:4 SSH-MLKEM:6:5 SSH-MLKEM:6:6
    // draft-ietf-sshm-mlkem-hybrid-kex-10, 2.4 and 6: K_CL enters the
    // combiner as a fixed-length array of 32 bytes, not as an mpint. The
    // server's X25519 key of this vector makes K_CL begin with a zero
    // byte, which an mpint would drop; K_CL of the first vector begins
    // with 0x91, where an mpint would add a byte.
    #[test]
    fn k_cl_is_hashed_as_32_bytes_whatever_its_value() {
        let v = vector();
        assert_eq!(v["zero_k_cl"][0], 0);
        assert!(v["k_cl"][0] >= 0x80);
        let k = client(&v).finish(&v["zero_s_reply"]).unwrap();
        assert_eq!(k.encoded(), string(&v["zero_k"]));
        assert_eq!(
            vector_hash(&v["c_init"], &v["zero_s_reply"], &k),
            v["zero_h"]
        );
    }
}
