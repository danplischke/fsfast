//! `SSH_MSG_KEXINIT` (RFC 4253, section 7.1): building ours, parsing the
//! server's, and choosing the algorithms.
//!
//! Everything here is public data: both `SSH_MSG_KEXINIT` payloads cross
//! the network before any key exists.

use crate::kex::Method;
use crate::keys::verify;
use crate::wire::{Reader, put_string};

use super::codec::{Cipher, Mac};
use super::error::{
    TransportError, TransportErrorKind, TransportResult, no_common_algorithm, printable, protocol,
};
use super::msg;

/// The longest algorithm name accepted in a name-list of the server:
/// RFC 4251, section 6, limits names to 64 characters.
pub const MAX_ALGORITHM_NAME_LEN: usize = 64;

/// The indicator of RFC 8308, section 2.1, in our first `kex_algorithms`.
pub const EXT_INFO_C: &str = "ext-info-c";
/// The server's indicator of RFC 8308; never a key exchange method.
pub const EXT_INFO_S: &str = "ext-info-s";
/// The client's strict key exchange marker (OpenSSH `PROTOCOL`, 1.10).
pub const KEX_STRICT_C: &str = "kex-strict-c-v00@openssh.com";
/// The server's strict key exchange marker.
pub const KEX_STRICT_S: &str = "kex-strict-s-v00@openssh.com";

/// A compression algorithm of `SSH_MSG_KEXINIT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Compression {
    /// `none`.
    None,
    /// `zlib` (RFC 4253, section 6.2): from the first `SSH_MSG_NEWKEYS`.
    Zlib,
    /// `zlib@openssh.com` (OpenSSH `PROTOCOL`, 1.2): the same stream,
    /// started after user authentication.
    ZlibOpenssh,
}

impl Compression {
    /// Every compression algorithm.
    pub const ALL: [Self; 3] = [Self::ZlibOpenssh, Self::Zlib, Self::None];

    /// The name in `SSH_MSG_KEXINIT`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Zlib => "zlib",
            Self::ZlibOpenssh => "zlib@openssh.com",
        }
    }

    /// The algorithm with exactly this name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.name() == name)
    }
}

/// The host key algorithms offered by default, in order. `ssh-rsa` (RSA
/// with SHA-1, [`SSH_RSA_SHA1`]) is not among them: OpenSSH has refused it
/// by default since 8.8, and it is offered only where
/// [`Config::allow_ssh_rsa_sha1`](super::Config::allow_ssh_rsa_sha1) says
/// so.
pub const DEFAULT_HOST_KEY_ALGORITHMS: [&str; 6] = [
    "ssh-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "rsa-sha2-512",
    "rsa-sha2-256",
];

/// `ssh-rsa`: the RSA signature algorithm with **SHA-1** (RFC 4253,
/// section 6.6), as a host key algorithm and as a user authentication
/// algorithm. Weak; off unless `allow_ssh_rsa_sha1` is set.
pub const SSH_RSA_SHA1: &str = "ssh-rsa";

/// Our preference lists as algorithms, checked.
#[derive(Debug, Clone)]
pub(crate) struct Preferences {
    pub kex: Vec<Method>,
    pub host_key: Vec<&'static str>,
    pub ciphers: Vec<Cipher>,
    pub macs: Vec<Mac>,
    pub compression: Vec<Compression>,
}

fn parse_list<T: PartialEq>(
    what: &str,
    names: &[String],
    lookup: impl Fn(&str) -> Option<T>,
) -> TransportResult<Vec<T>> {
    let invalid = |message: String| TransportError::new(TransportErrorKind::InvalidConfig, message);
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let item = lookup(name).ok_or_else(|| {
            invalid(format!(
                "{what} algorithm {:?} is not implemented",
                printable(name.as_bytes())
            ))
        })?;
        if out.contains(&item) {
            return Err(invalid(format!(
                "{what} algorithm {name:?} is listed twice"
            )));
        }
        out.push(item);
    }
    // RFC 4253, 7.1: "Each name-list MUST contain at least one algorithm
    // name".
    if out.is_empty() {
        return Err(invalid(format!("no {what} algorithm is enabled")));
    }
    Ok(out)
}

