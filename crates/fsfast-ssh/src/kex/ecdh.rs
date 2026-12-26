//! Elliptic-curve Diffie-Hellman, client side: `curve25519-sha256` and
//! `curve25519-sha256@libssh.org` (RFC 8731) and `ecdh-sha2-nistp256`,
//! `-nistp384`, `-nistp521` (RFC 5656). The messages and the exchange hash
//! are those of RFC 5656, section 4, for all five.
//!
//! The arithmetic is `aws_lc_rs::agreement`. Ours are the checks the RFCs
//! put on the server's value before and after it, and the encoding of the
//! shared secret:
//!
//! - Q_S must have exactly the length of its form. aws-lc-rs alone would
//!   also take an X.509 `SubjectPublicKeyInfo` and, for the NIST curves, a
//!   compressed or hybrid point; none of those is what the RFCs put on the
//!   wire, so they are refused here, before any arithmetic.
//! - For the NIST curves aws-lc-rs checks that the point is on the curve
//!   and its coordinates are below the field prime. The three curves have
//!   cofactor 1, so that, with the point at infinity having no uncompressed
//!   encoding, is the full public key validation RFC 5656 demands.
//! - For X25519 an all-zero result is refused by AWS-LC and, again, by a
//!   constant-time comparison here (RFC 8731, section 3).
//!
//! Secret: the ephemeral private key (inside aws-lc-rs, which wipes it) and
//! the shared secret, which leaves this module only as a
//! [`SharedSecret`]. Public: the method, Q_C, Q_S and every length. The
//! one branch on secret data is the all-zero check, whose outcome the peer
//! learns anyway, and the removal of leading zero bytes that the `mpint`
//! encoding of K demands.

use std::fmt;

use aws_lc_rs::agreement::{self, PrivateKey, UnparsedPublicKey};
use subtle::ConstantTimeEq;

use super::{Method, Secret, SharedSecret, Transcript};
use crate::{Error, ErrorKind, Result};

/// The length of an X25519 public value: Q_C and Q_S of
/// `curve25519-sha256` (RFC 8731, section 3).
pub const X25519_PUBLIC_KEY_LEN: usize = 32;

/// The length of an uncompressed point of nistp256: `04 || X || Y`.
pub const NISTP256_POINT_LEN: usize = 65;

/// The length of an uncompressed point of nistp384.
pub const NISTP384_POINT_LEN: usize = 97;

/// The length of an uncompressed point of nistp521.
pub const NISTP521_POINT_LEN: usize = 133;

/// The first byte of an uncompressed point (SEC 1, section 2.3.3).
const UNCOMPRESSED_POINT: u8 = 0x04;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Curve {
    X25519,
    NistP256,
    NistP384,
    NistP521,
}

impl Curve {
    fn of(method: Method) -> Result<Self> {
        match method {
            Method::Curve25519Sha256 | Method::Curve25519Sha256Libssh => Ok(Self::X25519),
            Method::EcdhSha2Nistp256 => Ok(Self::NistP256),
            Method::EcdhSha2Nistp384 => Ok(Self::NistP384),
            Method::EcdhSha2Nistp521 => Ok(Self::NistP521),
            _ => Err(Error::new(
                ErrorKind::Unsupported,
                format!("{method} is not an elliptic-curve Diffie-Hellman method"),
            )),
        }
    }

    fn algorithm(self) -> &'static agreement::Algorithm {
        match self {
            Self::X25519 => &agreement::X25519,
            Self::NistP256 => &agreement::ECDH_P256,
            Self::NistP384 => &agreement::ECDH_P384,
            Self::NistP521 => &agreement::ECDH_P521,
        }
    }

    /// The exact length of a public value on the wire.
    fn public_len(self) -> usize {
        match self {
            Self::X25519 => X25519_PUBLIC_KEY_LEN,
            Self::NistP256 => NISTP256_POINT_LEN,
            Self::NistP384 => NISTP384_POINT_LEN,
            Self::NistP521 => NISTP521_POINT_LEN,
        }
    }
}

fn crypto(what: &'static str) -> Error {
    Error::new(ErrorKind::Crypto, what)
}

/// X25519 with the checks of RFC 8731, section 3: the peer's value must be
/// 32 bytes and the result must not be all zero. `use_secret` gets the 32
/// bytes of the result, which are secret and are wiped by aws-lc-rs when it
/// returns.
pub(crate) fn x25519_agree<R>(
    private: &PrivateKey,
    peer: &[u8],
    use_secret: impl FnOnce(&[u8]) -> Result<R>,
) -> Result<R> {
    if peer.len() != X25519_PUBLIC_KEY_LEN {
        return Err(Error::new(
            ErrorKind::InvalidPeerValue,
            format!(
                "the server's X25519 public key has {} bytes, not {X25519_PUBLIC_KEY_LEN}",
                peer.len()
            ),
        ));
    }
    let refused = || {
        Error::new(
            ErrorKind::InvalidPeerValue,
            "the X25519 shared secret is all zero: the server's public key has small order",
        )
    };
    agreement::agree(
        private,
        UnparsedPublicKey::new(&agreement::X25519, peer),
        // With the length right, the only failure left in AWS-LC is the
        // all-zero result.
        refused(),
        |secret| {
            // Our own check as well, on all bytes at once: which byte is
            // non-zero must not show in the time taken.
            let any = secret.iter().fold(0u8, |acc, byte| acc | byte);
            if bool::from(any.ct_eq(&0)) || secret.len() != X25519_PUBLIC_KEY_LEN {
                return Err(refused());
            }
            use_secret(secret)
        },
    )
}

/// The client's half of one elliptic-curve key exchange: an ephemeral key
/// pair, used once.
pub struct EcdhClient {
    method: Method,
    curve: Curve,
    /// Secret; wiped by aws-lc-rs on drop.
    private: PrivateKey,
    /// Q_C as it goes on the wire. Public.
    public: Vec<u8>,
}

impl fmt::Debug for EcdhClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EcdhClient")
            .field("method", &self.method)
            .finish_non_exhaustive()
    }
}

impl EcdhClient {
    /// A new ephemeral key pair for `method`, from the system's random
    /// number generator. Call it once per key exchange, also when rekeying.
    /// A method that is not one of the five of this module is
    /// [`ErrorKind::Unsupported`].
    pub fn new(method: Method) -> Result<Self> {
        let curve = Curve::of(method)?;
        let private = PrivateKey::generate(curve.algorithm())
            .map_err(|_| crypto("generating the ephemeral key failed"))?;
        Self::with_private(method, curve, private)
    }

    /// A key pair from fixed private key bytes, for known-answer tests.
    #[cfg(test)]
    pub(crate) fn from_private_key(method: Method, private: &[u8]) -> Result<Self> {
        let curve = Curve::of(method)?;
        let private = PrivateKey::from_private_key(curve.algorithm(), private)
            .map_err(|_| crypto("the private key was refused"))?;
        Self::with_private(method, curve, private)
    }

