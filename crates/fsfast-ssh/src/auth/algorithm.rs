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
    /// lists): the server wants RSA signatures with SHA-1, which are made
    /// only with `allow_ssh_rsa_sha1`.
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
                "the server accepts RSA keys only with ssh-rsa signatures (RSA with SHA-1, \
                 weak), which are made only with the option allow_ssh_rsa_sha1; without it \
                 the server must accept rsa-sha2-256 or rsa-sha2-512"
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
/// * `ssh-rsa` (SHA-1) is never chosen here: see
///   [`signature_algorithm_candidates`].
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

/// `ssh-rsa`: RSA signatures with SHA-1 (RFC 4253, section 6.6).
const SSH_RSA_SHA1: &str = "ssh-rsa";

/// The signature algorithms to try for a user key of type `key`, in
/// order: the next one only after the server rejected the one before.
///
/// Without `allow_ssh_rsa_sha1` this is the one name of
/// [`choose_signature_algorithm`], or its refusal. With it, an RSA key may
/// in the end sign as `ssh-rsa`, RSA with **SHA-1**, which is weak and
/// which RFC 8332 replaced; it is there for servers that take an RSA key
/// in no other way (OpenSSH before 7.2, some appliances). The rules:
///
/// * `rsa-sha2-512` and `rsa-sha2-256` always come first. A server whose
///   `server-sig-algs` lists one of them is never sent `ssh-rsa`, also
///   when `disabled` rules the listed ones out.
/// * `server-sig-algs` without either `rsa-sha2` name, with `ssh-rsa`:
///   the server said what it takes, and the key is offered as `ssh-rsa`
///   at once. This is what OpenSSH's client does when `ssh-rsa` is in its
///   `PubkeyAcceptedAlgorithms` (`key_sig_algorithm` in `sshconnect2.c`:
///   the first accepted algorithm of the key's type that the server
///   lists).
/// * No `server-sig-algs` (RFC 8332, section 3.3: "clients MAY default to
///   an "ssh-rsa" signature" or to a new one): the first enabled
///   `rsa-sha2` name, and `ssh-rsa` only as a second attempt after the
///   server rejected that one. It costs such a server two of its
///   authentication attempts per RSA key, and spares every other server
///   the SHA-1 signature. (OpenSSH's client signs `ssh-rsa` at once in
///   this case when the name is accepted; the russh-based code this
///   replaces never did without `server-sig-algs`.)
/// * `disabled` naming `ssh-rsa` rules it out as it does any other name.
pub fn signature_algorithm_candidates(
    key: KeyAlgorithm,
    server_sig_algs: Option<&[String]>,
    disabled: &[String],
    allow_ssh_rsa_sha1: bool,
) -> Result<Vec<&'static str>, AlgorithmRefusal> {
    let sha1_usable = allow_ssh_rsa_sha1
        && key == KeyAlgorithm::Rsa
        && !disabled.iter().any(|d| d == SSH_RSA_SHA1);
    let lists = |name: &str| server_sig_algs.is_some_and(|l| l.iter().any(|n| n == name));
    match choose_signature_algorithm(key, server_sig_algs, disabled) {
        Ok(first) if sha1_usable && server_sig_algs.is_none() => Ok(vec![first, SSH_RSA_SHA1]),
        Ok(first) => Ok(vec![first]),
        // Both rsa-sha2 names are disabled; the server said nothing about
        // what it takes.
        Err(AlgorithmRefusal::Disabled) if sha1_usable && server_sig_algs.is_none() => {
            Ok(vec![SSH_RSA_SHA1])
        }
        Err(_)
            if sha1_usable
                && lists(SSH_RSA_SHA1)
                && !lists("rsa-sha2-512")
                && !lists("rsa-sha2-256") =>
        {
            Ok(vec![SSH_RSA_SHA1])
        }
        Err(refusal) => Err(refusal),
    }
}