impl Preferences {
    pub fn new(
        kex: &[String],
        host_key: &[String],
        allow_ssh_rsa_sha1: bool,
        ciphers: &[String],
        macs: &[String],
        compression: &[String],
    ) -> TransportResult<Self> {
        if !allow_ssh_rsa_sha1 && host_key.iter().any(|name| name == SSH_RSA_SHA1) {
            return Err(TransportError::new(
                TransportErrorKind::InvalidConfig,
                "host key algorithm \"ssh-rsa\" (RSA with SHA-1) is listed, but allow_ssh_rsa_sha1 is off",
            ));
        }
        Ok(Self {
            kex: parse_list("key exchange", kex, Method::from_name)?,
            host_key: parse_list("host key", host_key, |name| {
                verify::SIGNATURE_ALGORITHMS
                    .into_iter()
                    .find(|known| *known == name)
            })?,
            ciphers: parse_list("encryption", ciphers, Cipher::from_name)?,
            macs: parse_list("MAC", macs, Mac::from_name)?,
            compression: parse_list("compression", compression, Compression::from_name)?,
        })
    }
}

fn put_names<'a>(out: &mut Vec<u8>, names: impl Iterator<Item = &'a str>) {
    let at = out.len();
    out.extend_from_slice(&[0; 4]);
    for (i, name) in names.enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.extend_from_slice(name.as_bytes());
    }
    // Our lists are a few hundred bytes.
    let len = (out.len() - at - 4) as u32;
    if let Some(slot) = out.get_mut(at..at + 4) {
        slot.copy_from_slice(&len.to_be_bytes());
    }
}

/// The payload of our `SSH_MSG_KEXINIT`. `first` adds the two markers that
/// only the first one of a connection carries: `ext-info-c` (RFC 8308,
/// section 2.1) and `kex-strict-c-v00@openssh.com`, after the real
/// methods, so that the first name is always a method.
pub(crate) fn build_kexinit(preferences: &Preferences, cookie: [u8; 16], first: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(1024);
    out.push(msg::KEXINIT);
    out.extend_from_slice(&cookie);
    let markers: &[&str] = if first {
        &[EXT_INFO_C, KEX_STRICT_C]
    } else {
        &[]
    };
    put_names(
        &mut out,
        preferences
            .kex
            .iter()
            .map(|m| m.name())
            .chain(markers.iter().copied()),
    );
    put_names(&mut out, preferences.host_key.iter().copied());
    // The same lists for both directions (RFC 4253, 6.2, 6.3 and 6.4
    // recommend the same algorithm both ways).
    for _ in 0..2 {
        put_names(&mut out, preferences.ciphers.iter().map(|c| c.name()));
    }
    for _ in 0..2 {
        put_names(&mut out, preferences.macs.iter().map(|m| m.name()));
    }
    for _ in 0..2 {
        put_names(&mut out, preferences.compression.iter().map(|c| c.name()));
    }
    // languages, both ways: empty.
    out.extend_from_slice(&[0; 8]);
    // first_kex_packet_follows: we never guess.
    out.push(0);
    // reserved
    out.extend_from_slice(&[0; 4]);
    out
}

/// A name-list of the server, validated: names separated by commas, none
/// empty, none longer than [`MAX_ALGORITHM_NAME_LEN`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct NameList<'a>(&'a [u8]);

impl<'a> NameList<'a> {
    pub fn parse(bytes: &'a [u8]) -> TransportResult<Self> {
        let list = Self(bytes);
        if !bytes.is_empty() {
            for name in bytes.split(|b| *b == b',') {
                if name.is_empty() {
                    return Err(protocol("an empty name in a name-list"));
                }
                if name.len() > MAX_ALGORITHM_NAME_LEN {
                    return Err(protocol(format!(
                        "an algorithm name of {} bytes; the limit is {MAX_ALGORITHM_NAME_LEN}",
                        name.len()
                    )));
                }
            }
        }
        Ok(list)
    }

