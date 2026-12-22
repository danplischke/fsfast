//! Which signature algorithm a user key signs with (RFC 8332, section 3.3;
//! RFC 8308, section 3.1).

use std::fmt;

use crate::keys::KeyAlgorithm;

/// Why a key is not offered to the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlgorithmRefusal {
    /// Every signature algorithm of the key is in the caller's list of
    /// disabled algorithms (paramiko's `disabled_algorithms["pubkeys"]`).
    Disabled,
    /// The server's `server-sig-algs` lists `ssh-rsa` and neither
    /// `rsa-sha2-256` nor `rsa-sha2-512` (or the caller disabled those it
    /// lists): the server wants RSA signatures with SHA-1, which we never
    /// make.
    OnlySha1,
    /// The server's `server-sig-algs` lists no RSA algorithm that we may
    /// use, and not `ssh-rsa` either.
    NotAccepted,
}

impl fmt::Display for AlgorithmRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Disabled => "the key's signature algorithms are disabled by disabled_algorithms",
            Self::OnlySha1 => {
                "the server accepts RSA keys only with ssh-rsa (SHA-1) signatures, which fsfast \
                 does not make; the server must accept rsa-sha2-256 or rsa-sha2-512"
            }
            Self::NotAccepted => {
                "the server's server-sig-algs lists no RSA signature algorithm that is enabled"
            }
        })
    }
}

/// The signature algorithm, and with it the "public key algorithm name" of
/// the request, for a user key of type `key`.
///
/// * Ed25519 and ECDSA keys have one algorithm, their key type name. It is
///   used without consulting `server_sig_algs` (RFC 8308, section 3.1: "a
///   client MAY send a user authentication request using a public key
///   algorithm not included"), unless `disabled` names it.
/// * An RSA key signs as the first of `rsa-sha2-512` and `rsa-sha2-256`
///   that `disabled` does not name and that the server lists; a server
///   that sent no `server-sig-algs` (`None`) is assumed to take both (RFC
///   8332, section 3.3: "clients MAY default to one of the new
///   algorithms"). Each key is offered under one name only, so that an RSA
///   key costs one of the server's attempts.
/// * `ssh-rsa` (SHA-1) is never chosen.
pub fn choose_signature_algorithm(
    key: KeyAlgorithm,
    server_sig_algs: Option<&[String]>,
    disabled: &[String],
) -> Result<&'static str, AlgorithmRefusal> {
    let is_disabled = |name: &str| disabled.iter().any(|d| d == name);
    let candidates = key.signature_algorithms();
    if key != KeyAlgorithm::Rsa {
        return candidates
            .iter()
            .copied()
            .find(|name| !is_disabled(name))
            .ok_or(AlgorithmRefusal::Disabled);
    }
    if candidates.iter().all(|name| is_disabled(name)) {
        return Err(AlgorithmRefusal::Disabled);
    }
    let Some(listed) = server_sig_algs else {
        return candidates
            .iter()
            .copied()
            .find(|name| !is_disabled(name))
            .ok_or(AlgorithmRefusal::Disabled);
    };
    let lists = |name: &str| listed.iter().any(|l| l == name);
    candidates
        .iter()
        .copied()
        .find(|name| !is_disabled(name) && lists(name))
        .ok_or(if lists("ssh-rsa") {
            AlgorithmRefusal::OnlySha1
        } else {
            AlgorithmRefusal::NotAccepted
        })
}