    fn with_private(method: Method, curve: Curve, private: PrivateKey) -> Result<Self> {
        let public = private
            .compute_public_key()
            .map_err(|_| crypto("computing the ephemeral public key failed"))?
            .as_ref()
            .to_vec();
        if public.len() != curve.public_len() {
            return Err(crypto("the ephemeral public key has an unexpected length"));
        }
        Ok(Self {
            method,
            curve,
            private,
            public,
        })
    }

    /// The method this key pair is for.
    pub fn method(&self) -> Method {
        self.method
    }

    /// Q_C, the content of the `string` of `SSH_MSG_KEX_ECDH_INIT`: the 32
    /// bytes of the X25519 public value, or the uncompressed point
    /// `04 || X || Y` of a NIST curve.
    pub fn public_key(&self) -> &[u8] {
        &self.public
    }

    /// Takes Q_S from `SSH_MSG_KEX_ECDH_REPLY`, validates it and returns
    /// the shared secret K as an `mpint`.
    ///
    /// K is the X25519 result read as a big-endian number (RFC 8731,
    /// section 3.1) or the x coordinate of the shared point (RFC 5656,
    /// section 4). A Q_S of the wrong length or form, a point that is not
    /// on the curve and an all-zero X25519 result are
    /// [`ErrorKind::InvalidPeerValue`]: the key exchange must fail with
    /// `SSH_DISCONNECT_KEY_EXCHANGE_FAILED`.
    pub fn finish(self, server_public: &[u8]) -> Result<SharedSecret> {
        if self.curve == Curve::X25519 {
            return x25519_agree(
                &self.private,
                server_public,
                SharedSecret::from_mpint_magnitude,
            );
        }
        let expected = self.curve.public_len();
        if server_public.len() != expected {
            return Err(Error::new(
                ErrorKind::InvalidPeerValue,
                format!(
                    "the server's {} public key has {} bytes, not {expected}",
                    self.method,
                    server_public.len()
                ),
            ));
        }
        // Compressed points (02, 03) may be used by RFC 5656 but no
        // implementation sends them and OpenSSH refuses them; the hybrid
        // form (06, 07) is not in RFC 5656 at all. With the length fixed
        // above these could only be malformed anyway.
        if server_public.first() != Some(&UNCOMPRESSED_POINT) {
            return Err(Error::new(
                ErrorKind::InvalidPeerValue,
                format!(
                    "the server's {} public key is not an uncompressed point",
                    self.method
                ),
            ));
        }
        agreement::agree(
            &self.private,
            UnparsedPublicKey::new(self.curve.algorithm(), server_public),
            Error::new(
                ErrorKind::InvalidPeerValue,
                format!(
                    "the server's {} public key is not a point of the curve",
                    self.method
                ),
            ),
            // The x coordinate, as long as the field; the mpint encoding
            // takes its leading zero bytes off.
            SharedSecret::from_mpint_magnitude,
        )
    }
}