    pub fn names(&self) -> impl Iterator<Item = &'a [u8]> + use<'a> {
        self.0.split(|b| *b == b',').filter(|n| !n.is_empty())
    }

    pub fn contains(&self, name: &str) -> bool {
        self.names().any(|n| n == name.as_bytes())
    }

    pub fn first(&self) -> Option<&'a [u8]> {
        self.names().next()
    }

    fn describe(&self) -> String {
        printable_long(self.0)
    }
}

/// A whole name-list for an error message: escaped, cut to 512 bytes.
fn printable_long(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(64).take(8) {
        out.push_str(&printable(chunk));
    }
    if bytes.len() > 512 {
        out.push_str("...");
    }
    out
}

/// The fields of the server's `SSH_MSG_KEXINIT`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ServerKexInit<'a> {
    pub kex: NameList<'a>,
    pub host_key: NameList<'a>,
    pub cipher_c2s: NameList<'a>,
    pub cipher_s2c: NameList<'a>,
    pub mac_c2s: NameList<'a>,
    pub mac_s2c: NameList<'a>,
    pub compression_c2s: NameList<'a>,
    pub compression_s2c: NameList<'a>,
    pub first_kex_packet_follows: bool,
}

impl<'a> ServerKexInit<'a> {
    /// Parses the payload. A list that breaks the name-list rules, a
    /// payload that ends early and bytes after the reserved field are
    /// protocol errors. The cookie, the language lists and the reserved
    /// field are read and not used.
    pub fn parse(payload: &'a [u8]) -> TransportResult<Self> {
        let short = |_| protocol("SSH_MSG_KEXINIT ends early");
        let mut r = Reader::new(payload);
        if r.u8().map_err(short)? != msg::KEXINIT {
            return Err(protocol("not SSH_MSG_KEXINIT"));
        }
        r.take(16).map_err(short)?;
        let mut list = || NameList::parse(r.string().map_err(short)?);
        let kex = list()?;
        let host_key = list()?;
        let cipher_c2s = list()?;
        let cipher_s2c = list()?;
        let mac_c2s = list()?;
        let mac_s2c = list()?;
        let compression_c2s = list()?;
        let compression_s2c = list()?;
        list()?;
        list()?;
        let first_kex_packet_follows = r.u8().map_err(short)? != 0;
        r.u32().map_err(short)?;
        if !r.is_empty() {
            return Err(protocol(
                "bytes after the reserved field of SSH_MSG_KEXINIT",
            ));
        }
        Ok(Self {
            kex,
            host_key,
            cipher_c2s,
            cipher_s2c,
            mac_c2s,
            mac_s2c,
            compression_c2s,
            compression_s2c,
            first_kex_packet_follows,
        })
    }
}

/// The outcome of the negotiation, as algorithms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Chosen {
    pub kex: Method,
    pub host_key: &'static str,
    pub cipher_c2s: Cipher,
    pub cipher_s2c: Cipher,
    /// `None` when the cipher of the direction is an AEAD.
    pub mac_c2s: Option<Mac>,
    pub mac_s2c: Option<Mac>,
    pub compression_c2s: Compression,
    pub compression_s2c: Compression,
    /// Whether the server guessed (`first_kex_packet_follows`) and its
    /// guess was wrong, so that its next packet must be dropped.
    pub drop_guessed_packet: bool,
}

impl Chosen {
    /// The key material the algorithms take from one key exchange, as
    /// OpenSSH's `kex->dh_need`: the longest of the keys, IVs and MAC
    /// keys of both directions, in bytes.
    pub fn key_material_len(&self) -> usize {
        let direction = |cipher: Cipher, mac: Option<Mac>| {
            cipher
                .key_len()
                .max(cipher.iv_len())
                .max(cipher.block_len())
                .max(mac.map_or(0, Mac::key_len))
        };
        direction(self.cipher_c2s, self.mac_c2s).max(direction(self.cipher_s2c, self.mac_s2c))
    }
}

/// The first name of ours that the server lists (RFC 4253, section 7.1).
fn first_common<T: Copy>(
    what: &str,
    ours: &[T],
    name: impl Fn(T) -> &'static str,
    theirs: NameList<'_>,
) -> TransportResult<T> {
    ours.iter()
        .copied()
        .find(|item| theirs.contains(name(*item)))
        .ok_or_else(|| {
            let mine: Vec<&str> = ours.iter().map(|item| name(*item)).collect();
            no_common_algorithm(format!(
                "no common {what} algorithm: we offer {}, the server offers {}",
                mine.join(","),
                theirs.describe()
            ))
        })
}

/// Chooses the algorithms by RFC 4253, section 7.1: for each list, the
/// first name of ours that the server's list has. The marker names are
/// not in `preferences.kex`, so they can never be chosen (RFC 8308,
/// section 2.2: a negotiated `ext-info-*` is a failure). With an AEAD
/// cipher the MAC lists of that direction are not matched (OpenSSH
/// `PROTOCOL`, 1.6).
pub(crate) fn negotiate(
    preferences: &Preferences,
    server: &ServerKexInit<'_>,
) -> TransportResult<Chosen> {
    // Every method of ours needs a signature-capable host key and every
    // host key algorithm of ours can sign, so the conditions on the host
    // key in the iteration of 7.1 come down to: a common method and a
    // common host key algorithm. No method needs an encryption-capable
    // key.
    let kex = first_common("key exchange", &preferences.kex, Method::name, server.kex)?;
    let host_key = first_common("host key", &preferences.host_key, |n| n, server.host_key)
        .map_err(|e| {
            // The one algorithm we have and do not offer: say how to.
            if server.host_key.contains(SSH_RSA_SHA1)
                && !preferences.host_key.contains(&SSH_RSA_SHA1)
            {
                no_common_algorithm(format!(
                    "{}; the server's ssh-rsa host key signatures (RSA with SHA-1, weak) are \
                     accepted only with the option allow_ssh_rsa_sha1",
                    e.message()
                ))
            } else {
                e
            }
        })?;
    let cipher_c2s = first_common(
        "client-to-server encryption",
        &preferences.ciphers,
        Cipher::name,
        server.cipher_c2s,
    )?;
    let cipher_s2c = first_common(
        "server-to-client encryption",
        &preferences.ciphers,
        Cipher::name,
        server.cipher_s2c,
    )?;
    let mac = |what: &str, cipher: Cipher, theirs: NameList<'_>| {
        if cipher.is_aead() {
            Ok(None)
        } else {
            first_common(what, &preferences.macs, Mac::name, theirs).map(Some)
        }
    };
    let mac_c2s = mac("client-to-server MAC", cipher_c2s, server.mac_c2s)?;
    let mac_s2c = mac("server-to-client MAC", cipher_s2c, server.mac_s2c)?;
    let compression_c2s = first_common(
        "client-to-server compression",
        &preferences.compression,
        Compression::name,
        server.compression_c2s,
    )?;
    let compression_s2c = first_common(
        "server-to-client compression",
        &preferences.compression,
        Compression::name,
        server.compression_s2c,
    )?;
    // RFC 4253, 7: the guess is right only if both sides prefer the same
    // key exchange method and the same host key algorithm (the other
    // algorithms were agreed on, or we would not be here).
    let same_first = |theirs: NameList<'_>, ours: Option<&str>| {
        theirs.first().is_some() && theirs.first() == ours.map(str::as_bytes)
    };
    let guess_right = same_first(server.kex, preferences.kex.first().map(|m| m.name()))
        && same_first(server.host_key, preferences.host_key.first().copied());
    Ok(Chosen {
        kex,
        host_key,
        cipher_c2s,
        cipher_s2c,
        mac_c2s,
        mac_s2c,
        compression_c2s,
        compression_s2c,
        drop_guessed_packet: server.first_kex_packet_follows && !guess_right,
    })
}