/// The exchange hash H of RFC 5656, section 4, with the hash of `method`
/// (SHA-256, SHA-384 or SHA-512; RFC 5656, section 6.2.1, and RFC 8731,
/// section 3):
///
/// ```text
/// string V_C, string V_S, string I_C, string I_S, string K_S,
/// string Q_C, string Q_S, mpint K
/// ```
pub fn exchange_hash(
    method: Method,
    transcript: &Transcript<'_>,
    client_public: &[u8],
    server_public: &[u8],
    k: &SharedSecret,
) -> Result<Secret> {
    Curve::of(method)?;
    super::exchange_hash(method.hash(), transcript, client_public, server_public, k)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Generated by tests/ecdh_vectors.py: OpenSSL 4.1.1 and Python integers
    // agree on every secret. The server keys were random and searched for
    // secrets of each shape; `python3 tests/ecdh_vectors.py check` computes
    // every value below again from the client's private keys and the
    // server's public values, with both implementations.

    // x25519
    const X25519_CLIENT_PRIVATE: &str =
        "8e661e9883413899b2f4ba213aaebd94410c6c7626cee79c16476a45b2cfa211";
    const X25519_Q_C: &str = "55e5f0248f1c3795ccf8f778a57994cbb474d775c9aca96cc899e72af1cf7b08";
    const X25519_PLAIN_Q_S: &str =
        "2657763328a4acc1e86169a1d0920dd5617e794770d47422a27726a069f11351";
    const X25519_PLAIN_SECRET: &str =
        "7436a17505ba5dc42ecaab0f3fc1a434232bf7b2e9f8e8e1656b34f3be289217";
    const X25519_PLAIN_K_MPINT: &str = "\
        000000207436a17505ba5dc42ecaab0f3fc1a434232bf7b2e9f8e8e1656b34f3\
        be289217\
    ";
    const X25519_PLAIN_H: &str = "6490592a7a6cb5b8468a173370d418b77bc125f0f1851214cc3aceefe4978ad6";
    const X25519_TOP_BIT_Q_S: &str =
        "d479054b65dfbe367c1dbe09c26398d449173fcb8da8a64ac82442e00a60e01f";
    const X25519_TOP_BIT_SECRET: &str =
        "c8940eca27555db60b05d20b5956c5ec237467529e2f96216bfa66dc7aef9640";
    const X25519_TOP_BIT_K_MPINT: &str = "\
        0000002100c8940eca27555db60b05d20b5956c5ec237467529e2f96216bfa66\
        dc7aef9640\
    ";
    const X25519_TOP_BIT_H: &str =
        "7bb93b2fc78e95cef216e8ddf4f70273bd152da59d92da06931b028251a3b31b";
    const X25519_LEADING_ZERO_THEN_TOP_BIT_Q_S: &str =
        "6f5d92aee82476a3225a7a1da72c4b07a5d2259cb7b5fb124536c755ec14e230";
    const X25519_LEADING_ZERO_THEN_TOP_BIT_SECRET: &str =
        "00b19259cf9ba3e4394ca1deb366a9a280bb941970748cdbf90b12f3598d3247";
    const X25519_LEADING_ZERO_THEN_TOP_BIT_K_MPINT: &str = "\
        0000002000b19259cf9ba3e4394ca1deb366a9a280bb941970748cdbf90b12f3\
        598d3247\
    ";
    const X25519_LEADING_ZERO_THEN_TOP_BIT_H: &str =
        "5961058c91a231743d0582e44f89202f732498d91b4699f09034828d169c2e24";
    const X25519_LEADING_ZERO_Q_S: &str =
        "f3a3d523d779346e3190e0805ff7c13b542737fdd77607800f28faea4c992b04";
    const X25519_LEADING_ZERO_SECRET: &str =
        "0037189ce0bfbdb8b135344ac1d4c1ccbcb97599a5c26dd22df9697ff3801d31";
    const X25519_LEADING_ZERO_K_MPINT: &str = "\
        0000001f37189ce0bfbdb8b135344ac1d4c1ccbcb97599a5c26dd22df9697ff3\
        801d31\
    ";
    const X25519_LEADING_ZERO_H: &str =
        "6155f25faeeb867f6fda898090b299dcd0e259ce79f36aa2dfce16ba500bdfd1";

    // nistp256
    const NISTP256_CLIENT_PRIVATE: &str =
        "2682ec1758a3dd99bff75be51d971033087110553f7384d5ad57b9e24497a570";
    const NISTP256_Q_C: &str = "\
        0489574bb66fbeeabcf623c914a667bed39b9054fca19fb239915231a3fc18a4\
        03a7590bc481d41c8ad2a6bd075403963097a11e2777bfe434f5d686e4547013\
        c1\
    ";
    const NISTP256_PLAIN_Q_S: &str = "\
        045e414ff859fc4f945538ae614498de43a3fe84ae9077c1b2192b42eeccfe2e\
        3f901f798c7dbac6831093bac7f3d19b904f83ba021925edb86111b17889e92b\
        35\
    ";
    const NISTP256_PLAIN_SECRET: &str =
        "10a360c4b8cb34802e1113075fc7bbaf7d01e2b0177dc5e32a02e3f0e6ead107";
    const NISTP256_PLAIN_K_MPINT: &str = "\
        0000002010a360c4b8cb34802e1113075fc7bbaf7d01e2b0177dc5e32a02e3f0\
        e6ead107\
    ";
    const NISTP256_PLAIN_H: &str =
        "0a11d9e7bcca23581ed9d7a26d3411e4a9cae2e491ef00a59ca463e4af7df54e";
    const NISTP256_TOP_BIT_Q_S: &str = "\
        0461232476e6199d75aa74ea6eca25c5a8e615ff0d7dd70d85cb5eb82cd461e3\
        fee5b0c3e4fbd9d13e2a865fd95e21b48ca64bef0eadcfc8b0df74929101f405\
        4b\
    ";
    const NISTP256_TOP_BIT_SECRET: &str =
        "b226a088629972cb62de3ade40822eed20dec934401aa14df77811f57f0d1857";
    const NISTP256_TOP_BIT_K_MPINT: &str = "\
        0000002100b226a088629972cb62de3ade40822eed20dec934401aa14df77811\
        f57f0d1857\
    ";
    const NISTP256_TOP_BIT_H: &str =
        "2d9d7e70b3e89887da41ee5d1b5187c78ba5dc46d8a21d28e27939dcec74631f";
    const NISTP256_LEADING_ZERO_THEN_TOP_BIT_Q_S: &str = "\
        0490762a80fe8d411775aea7d457d0c79da9ab4864106d8c6c5de6c9fa6ae358\
        86efa1cca644ddc5df15ccd289e890014d92168d4197e1d71b8868fd8486b4ae\
        c0\
    ";
    const NISTP256_LEADING_ZERO_THEN_TOP_BIT_SECRET: &str =
        "00bfa3daaff6c17aa0d80680c10dd0d2a79940ad4a266f29589920c4c7b191b5";
    const NISTP256_LEADING_ZERO_THEN_TOP_BIT_K_MPINT: &str = "\
        0000002000bfa3daaff6c17aa0d80680c10dd0d2a79940ad4a266f29589920c4\
        c7b191b5\
    ";
    const NISTP256_LEADING_ZERO_THEN_TOP_BIT_H: &str =
        "87f0b556711c2750bba0d078435daa08153fccc37866da644fe0b4e0a3905891";
    const NISTP256_LEADING_ZERO_Q_S: &str = "\
        04070b279f62fb0504606cbf1ed76668e569ffba63420031507d34be872765e9\
        27f9d217fcc426c4eed235b550278cb9ffb7c75bd35497b74d54e85e418a6a5a\
        9e\
    ";
    const NISTP256_LEADING_ZERO_SECRET: &str =
        "007fe4b3d20599bbac1eb3109e3bdc5a17731884afe06b69d26ee5928ee96d18";
    const NISTP256_LEADING_ZERO_K_MPINT: &str = "\
        0000001f7fe4b3d20599bbac1eb3109e3bdc5a17731884afe06b69d26ee5928e\
        e96d18\
    ";
    const NISTP256_LEADING_ZERO_H: &str =
        "c0450f8b355bc5ac374c2fbfb2fb10b7445c0d75ff7cae3ceca6003cea14bd3a";
    const NISTP256_BAD_OFF_CURVE: &str = "\
        045e414ff859fc4f945538ae614498de43a3fe84ae9077c1b2192b42eeccfe2e\
        3f901f798c7dbac6831093bac7f3d19b904f83ba021925edb86111b17889e92b\
        34\
    ";
    const NISTP256_BAD_X_IS_P: &str = "\
        04ffffffff00000001000000000000000000000000ffffffffffffffffffffff\
        ff901f798c7dbac6831093bac7f3d19b904f83ba021925edb86111b17889e92b\
        35\
    ";
    const NISTP256_BAD_ZERO_ZERO: &str = "\
        0400000000000000000000000000000000000000000000000000000000000000\
        0000000000000000000000000000000000000000000000000000000000000000\
        00\
    ";
    const NISTP256_FORM_COMPRESSED: &str = "\
        035e414ff859fc4f945538ae614498de43a3fe84ae9077c1b2192b42eeccfe2e\
        3f\
    ";
    const NISTP256_FORM_HYBRID: &str = "\
        075e414ff859fc4f945538ae614498de43a3fe84ae9077c1b2192b42eeccfe2e\
        3f901f798c7dbac6831093bac7f3d19b904f83ba021925edb86111b17889e92b\
        35\
    ";
    const NISTP256_FORM_INFINITY: &str = "00";
    const NISTP256_FORM_SPKI: &str = "\
        3059301306072a8648ce3d020106082a8648ce3d030107034200045e414ff859\
        fc4f945538ae614498de43a3fe84ae9077c1b2192b42eeccfe2e3f901f798c7d\
        bac6831093bac7f3d19b904f83ba021925edb86111b17889e92b35\
    ";

    // nistp384
    const NISTP384_CLIENT_PRIVATE: &str = "\
        bc3a6de16627fee69b827288546b62910f663e715bbf16be35fd681e4053d0ac\
        b95011fad6c27bc8e40e74f8dec208e0\
    ";
    const NISTP384_Q_C: &str = "\
        041169c004ac00f185b89018c9eeffc8ac1207ff3c6d000e964127e93526d02c\
        bacde6cd3d9263fa43374b9e810f6ce9b10890d4ca2f164b3454db67d0c5592d\
        cfeea35728b2ddf88e0b5e6394d88d8f71950fb30fb12573f19d716ee5a7eca5\
        bc\
    ";
    const NISTP384_PLAIN_Q_S: &str = "\
        041dae81b293d046e7eb39660bceff958a189488329da03e1bf5e4e878c86527\
        05f4cd9c83eb5999fc52bd7aa332c957ed42158b2daec4614cbe935b73710f62\
        0297f3204515ea70cc7be3bae3d45a3432c895130f1f395a99967d527aa9911b\
        f5\
    ";
    const NISTP384_PLAIN_SECRET: &str = "\
        2bde56885eb561e3ffe67d2c6f4b9872a050be30ea30d8e5692ca24e3b4ef738\
        43e36973a41ac22346a6739f588cefe2\
    ";
    const NISTP384_PLAIN_K_MPINT: &str = "\
        000000302bde56885eb561e3ffe67d2c6f4b9872a050be30ea30d8e5692ca24e\
        3b4ef73843e36973a41ac22346a6739f588cefe2\
    ";
    const NISTP384_PLAIN_H: &str = "\
        5290d5a2a3f8d8a2675bbb6527088d004ad84ad99e4d4c182f794bc274517ad1\
        5af91ca1cb9a0ccce764932131e12d18\
    ";
    const NISTP384_TOP_BIT_Q_S: &str = "\
        04ab46ce37c59705e27d26cddffb6ecaaedf6825d99dd46f1a3e8731fd30af77\
        9959d224929a9ea881d302794caad3c08bc82cc0cd82236b048715b5813c69d7\
        e184c6e21a531978abff8b73c79535b32fd6c950639613daeb0e4fa01d49273a\
        3d\
    ";
    const NISTP384_TOP_BIT_SECRET: &str = "\
        89d72efa8479a06f36b814fca7790387856bf0d3c29459ef5a998eff12b91204\
        03605101dcc73e61c43b71a1ed3c81e3\
    ";
    const NISTP384_TOP_BIT_K_MPINT: &str = "\
        000000310089d72efa8479a06f36b814fca7790387856bf0d3c29459ef5a998e\
        ff12b9120403605101dcc73e61c43b71a1ed3c81e3\
    ";
    const NISTP384_TOP_BIT_H: &str = "\
        6de16b800bb3150d34f0ac4e159aeb9a45184fc5e2fd18118559223c5c851111\
        e4f3af1e221e7f49ae827cf6c6a927ea\
    ";
    const NISTP384_LEADING_ZERO_Q_S: &str = "\
        0455c8327a038eab459221c45ea435339cc8c454f789c78348b66a02c7f81f3b\
        047852dd5ec49d3a2c37cdfccddebd04b260ce43ac75551029aa6dff4bec4e18\
        5fb108f2e6a581a389377b646262a89d7dc1275a7de97cd9fe6b7a583917c801\
        2d\
    ";
    const NISTP384_LEADING_ZERO_SECRET: &str = "\
        00532cbe9ae7db9cceb1de31b12891df0fe9c89fe3895b85d451d784f2d02643\
        3fb1d7fe9bfd37e385ff35a92cd67420\
    ";
    const NISTP384_LEADING_ZERO_K_MPINT: &str = "\
        0000002f532cbe9ae7db9cceb1de31b12891df0fe9c89fe3895b85d451d784f2\
        d026433fb1d7fe9bfd37e385ff35a92cd67420\
    ";
    const NISTP384_LEADING_ZERO_H: &str = "\
        ccaa18d0c724f2d890d199082b3135a8f1bc4d2c51410f9158d20709bcec657d\
        e068f65116fd6542bed2b1c0fce07fd0\
    ";
    const NISTP384_LEADING_ZERO_THEN_TOP_BIT_Q_S: &str = "\
        044667d3f54f2fe83ebc1fdb5a722ea6af4802eb37b35c7b7a8cb977ccd757e4\
        7de95e1a0f958be8a68a5ac03debb5601e21fac7497eceab176e8f418a2f9256\
        47951cc881a416f975ccc7fc4634c2011bb489398923dc34861690480037bf7a\
        28\
    ";
    const NISTP384_LEADING_ZERO_THEN_TOP_BIT_SECRET: &str = "\
        00973c614d20a9e1dcb5b2a994e8cca0949e8fd93c8d3c00dbeeb34033c5216b\
        fc8ea56970d652e6137947c97b0fe96b\
    ";
    const NISTP384_LEADING_ZERO_THEN_TOP_BIT_K_MPINT: &str = "\
        0000003000973c614d20a9e1dcb5b2a994e8cca0949e8fd93c8d3c00dbeeb340\
        33c5216bfc8ea56970d652e6137947c97b0fe96b\
    ";
    const NISTP384_LEADING_ZERO_THEN_TOP_BIT_H: &str = "\
        e98492df68dfc454a1ba877e9caa0addf33e9226422d229d228d96767b570f8e\
        a13ca112a0918b4754984260cc705d64\
    ";
    const NISTP384_BAD_OFF_CURVE: &str = "\
        041dae81b293d046e7eb39660bceff958a189488329da03e1bf5e4e878c86527\
        05f4cd9c83eb5999fc52bd7aa332c957ed42158b2daec4614cbe935b73710f62\
        0297f3204515ea70cc7be3bae3d45a3432c895130f1f395a99967d527aa9911b\
        f4\
    ";
    const NISTP384_BAD_X_IS_P: &str = "\
        04ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff\
        feffffffff0000000000000000ffffffff42158b2daec4614cbe935b73710f62\
        0297f3204515ea70cc7be3bae3d45a3432c895130f1f395a99967d527aa9911b\
        f5\
    ";
    const NISTP384_BAD_ZERO_ZERO: &str = "\
        0400000000000000000000000000000000000000000000000000000000000000\
        0000000000000000000000000000000000000000000000000000000000000000\
        0000000000000000000000000000000000000000000000000000000000000000\
        00\
    ";
    const NISTP384_FORM_COMPRESSED: &str = "\
        031dae81b293d046e7eb39660bceff958a189488329da03e1bf5e4e878c86527\
        05f4cd9c83eb5999fc52bd7aa332c957ed\
    ";
    const NISTP384_FORM_HYBRID: &str = "\
        071dae81b293d046e7eb39660bceff958a189488329da03e1bf5e4e878c86527\
        05f4cd9c83eb5999fc52bd7aa332c957ed42158b2daec4614cbe935b73710f62\
        0297f3204515ea70cc7be3bae3d45a3432c895130f1f395a99967d527aa9911b\
        f5\
    ";
    const NISTP384_FORM_INFINITY: &str = "00";
    const NISTP384_FORM_SPKI: &str = "\
        3076301006072a8648ce3d020106052b81040022036200041dae81b293d046e7\
        eb39660bceff958a189488329da03e1bf5e4e878c8652705f4cd9c83eb5999fc\
        52bd7aa332c957ed42158b2daec4614cbe935b73710f620297f3204515ea70cc\
        7be3bae3d45a3432c895130f1f395a99967d527aa9911bf5\
    ";

    // nistp521
    const NISTP521_CLIENT_PRIVATE: &str = "\
        01cad1c3fd82ac7b9ffcd1b6d573ec843843bcf1c8448660b0c4eedf9666d2e3\
        b83dd3499dd7284879e049358727a6619b55673d83c3a12ef5b4a3684d4b9142\
        1527\
    ";
    const NISTP521_Q_C: &str = "\
        040153f0451928f9cf0538fdb95b17b163e41fe477353c3cce238a92f34e8593\
        cf64566aa296422e7d6af3a7f9e58c5ab3e1a61990176e2512128622c114e633\
        d2c9260149d1f3304fa3d540c8ac768c759b3c9312953e2b5799e2d33881943d\
        d2a5e51c2c4a6b32bcda7cb13adc24f5d5e0a928c1353b34da070395b3079334\
        6154d372e8\
    ";
    const NISTP521_LEADING_ZERO_Q_S: &str = "\
        040169ffc7b234ea4592fa6ce8adc723ee938f590d2b619e14be7606fc651918\
        42efe70dbc372e701c80ff328064fb5391eb6f0c83dc433b1eceb632a56c04a4\
        1e1686007d3ed400d6c7e1d34261f14ccd40c3bd20e8e7155f06ef09957b8489\
        3a58f5e38aefedb588c19adbaf5be22d0ad801c783c0ee99640e53492dec4ba6\
        31d3503e74\
    ";
    const NISTP521_LEADING_ZERO_SECRET: &str = "\
        002d803d33a2acc17f1226e3aa6d2a7a2af0a918e100ee95583e01f30447bc77\
        5b4a0b70a429a90e2ea96a2020a1780dde2f889eade23c35125623a1a5efdf89\
        816a\
    ";
    const NISTP521_LEADING_ZERO_K_MPINT: &str = "\
        000000412d803d33a2acc17f1226e3aa6d2a7a2af0a918e100ee95583e01f304\
        47bc775b4a0b70a429a90e2ea96a2020a1780dde2f889eade23c35125623a1a5\
        efdf89816a\
    ";
    const NISTP521_LEADING_ZERO_H: &str = "\
        08f5c1222fd832dde72e68b09dd1d4ade73537b6ac6bf2532e2e4e80f528df59\
        fe861184ac5dff08c98d184f24d259cdf838d07e8f15acb653bd3afbff6f5a41\
    ";
    const NISTP521_PLAIN_Q_S: &str = "\
        04003fd499a793c992770481b7acab7504fb860ead99de617afa992b78a11469\
        581a875aa47d57aee375ac94f059829606c8af0a217b9011ed5b9b0c725fe02b\
        53fcdb01fe6b3a9a5dad21df966678325b74d272f52b1ae940c6f7ddc042d9ec\
        0686b735a7050387e540dd05a6c88fd89c2a86be774db2b97f9c42018b2d2abc\
        d69ec8ad59\
    ";
    const NISTP521_PLAIN_SECRET: &str = "\
        01d946253d57fefe64a07c9230fc5cad469c38e5283fdd23adbd6b0634164958\
        b56957a44de78f3aafdc309b9c5bd0f327bb15678f255cc8694d98644b1475f2\
        c304\
    ";
    const NISTP521_PLAIN_K_MPINT: &str = "\
        0000004201d946253d57fefe64a07c9230fc5cad469c38e5283fdd23adbd6b06\
        34164958b56957a44de78f3aafdc309b9c5bd0f327bb15678f255cc8694d9864\
        4b1475f2c304\
    ";
    const NISTP521_PLAIN_H: &str = "\
        ef994ab8fa3b3bac9792da7b7ed4f6fab8736c443e617e23ee56fac9742f7bdc\
        44bbfe85ed4d96e286c25ddcd883ff39f778a13272ba400d379c75e95168bc62\
    ";
    const NISTP521_LEADING_ZERO_THEN_TOP_BIT_Q_S: &str = "\
        04003647396bc4af0d861b37a9a0525ccacc8824fbd3d7ce5e5000a4e77c007f\
        6077ae7900652270005da81818e27c941fa3183aa9b86650193bf2824ec5f02a\
        3b57dc00edaf2ae70bc475c17dda486f3973b61eabce920552d3ff3661a6cb04\
        cdad6077fe2cc43f0b21d4791ad34d9f5d4416a5a72cdfa65586a20a11020843\
        4aedd0a8bf\
    ";
    const NISTP521_LEADING_ZERO_THEN_TOP_BIT_SECRET: &str = "\
        0085684f3b1e3c820f9ff3993648e736c776c4b9e5b8193b9298df01e5d0a3a8\
        0979081633cd0000557cd04c71d47c3f205ad9280502daf359b6a27aded4ef17\
        94bf\
    ";
    const NISTP521_LEADING_ZERO_THEN_TOP_BIT_K_MPINT: &str = "\
        000000420085684f3b1e3c820f9ff3993648e736c776c4b9e5b8193b9298df01\
        e5d0a3a80979081633cd0000557cd04c71d47c3f205ad9280502daf359b6a27a\
        ded4ef1794bf\
    ";
    const NISTP521_LEADING_ZERO_THEN_TOP_BIT_H: &str = "\
        292a0c4123e2ce3a5b489fd2070a72267edac414b224026eb8a03337cfde688c\
        82807c8d7e9aeba9630355513fad01cc6353bb95f760c7af54027396c1a999b8\
    ";
    const NISTP521_BAD_OFF_CURVE: &str = "\
        04003fd499a793c992770481b7acab7504fb860ead99de617afa992b78a11469\
        581a875aa47d57aee375ac94f059829606c8af0a217b9011ed5b9b0c725fe02b\
        53fcdb01fe6b3a9a5dad21df966678325b74d272f52b1ae940c6f7ddc042d9ec\
        0686b735a7050387e540dd05a6c88fd89c2a86be774db2b97f9c42018b2d2abc\
        d69ec8ad58\
    ";
    const NISTP521_BAD_X_IS_P: &str = "\
        0401ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff\
        ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff\
        ffffff01fe6b3a9a5dad21df966678325b74d272f52b1ae940c6f7ddc042d9ec\
        0686b735a7050387e540dd05a6c88fd89c2a86be774db2b97f9c42018b2d2abc\
        d69ec8ad59\
    ";
    const NISTP521_BAD_ZERO_ZERO: &str = "\
        0400000000000000000000000000000000000000000000000000000000000000\
        0000000000000000000000000000000000000000000000000000000000000000\
        0000000000000000000000000000000000000000000000000000000000000000\
        0000000000000000000000000000000000000000000000000000000000000000\
        0000000000\
    ";
    const NISTP521_BAD_X_PLUS_P: &str = "\
        04023fd499a793c992770481b7acab7504fb860ead99de617afa992b78a11469\
        581a875aa47d57aee375ac94f059829606c8af0a217b9011ed5b9b0c725fe02b\
        53fcda01fe6b3a9a5dad21df966678325b74d272f52b1ae940c6f7ddc042d9ec\
        0686b735a7050387e540dd05a6c88fd89c2a86be774db2b97f9c42018b2d2abc\
        d69ec8ad59\
    ";
    const NISTP521_FORM_COMPRESSED: &str = "\
        03003fd499a793c992770481b7acab7504fb860ead99de617afa992b78a11469\
        581a875aa47d57aee375ac94f059829606c8af0a217b9011ed5b9b0c725fe02b\
        53fcdb\
    ";
    const NISTP521_FORM_HYBRID: &str = "\
        07003fd499a793c992770481b7acab7504fb860ead99de617afa992b78a11469\
        581a875aa47d57aee375ac94f059829606c8af0a217b9011ed5b9b0c725fe02b\
        53fcdb01fe6b3a9a5dad21df966678325b74d272f52b1ae940c6f7ddc042d9ec\
        0686b735a7050387e540dd05a6c88fd89c2a86be774db2b97f9c42018b2d2abc\
        d69ec8ad59\
    ";
    const NISTP521_FORM_INFINITY: &str = "00";
    const NISTP521_FORM_SPKI: &str = "\
        30819b301006072a8648ce3d020106052b810400230381860004003fd499a793\
        c992770481b7acab7504fb860ead99de617afa992b78a11469581a875aa47d57\
        aee375ac94f059829606c8af0a217b9011ed5b9b0c725fe02b53fcdb01fe6b3a\
        9a5dad21df966678325b74d272f52b1ae940c6f7ddc042d9ec0686b735a70503\
        87e540dd05a6c88fd89c2a86be774db2b97f9c42018b2d2abcd69ec8ad59\
    ";

    // X25519 public values that give the all-zero secret
    const X25519_SMALL_ORDER: [&str; 7] = [
        "0000000000000000000000000000000000000000000000000000000000000000",
        "0100000000000000000000000000000000000000000000000000000000000000",
        "e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800",
        "5f9c95bca3508c24b1d0b1559c83ef5b04445cc4581c8e86d8224eddd09f1157",
        "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
        "edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
        "eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
    ];

    fn hex(text: &str) -> Vec<u8> {
        let digits: Vec<u8> = text
            .bytes()
            .filter(|b| !b.is_ascii_whitespace())
            .map(|b| (b as char).to_digit(16).unwrap() as u8)
            .collect();
        assert_eq!(digits.len() % 2, 0);
        digits
            .chunks(2)
            .map(|pair| pair[0] << 4 | pair[1])
            .collect()
    }

    /// The transcript of tests/ecdh_vectors.py (`TRANSCRIPT`).
    fn transcript_parts() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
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
        (i_c, i_s, k_s)
    }

    fn vector_hash(method: Method, q_c: &[u8], q_s: &[u8], k: &SharedSecret) -> Vec<u8> {
        let (i_c, i_s, k_s) = transcript_parts();
        let transcript = Transcript {
            client_id: b"SSH-2.0-fsfast_0.1",
            server_id: b"SSH-2.0-OpenSSH_10.0 vector",
            client_kexinit: &i_c,
            server_kexinit: &i_s,
            host_key: &k_s,
        };
        exchange_hash(method, &transcript, q_c, q_s, k)
            .unwrap()
            .as_bytes()
            .to_vec()
    }

    /// (Q_S, raw secret, K as mpint, H), all from tests/ecdh_vectors.py.
    type Case = (&'static str, &'static str, &'static str, &'static str);

    /// Runs the exchange with the fixed client key against each recorded
    /// server value and compares Q_C, K and H with the other
    /// implementations' answers.
    fn check_vectors(method: Method, private: &str, q_c: &str, cases: &[Case]) {
        for (q_s, secret, k_mpint, h) in cases {
            let client = EcdhClient::from_private_key(method, &hex(private)).unwrap();
            assert_eq!(client.public_key(), hex(q_c), "{method}: Q_C");
            let k = client.finish(&hex(q_s)).unwrap();
            assert_eq!(k.encoded(), hex(k_mpint), "{method}: K");
            // The vector's mpint is the vector's raw secret, re-encoded here
            // by the rule of RFC 4251, so a wrong pin would show.
            let raw = hex(secret);
            let digits: Vec<u8> = raw.iter().copied().skip_while(|b| *b == 0).collect();
            let pad = usize::from(digits[0] & 0x80 != 0);
            assert_eq!(k.encoded().len(), 4 + pad + digits.len());
            assert_eq!(&k.encoded()[4 + pad..], digits);
            assert_eq!(
                vector_hash(method, &hex(q_c), &hex(q_s), &k),
                hex(h),
                "{method}: H"
            );
        }
    }

    fn rejected(method: Method, private: &str, q_s: &[u8]) -> Error {
        EcdhClient::from_private_key(method, &hex(private))
            .unwrap()
            .finish(q_s)
            .unwrap_err()
    }

    /// What aws-lc-rs does with `peer` when nothing of ours is in front.
    fn aws_lc_alone(alg: &'static agreement::Algorithm, private: &str, peer: &[u8]) -> bool {
        let key = PrivateKey::from_private_key(alg, &hex(private)).unwrap();
        agreement::agree(&key, UnparsedPublicKey::new(alg, peer), (), |_| Ok(())).is_ok()
    }

    // spec: RFC8731:3:6 RFC8731:3:7 RFC8731:3:15
    // RFC 8731, 3: the Diffie-Hellman is X25519 as RFC 7748 describes it,
    // with RFC 7748's encodings. The vector is RFC 7748, section 6.1:
    // Alice's private key, Bob's public key, their shared secret.
    #[test]
    fn x25519_is_the_function_of_rfc_7748() {
        let alice = "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a";
        let alice_public = "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a";
        let bob_public = "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f";
        let shared = "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742";
        let client = EcdhClient::from_private_key(Method::Curve25519Sha256, &hex(alice)).unwrap();
        assert_eq!(client.public_key(), hex(alice_public));
        let k = client.finish(&hex(bob_public)).unwrap();
        // 0x4a has a clear top bit: 32 bytes, in the order X25519 gave them.
        let mut expected = vec![0, 0, 0, 32];
        expected.extend(hex(shared));
        assert_eq!(k.encoded(), expected);
    }

    const X25519_CASES: [Case; 4] = [
        (
            X25519_PLAIN_Q_S,
            X25519_PLAIN_SECRET,
            X25519_PLAIN_K_MPINT,
            X25519_PLAIN_H,
        ),
        (
            X25519_TOP_BIT_Q_S,
            X25519_TOP_BIT_SECRET,
            X25519_TOP_BIT_K_MPINT,
            X25519_TOP_BIT_H,
        ),
        (
            X25519_LEADING_ZERO_Q_S,
            X25519_LEADING_ZERO_SECRET,
            X25519_LEADING_ZERO_K_MPINT,
            X25519_LEADING_ZERO_H,
        ),
        (
            X25519_LEADING_ZERO_THEN_TOP_BIT_Q_S,
            X25519_LEADING_ZERO_THEN_TOP_BIT_SECRET,
            X25519_LEADING_ZERO_THEN_TOP_BIT_K_MPINT,
            X25519_LEADING_ZERO_THEN_TOP_BIT_H,
        ),
    ];

    // spec: RFC8731:3:2 RFC8731:3:5 RFC8731:3:14 RFC8731:3:16 RFC8731:3.1:1 RFC8731:3.1:2 RFC8731:3.1:3 RFC8731:3.1:5 RFC8731:3.1:6 RFC8731:3.1:7 RFC4253:8:22
    // RFC 8731, 3 and 3.1: 32-byte public values; the 32 bytes of X25519
    // are read as a big-endian number without reversing them and encoded
    // as an mpint (RFC 4251, 5); the exchange hash has the structure of
    // RFC 5656, 4, with SHA-256. Differential against OpenSSL 4.1.1 and
    // Python integers (tests/ecdh_vectors.py), with secrets whose first byte is
    // below 0x80, at or above it (padding byte), zero (one byte shorter)
    // and zero followed by a set top bit.
    #[test]
    fn curve25519_matches_openssl_for_every_shape_of_k() {
        check_vectors(
            Method::Curve25519Sha256,
            X25519_CLIENT_PRIVATE,
            X25519_Q_C,
            &X25519_CASES,
        );
        assert_eq!(hex(X25519_Q_C).len(), X25519_PUBLIC_KEY_LEN);
        let lengths: Vec<usize> = X25519_CASES.iter().map(|c| hex(c.2).len()).collect();
        assert_eq!(lengths, [4 + 32, 4 + 33, 4 + 31, 4 + 32]);
    }

    // spec: OPENSSH-PROTOCOL:1.8:2
    // OpenSSH PROTOCOL, 1.8: curve25519-sha256@libssh.org is identical to
    // curve25519-sha256.
    #[test]
    fn the_libssh_name_is_the_same_method() {
        check_vectors(
            Method::Curve25519Sha256Libssh,
            X25519_CLIENT_PRIVATE,
            X25519_Q_C,
            &X25519_CASES,
        );
    }

    // spec: RFC8731:3:8 RFC8731:3:9
    // RFC 8731, 3: the all-zero shared secret aborts the exchange. Fed
    // with the u-coordinates of the points of small order of the curve and
    // its twist (0, 1, the two of order 8, p - 1) and the non-canonical
    // p and p + 1; tests/ecdh_vectors.py checks that each gives zero with Python
    // integers and is refused by OpenSSL.
    #[test]
    fn x25519_values_of_small_order_are_refused() {
        for u in X25519_SMALL_ORDER {
            let err = rejected(Method::Curve25519Sha256, X25519_CLIENT_PRIVATE, &hex(u));
            assert_eq!(err.kind(), ErrorKind::InvalidPeerValue, "{u}");
            // AWS-LC refuses these itself; our constant-time comparison is
            // a second check behind it and cannot be reached separately.
            assert!(!aws_lc_alone(
                &agreement::X25519,
                X25519_CLIENT_PRIVATE,
                &hex(u)
            ));
        }
    }

    // spec: RFC8731:3:10
    // RFC 8731, 3: a public key that does not have the expected length
    // aborts the exchange: one byte short, one byte long, empty, the 56
    // bytes of curve448. The last is a valid key inside an X.509
    // SubjectPublicKeyInfo, which aws-lc-rs alone accepts.
    #[test]
    fn x25519_values_of_another_length_are_refused() {
        let good = hex(X25519_PLAIN_Q_S);
        let mut long = good.clone();
        long.push(0);
        let mut spki = hex("302a300506032b656e032100");
        spki.extend_from_slice(&good);
        assert!(aws_lc_alone(
            &agreement::X25519,
            X25519_CLIENT_PRIVATE,
            &spki
        ));
        for bad in [&good[..31], &long[..], &[][..], &[9u8; 56][..], &spki[..]] {
            let err = rejected(Method::Curve25519Sha256, X25519_CLIENT_PRIVATE, bad);
            assert_eq!(
                err.kind(),
                ErrorKind::InvalidPeerValue,
                "{} bytes",
                bad.len()
            );
        }
    }

    // spec: RFC8731:3:13
    // RFC 8731, 3: no validation beyond RFC 7748, which masks the top bit
    // of the u-coordinate and takes non-canonical values modulo p: both
    // are accepted and give the secret of the canonical value.
    #[test]
    fn x25519_values_are_not_validated_further() {
        let k_of = |q_s: &[u8]| {
            EcdhClient::from_private_key(Method::Curve25519Sha256, &hex(X25519_CLIENT_PRIVATE))
                .unwrap()
                .finish(q_s)
                .unwrap()
                .encoded()
                .to_vec()
        };
        let mut top_bit = hex(X25519_PLAIN_Q_S);
        top_bit[31] |= 0x80;
        assert_eq!(k_of(&top_bit), hex(X25519_PLAIN_K_MPINT));
        // u = 2 and u = p + 2 = 2^255 - 17 (little-endian).
        let mut two = [0u8; 32];
        two[0] = 2;
        let mut p_plus_two = [0xffu8; 32];
        p_plus_two[0] = 0xef;
        p_plus_two[31] = 0x7f;
        assert_eq!(k_of(&p_plus_two), k_of(&two));
    }

    const NISTP256_CASES: [Case; 4] = [
        (
            NISTP256_PLAIN_Q_S,
            NISTP256_PLAIN_SECRET,
            NISTP256_PLAIN_K_MPINT,
            NISTP256_PLAIN_H,
        ),
        (
            NISTP256_TOP_BIT_Q_S,
            NISTP256_TOP_BIT_SECRET,
            NISTP256_TOP_BIT_K_MPINT,
            NISTP256_TOP_BIT_H,
        ),
        (
            NISTP256_LEADING_ZERO_Q_S,
            NISTP256_LEADING_ZERO_SECRET,
            NISTP256_LEADING_ZERO_K_MPINT,
            NISTP256_LEADING_ZERO_H,
        ),
        (
            NISTP256_LEADING_ZERO_THEN_TOP_BIT_Q_S,
            NISTP256_LEADING_ZERO_THEN_TOP_BIT_SECRET,
            NISTP256_LEADING_ZERO_THEN_TOP_BIT_K_MPINT,
            NISTP256_LEADING_ZERO_THEN_TOP_BIT_H,
        ),
    ];
    const NISTP384_CASES: [Case; 4] = [
        (
            NISTP384_PLAIN_Q_S,
            NISTP384_PLAIN_SECRET,
            NISTP384_PLAIN_K_MPINT,
            NISTP384_PLAIN_H,
        ),
        (
            NISTP384_TOP_BIT_Q_S,
            NISTP384_TOP_BIT_SECRET,
            NISTP384_TOP_BIT_K_MPINT,
            NISTP384_TOP_BIT_H,
        ),
        (
            NISTP384_LEADING_ZERO_Q_S,
            NISTP384_LEADING_ZERO_SECRET,
            NISTP384_LEADING_ZERO_K_MPINT,
            NISTP384_LEADING_ZERO_H,
        ),
        (
            NISTP384_LEADING_ZERO_THEN_TOP_BIT_Q_S,
            NISTP384_LEADING_ZERO_THEN_TOP_BIT_SECRET,
            NISTP384_LEADING_ZERO_THEN_TOP_BIT_K_MPINT,
            NISTP384_LEADING_ZERO_THEN_TOP_BIT_H,
        ),
    ];
    // A 521-bit coordinate in 66 bytes begins with 0x00 or 0x01, so the
    // first byte never has its top bit set.
    const NISTP521_CASES: [Case; 3] = [
        (
            NISTP521_PLAIN_Q_S,
            NISTP521_PLAIN_SECRET,
            NISTP521_PLAIN_K_MPINT,
            NISTP521_PLAIN_H,
        ),
        (
            NISTP521_LEADING_ZERO_Q_S,
            NISTP521_LEADING_ZERO_SECRET,
            NISTP521_LEADING_ZERO_K_MPINT,
            NISTP521_LEADING_ZERO_H,
        ),
        (
            NISTP521_LEADING_ZERO_THEN_TOP_BIT_Q_S,
            NISTP521_LEADING_ZERO_THEN_TOP_BIT_SECRET,
            NISTP521_LEADING_ZERO_THEN_TOP_BIT_K_MPINT,
            NISTP521_LEADING_ZERO_THEN_TOP_BIT_H,
        ),
    ];

    // spec: RFC5656:4:1 RFC5656:4:2 RFC5656:4:3 RFC5656:4:7 RFC5656:4:9 RFC5656:4:10 RFC5656:4:11 RFC5656:4:22 RFC5656:4:30 RFC5656:6.2.1:1 RFC5656:6.2.1:2 RFC5656:6.2.1:3 RFC5656:6.3:2 RFC9142:3:3 RFC5656:10.1:1 RFC5656:10.1:3 RFC5656:10.1:4 RFC5656:10.1:5 RFC5656:10.1:6
    // RFC 5656, 4: ECDH on the curve of the method name; public keys are
    // uncompressed octet strings; the shared key is the x coordinate of
    // the shared point as an integer, an mpint in the exchange hash.
    // RFC 5656, 6.2.1 and 6.3: SHA-256 for nistp256, SHA-384 for nistp384,
    // SHA-512 for nistp521. Differential against OpenSSL 4.1.1 and Python
    // integers (tests/ecdh_vectors.py) with x coordinates of every mpint shape.
    #[test]
    fn nist_curves_match_openssl_for_every_shape_of_k() {
        check_vectors(
            Method::EcdhSha2Nistp256,
            NISTP256_CLIENT_PRIVATE,
            NISTP256_Q_C,
            &NISTP256_CASES,
        );
        check_vectors(
            Method::EcdhSha2Nistp384,
            NISTP384_CLIENT_PRIVATE,
            NISTP384_Q_C,
            &NISTP384_CASES,
        );
        check_vectors(
            Method::EcdhSha2Nistp521,
            NISTP521_CLIENT_PRIVATE,
            NISTP521_Q_C,
            &NISTP521_CASES,
        );
        for (q_c, len) in [
            (NISTP256_Q_C, NISTP256_POINT_LEN),
            (NISTP384_Q_C, NISTP384_POINT_LEN),
            (NISTP521_Q_C, NISTP521_POINT_LEN),
        ] {
            assert_eq!(hex(q_c).len(), len);
            assert_eq!(hex(q_c)[0], 0x04);
        }
        // The digest lengths show which hash made H.
        assert_eq!(hex(NISTP256_PLAIN_H).len(), 32);
        assert_eq!(hex(NISTP384_PLAIN_H).len(), 48);
        assert_eq!(hex(NISTP521_PLAIN_H).len(), 64);
    }

    // spec: RFC5656:4:5 RFC5656:4:6
    // RFC 5656, 4: a received public key is validated and the exchange
    // fails if it is not valid. Fed with a point off the curve (a valid
    // point with the lowest bit of y flipped), a coordinate that is not
    // below the field prime (x = p; for nistp521 also x + p of a valid
    // point, which fits in 66 bytes) and (0, 0). OpenSSL refuses each too.
    #[test]
    fn nist_points_that_are_not_on_the_curve_are_refused() {
        let cases: [(Method, &str, &[&str]); 3] = [
            (
                Method::EcdhSha2Nistp256,
                NISTP256_CLIENT_PRIVATE,
                &[
                    NISTP256_BAD_OFF_CURVE,
                    NISTP256_BAD_X_IS_P,
                    NISTP256_BAD_ZERO_ZERO,
                ],
            ),
            (
                Method::EcdhSha2Nistp384,
                NISTP384_CLIENT_PRIVATE,
                &[
                    NISTP384_BAD_OFF_CURVE,
                    NISTP384_BAD_X_IS_P,
                    NISTP384_BAD_ZERO_ZERO,
                ],
            ),
            (
                Method::EcdhSha2Nistp521,
                NISTP521_CLIENT_PRIVATE,
                &[
                    NISTP521_BAD_OFF_CURVE,
                    NISTP521_BAD_X_IS_P,
                    NISTP521_BAD_ZERO_ZERO,
                    NISTP521_BAD_X_PLUS_P,
                ],
            ),
        ];
        for (method, private, bad) in cases {
            for point in bad {
                let point = hex(point);
                assert_eq!(point.len(), Curve::of(method).unwrap().public_len());
                let err = rejected(method, private, &point);
                assert_eq!(err.kind(), ErrorKind::InvalidPeerValue, "{method}");
                assert!(err.message().contains("not a point of the curve"));
            }
        }
    }

    // spec: RFC5656:4:8 OPENSSH-PROTOCOL:1.4:3
    // RFC 5656, 4: keys are octet strings of SEC 1, 2.3.3; "point
    // compression MAY be used". We send uncompressed points and, as
    // OpenSSH does (sshbuf_get_ec), refuse everything else: the compressed
    // and the hybrid form of a valid point, the point at infinity (one
    // zero byte), the point inside a SubjectPublicKeyInfo, and a valid
    // point one byte short or long. aws-lc-rs alone accepts the compressed
    // form and the SubjectPublicKeyInfo, so these checks are ours.
    #[test]
    fn nist_points_in_another_form_or_length_are_refused() {
        let cases = [
            (
                Method::EcdhSha2Nistp256,
                &agreement::ECDH_P256,
                NISTP256_CLIENT_PRIVATE,
                NISTP256_PLAIN_Q_S,
                [
                    NISTP256_FORM_COMPRESSED,
                    NISTP256_FORM_HYBRID,
                    NISTP256_FORM_INFINITY,
                    NISTP256_FORM_SPKI,
                ],
            ),
            (
                Method::EcdhSha2Nistp384,
                &agreement::ECDH_P384,
                NISTP384_CLIENT_PRIVATE,
                NISTP384_PLAIN_Q_S,
                [
                    NISTP384_FORM_COMPRESSED,
                    NISTP384_FORM_HYBRID,
                    NISTP384_FORM_INFINITY,
                    NISTP384_FORM_SPKI,
                ],
            ),
            (
                Method::EcdhSha2Nistp521,
                &agreement::ECDH_P521,
                NISTP521_CLIENT_PRIVATE,
                NISTP521_PLAIN_Q_S,
                [
                    NISTP521_FORM_COMPRESSED,
                    NISTP521_FORM_HYBRID,
                    NISTP521_FORM_INFINITY,
                    NISTP521_FORM_SPKI,
                ],
            ),
        ];
        for (method, alg, private, good, forms) in cases {
            for form in forms {
                let err = rejected(method, private, &hex(form));
                assert_eq!(err.kind(), ErrorKind::InvalidPeerValue, "{method}");
            }
            assert!(aws_lc_alone(alg, private, &hex(forms[0])), "compressed");
            assert!(
                aws_lc_alone(alg, private, &hex(forms[3])),
                "SubjectPublicKeyInfo"
            );
            let good = hex(good);
            let mut long = good.clone();
            long.push(0);
            for bad in [&good[..good.len() - 1], &long[..], &[][..]] {
                let err = rejected(method, private, bad);
                assert_eq!(err.kind(), ErrorKind::InvalidPeerValue);
                assert!(err.message().contains("bytes, not"));
            }
        }
    }

    // spec: none
    // Our own API: a method that is not elliptic-curve Diffie-Hellman has
    // no client here and no exchange hash.
    #[test]
    fn other_methods_are_unsupported() {
        for method in [Method::MlKem768X25519Sha256, Method::DhGroup14Sha256] {
            assert_eq!(
                EcdhClient::new(method).unwrap_err().kind(),
                ErrorKind::Unsupported
            );
        }
    }
}