/// The extensions of `SSH_MSG_EXT_INFO` (RFC 8308, section 2.3) that we
/// read: `server-sig-algs`. `None` when the message does not have it.
///
/// The count is checked against the bytes that are left before anything
/// is collected (an extension takes at least eight bytes); a truncated
/// message and bytes after the last extension are protocol errors.
/// Unknown names are skipped with their values, whatever the bytes.
pub(crate) fn parse_ext_info(payload: &[u8]) -> TransportResult<Option<Vec<String>>> {
    let short = |_| protocol("SSH_MSG_EXT_INFO ends early");
    let mut r = Reader::new(payload);
    if r.u8().map_err(short)? != msg::EXT_INFO {
        return Err(protocol("not SSH_MSG_EXT_INFO"));
    }
    let count = r.u32().map_err(short)?;
    if u64::from(count) * 8 > r.rest().len() as u64 {
        return Err(protocol(
            "SSH_MSG_EXT_INFO announces more extensions than fit",
        ));
    }
    let mut sig_algs = None;
    for _ in 0..count {
        let name = r.string().map_err(short)?;
        let value = r.string().map_err(short)?;
        if name == b"server-sig-algs" {
            // A name-list. Names that are not text cannot be algorithms
            // of ours and are left out.
            sig_algs = Some(
                value
                    .split(|b| *b == b',')
                    .filter(|n| !n.is_empty())
                    .filter_map(|n| std::str::from_utf8(n).ok())
                    .map(str::to_owned)
                    .collect(),
            );
        }
    }
    if !r.is_empty() {
        return Err(protocol(
            "bytes after the last extension of SSH_MSG_EXT_INFO",
        ));
    }
    Ok(sig_algs)
}

/// `byte SSH_MSG_DISCONNECT, uint32 reason, string description, string
/// language tag` with an empty language tag.
pub(crate) fn build_disconnect(reason: u32, description: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(13 + description.len());
    out.push(msg::DISCONNECT);
    out.extend_from_slice(&reason.to_be_bytes());
    // A description of ours is short; one that is too long for a string
    // is sent empty.
    if put_string(&mut out, description.as_bytes()).is_err() {
        out.extend_from_slice(&[0; 4]);
    }
    out.extend_from_slice(&[0; 4]);
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]

    use super::*;

    fn written(list: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        put_names(&mut out, list.iter().copied());
        out
    }

    fn read(wire: &[u8]) -> Vec<&[u8]> {
        let mut r = Reader::new(wire);
        NameList::parse(r.string().unwrap())
            .unwrap()
            .names()
            .collect()
    }

    // spec: RFC4251:5:29 RFC4251:5:30 RFC4251:5:36 RFC4251:5:37 RFC4251:5:38 RFC4251:5:39
    // RFC 4251, 5: a name-list is a uint32 length and "a comma-separated
    // list of zero or more names", with no terminating NUL; the three
    // examples.
    #[test]
    fn the_name_list_examples_of_the_specification() {
        let cases: [(&[&str], &[u8]); 3] = [
            (&[], &[0, 0, 0, 0]),
            (&["zlib"], &[0, 0, 0, 4, 0x7a, 0x6c, 0x69, 0x62]),
            (
                &["zlib", "none"],
                &[
                    0, 0, 0, 9, 0x7a, 0x6c, 0x69, 0x62, 0x2c, 0x6e, 0x6f, 0x6e, 0x65,
                ],
            ),
        ];
        for (list, wire) in cases {
            assert_eq!(written(list), wire);
            let names: Vec<&[u8]> = list.iter().map(|n| n.as_bytes()).collect();
            assert_eq!(read(wire), names);
        }
        // A NUL is a byte of the name like any other: it matches nothing.
        let list = NameList::parse(b"zlib\0").unwrap();
        assert!(!list.contains("zlib"));
    }

    // spec: RFC4251:5:31 RFC4251:5:32
    // RFC 4251, 5: "A name MUST have a non-zero length, and it MUST NOT
    // contain a comma": a comma always separates, and a list with an empty
    // name is refused.
    #[test]
    fn an_empty_name_is_refused() {
        for bad in [&b","[..], b"zlib,", b",zlib", b"zlib,,none"] {
            assert!(NameList::parse(bad).is_err(), "{bad:?}");
        }
        assert_eq!(NameList::parse(b"a,b").unwrap().names().count(), 2);
    }
}
