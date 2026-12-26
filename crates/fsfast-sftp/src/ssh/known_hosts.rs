//! `known_hosts` files and the host key policy.
//!
//! # Policy (fsspec's `host_key_policy`)
//!
//! The server's host key is looked up in the known-hosts files (by default
//! `~/.ssh/known_hosts`, `~/.ssh/known_hosts2`, `/etc/ssh/ssh_known_hosts`
//! and `/etc/ssh/ssh_known_hosts2`, or what `known_hosts`/ssh_config name)
//! and in the keys this process accepted earlier:
//!
//! * a key listed for the host is accepted in every mode;
//! * a key marked `@revoked` is **rejected in every mode**;
//! * when the host has keys on record (entries without a marker, or a key
//!   this process accepted earlier) and none of them is the key the server
//!   presents, the key is **rejected in every mode**, including `auto_add`:
//!   a changed host key is the classic man-in-the-middle sign. That holds
//!   whatever the type of the presented key: a host recorded with an
//!   Ed25519 key that now presents an ECDSA key is refused like one that
//!   presents another Ed25519 key, and the error names the recorded key
//!   types. This is what paramiko does (`SSHClient.connect` raises
//!   `BadHostKeyException` before it asks the missing-host-key policy).
//!   OpenSSH is more lenient here: it calls a key of a type that is not on
//!   record a new key and asks about it. To accept a new key of a host,
//!   add it to the known-hosts file.
//! * an unknown key (nothing on record for the host) is handled by the
//!   policy: `auto_add` (fsspec's default) accepts it and remembers it for
//!   the rest of the process, so a later connection presenting another key
//!   is rejected; `warning` logs a warning and accepts it without
//!   remembering; `reject` refuses it, even when an `auto_add` filesystem
//!   of the same process accepted it before (only the known-hosts files
//!   vouch for a key under `reject`).
//!
//! Nothing is ever written to a known-hosts file (paramiko's AutoAddPolicy
//! does not save either). Host names are matched case-insensitively; hashed
//! entries (`|1|salt|hash`, HMAC-SHA1) are supported; non-default ports are
//! looked up as `[host]:port`, as OpenSSH does. `@cert-authority` lines are
//! ignored (host certificates are not negotiated).
//!
//! # Reading the files
//!
//! A file that does not exist is skipped. A file that exists and cannot be
//! read (no permission, a directory in its place, an I/O error) **fails the
//! connection**: its pins and revocations are unknown, and going on without
//! them would turn a pinned host into an unknown one. (OpenSSH skips such a
//! file with a debug message; paramiko raises for a file it was given.)
//!
//! One exception (owner's decision, 2026-12-22): a **default** file, one
//! that nobody named ([`default_files`]), that cannot even be **reached**
//! is skipped with a warning that names the file and the error, as if it
//! did not exist. "Cannot be reached" means that the system refuses to
//! say whether the file exists:
//!
//! * a component of its path is not a directory (the home directory is a
//!   file, as `HOME=/dev/null` in a container): `ENOTDIR` on Linux and
//!   macOS, [`std::io::ErrorKind::NotADirectory`]. On Windows the same
//!   path gives `ERROR_PATH_NOT_FOUND`, which is "not found" and was
//!   skipped before this rule, or `ERROR_DIRECTORY`, which is this case;
//! * a directory above it may not be searched (`~/.ssh` of another user
//!   or of mode 000, a sandbox that hides the home directory): `EACCES`
//!   or `EPERM` on Linux and macOS, `ERROR_ACCESS_DENIED` on Windows,
//!   [`std::io::ErrorKind::PermissionDenied`], **and** asking for the
//!   file's own entry (`lstat`, without following a link) is refused the
//!   same way. If that question is answered, the file exists and the
//!   refusal was about reading it: that stays fatal.
//!
//! Such a file can hold no pin that this user could have put there or
//! could read with `ssh`, and a process that runs with such a home
//! directory (a service account, a sandbox) could otherwise not connect
//! at all without `known_hosts=False`. Everything else stays as it was:
//! a file that the user **named** (the `known_hosts` option,
//! `UserKnownHostsFile` and `GlobalKnownHostsFile` of ssh_config) fails
//! the connection whenever it is there, or may be there, and cannot be
//! read; and so does a default file that exists and cannot be read
//! (`EACCES` on the file itself, a directory in its place, an I/O error).
//! The warning is logged once per file in a process and at debug level
//! after that (the files are read again for every connection).
//!
//! A file is read as bytes, line by line. Comments and the text behind the
//! key may hold any bytes; a line that cannot be parsed (a marker, host
//! list or key type that is not UTF-8, a key that does not decode, an
//! unknown marker) is skipped with a warning that names the file and the
//! line, and costs nothing but itself, as in OpenSSH (`hostfile.c` skips
//! the line with a debug message) and paramiko (`HostKeys.load` skips it).
//! A well-formed line whose key is of a type that is not implemented
//! (`ssh-dss`, the `sk-` and certificate types) is skipped too: such a key
//! can never be the one a connection negotiates. But the line pins
//! nothing here and, with `@revoked`, revokes nothing, which whoever wrote
//! it does not expect: it is warned about, **once** per file, line and key
//! type in a process (the files are read again for every connection), and
//! mentioned at debug level after that. The process remembers at most
//! 4096 such lines; beyond that it says so once and logs the rest at
//! debug level.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use fsfast_ssh::keys::{KeyAlgorithm as Algorithm, PublicKey};
use fsfast_text::base64::STANDARD as B64;
use hmac::{Hmac, KeyInit, Mac};
use parking_lot::Mutex;
use sha1::Sha1;

use fsfast_core::{Detail, Error, ErrorKind};

/// fsspec's `host_key_policy` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HostKeyPolicy {
    /// Accept and remember unknown keys (paramiko `AutoAddPolicy`).
    #[default]
    AutoAdd,
    /// Log a warning and accept unknown keys (paramiko `WarningPolicy`).
    Warning,
    /// Refuse unknown keys (paramiko `RejectPolicy`).
    Reject,
}

impl HostKeyPolicy {
    /// Parse fsspec's names (`"auto_add"`, `"warning"`, `"reject"`) and the
    /// paramiko class names the Python layer may pass through.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto_add" | "AutoAddPolicy" => Some(HostKeyPolicy::AutoAdd),
            "warning" | "WarningPolicy" => Some(HostKeyPolicy::Warning),
            "reject" | "RejectPolicy" => Some(HostKeyPolicy::Reject),
            _ => None,
        }
    }

    /// The fsspec name.
    pub fn as_str(self) -> &'static str {
        match self {
            HostKeyPolicy::AutoAdd => "auto_add",
            HostKeyPolicy::Warning => "warning",
            HostKeyPolicy::Reject => "reject",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Marker {
    None,
    CertAuthority,
    Revoked,
}

#[derive(Debug, Clone)]
enum HostPattern {
    Hashed { salt: Vec<u8>, hash: Vec<u8> },
    Plain { pattern: String, negated: bool },
}

#[derive(Debug, Clone)]
struct Entry {
    marker: Marker,
    hosts: Vec<HostPattern>,
    key: PublicKey,
    source: String,
}

/// Parsed known-hosts entries from one or more files.
#[derive(Debug, Clone, Default)]
pub struct KnownHosts {
    entries: Vec<Entry>,
}

/// A known-hosts file to load, and who chose it: the two are read under
/// different rules when they cannot be reached (see the
/// [module documentation](self), "Reading the files").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownHostsFile {
    /// The file.
    pub path: PathBuf,
    /// Whether it is a default location that nobody named
    /// ([`default_files`]), and not a file of the `known_hosts` option or
    /// of ssh_config's `UserKnownHostsFile`/`GlobalKnownHostsFile`.
    pub is_default: bool,
}

impl KnownHostsFile {
    /// A file the user named.
    pub fn named(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            is_default: false,
        }
    }

    /// A default location.
    pub fn default_location(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            is_default: true,
        }
    }
}

/// Whether `error`, which reading `path` gave, means that the file cannot
/// even be reached, so that nothing is known about whether it exists.
///
/// `ENOTDIR` says so by itself. `EACCES`/`EPERM` (on Windows
/// `ERROR_ACCESS_DENIED`) is what both an unreadable file and an
/// unsearchable directory above it give, so the file's own entry is asked
/// for, without following a link: an answer means that every directory
/// above could be searched and the entry is there (a file without read
/// permission; on Windows also a directory in the file's place), which is
/// not this case. Only the same refusal again, or "not a directory", is.
/// The error kinds are std's mapping of the system's codes
/// (`std::io::ErrorKind`), not numbers of one system.
fn cannot_be_reached(path: &Path, error: &std::io::Error) -> bool {
    use std::io::ErrorKind as Kind;
    match error.kind() {
        Kind::NotADirectory => true,
        Kind::PermissionDenied => match std::fs::symlink_metadata(path) {
            Ok(_) => false,
            Err(e) => matches!(e.kind(), Kind::PermissionDenied | Kind::NotADirectory),
        },
        _ => false,
    }
}

/// How many default files the process remembers to have warned about
/// ([`UNREACHABLE_WARNED`]): there are four per home directory.
const MAX_UNREACHABLE_WARNINGS: usize = 64;

/// The default files that could not be reached and were warned about:
/// the files are read again for every connection, and a pool opens
/// several.
static UNREACHABLE_WARNED: LazyLock<Mutex<Vec<PathBuf>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// Says that the default file `path` is left out because of `error`: a
/// warning the first time in a process, a debug message after that (and
/// beyond [`MAX_UNREACHABLE_WARNINGS`] files, which no real process has,
/// a warning every time rather than none).
fn note_unreachable_default(path: &Path, error: &std::io::Error) {
    let first = {
        let mut warned = UNREACHABLE_WARNED.lock();
        if warned.iter().any(|p| p == path) {
            false
        } else {
            if warned.len() < MAX_UNREACHABLE_WARNINGS {
                warned.push(path.to_path_buf());
            }
            true
        }
    };
    if first {
        tracing::warn!(
            "the default known_hosts file {} cannot be reached: {error}; continuing without \
             it (host keys are checked against the other known_hosts files only)",
            path.display()
        );
    } else {
        tracing::debug!(
            "the default known_hosts file {} cannot be reached: {error}; continuing without it",
            path.display()
        );
    }
}

/// Outcome of looking a key up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyMatch {
    /// The key is listed for the host.
    Known,
    /// The host has keys on record and none of them is this key (`source`
    /// names the file and line of the first of them).
    Mismatch {
        /// `file:line` of the first entry for the host.
        source: String,
        /// The key types on record for the host.
        recorded: Vec<&'static str>,
    },
    /// The key is marked `@revoked`.
    Revoked {
        /// `file:line` of the revocation.
        source: String,
    },
    /// Nothing is on record for this host.
    Unknown,
}

/// The name OpenSSH looks up: `host`, or `[host]:port` for other ports.
pub fn lookup_name(host: &str, port: u16) -> String {
    let h = host.to_ascii_lowercase();
    if port == 22 {
        h
    } else {
        format!("[{h}]:{port}")
    }
}

/// The key types of `keys`, each once, in order.
fn key_types<'a>(keys: impl Iterator<Item = &'a PublicKey>) -> Vec<&'static str> {
    let mut types = Vec::new();
    for key in keys {
        let name = key.algorithm().name();
        if !types.contains(&name) {
            types.push(name);
        }
    }
    types
}

fn same_key(a: &PublicKey, b: &PublicKey) -> bool {
    a.blob() == b.blob()
}

impl KnownHosts {
    /// Load `paths`, as files the user named, in order: see
    /// [`Self::load_files`].
    pub fn load(paths: &[PathBuf]) -> fsfast_core::Result<Self> {
        let files: Vec<KnownHostsFile> = paths.iter().map(KnownHostsFile::named).collect();
        Self::load_files(&files)
    }

    /// Load `files` in order. A file that does not exist is skipped; a
    /// file that exists and cannot be read is an error that names it; a
    /// default file that cannot even be reached is skipped with a warning
    /// (see the [module documentation](self), "Reading the files"). Lines
    /// that cannot be parsed are skipped with a warning.
    pub fn load_files(files: &[KnownHostsFile]) -> fsfast_core::Result<Self> {
        let mut kh = KnownHosts::default();
        for file in files {
            let p = &file.path;
            match std::fs::read(p) {
                Ok(bytes) => kh.add_bytes(&bytes, &p.display().to_string()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) if file.is_default && cannot_be_reached(p, &e) => {
                    note_unreachable_default(p, &e);
                }
                Err(e) => {
                    let message = format!(
                        "cannot read the known_hosts file {}: {e} (host keys cannot be \
                         checked without it; fix the file or leave it out of 'known_hosts')",
                        p.display()
                    );
                    return Err(Error::new(Error::from(e).kind(), message)
                        .with_detail(Detail::Code("KnownHostsUnreadable".to_owned()))
                        .with_retryable(false));
                }
            }
        }
        Ok(kh)
    }

    /// Parse known-hosts text; `source` labels entries in messages.
    pub fn parse(text: &str, source: &str) -> Self {
        let mut kh = KnownHosts::default();
        kh.add_bytes(text.as_bytes(), source);
        kh
    }

    /// Adds the lines of one file. The file is bytes, not text: only the
    /// fields that are used have to be UTF-8, so a comment in another
    /// encoding costs nothing and a bad line costs only itself.
    fn add_bytes(&mut self, bytes: &[u8], source: &str) {
        for (n, line) in bytes.split(|b| *b == b'\n').enumerate() {
            let place = format!("{source}:{}", n + 1);
            match parse_line(line, &place) {
                Ok(Some(e)) => self.entries.push(e),
                Ok(None) => {}
                Err(Skip::Unsupported { revoked, key_type }) => {
                    let what = if revoked { "@revoked line" } else { "line" };
                    // The type is the file's text: no control characters
                    // in the log.
                    let shown = key_type.escape_debug();
                    let noted = WARNED_UNSUPPORTED.lock().note(source, n + 1, &key_type);
                    match noted {
                        Warned::First => tracing::warn!(
                            "{place}: skipping known_hosts {what}: key type {shown} is not \
                             supported (the line has no effect; this is said once)"
                        ),
                        Warned::Full { first: true } => tracing::warn!(
                            "{place}: skipping known_hosts {what}: key type {shown} is not \
                             supported (more than {MAX_UNSUPPORTED_WARNINGS} such lines were \
                             reported; further ones are logged at debug level)"
                        ),
                        Warned::Before | Warned::Full { first: false } => tracing::debug!(
                            "{place}: skipping known_hosts {what}: key type {shown} is not \
                             supported"
                        ),
                    }
                }
                Err(Skip::Bad { revoked, why }) => {
                    // A lost revocation is a key trusted again: say which.
                    let what = if revoked { "@revoked line" } else { "line" };
                    tracing::warn!("{place}: skipping known_hosts {what}: {why}");
                }
            }
        }
    }

    /// Number of usable entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no entries were loaded.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn entries_for<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Entry> + 'a {
        self.entries
            .iter()
            .filter(move |e| host_matches(&e.hosts, name))
    }

    /// Look up `key` presented by `host`:`port`.
    pub fn check(&self, host: &str, port: u16, key: &PublicKey) -> HostKeyMatch {
        let name = lookup_name(host, port);
        // The unmarked entries of the host: what is on record for it.
        let mut recorded: Vec<&Entry> = Vec::new();
        let mut known = false;
        for e in self.entries_for(&name) {
            match e.marker {
                Marker::Revoked if same_key(&e.key, key) => {
                    return HostKeyMatch::Revoked {
                        source: e.source.clone(),
                    };
                }
                Marker::None if same_key(&e.key, key) => known = true,
                Marker::None => recorded.push(e),
                _ => {}
            }
        }
        if known {
            return HostKeyMatch::Known;
        }
        match recorded.first() {
            // Keys are on record and this is none of them, whatever its
            // type: a host does not get a second key by presenting one.
            Some(first) => HostKeyMatch::Mismatch {
                source: first.source.clone(),
                recorded: key_types(recorded.iter().map(|e| &e.key)),
            },
            None => HostKeyMatch::Unknown,
        }
    }

    /// Key algorithms recorded for the host, in file order (used to prefer
    /// them during key exchange, as OpenSSH does).
    pub fn algorithms_for(&self, host: &str, port: u16) -> Vec<Algorithm> {
        let name = lookup_name(host, port);
        let mut out: Vec<Algorithm> = Vec::new();
        for e in self.entries_for(&name) {
            if e.marker == Marker::None {
                let a = e.key.algorithm();
                if !out.contains(&a) {
                    out.push(a);
                }
            }
        }
        out
    }
}

fn host_matches(pats: &[HostPattern], name: &str) -> bool {
    let mut positive = false;
    for p in pats {
        match p {
            HostPattern::Hashed { salt, hash } => {
                let Ok(mut mac) = Hmac::<Sha1>::new_from_slice(salt) else {
                    continue;
                };
                mac.update(name.as_bytes());
                // Constant time is not needed (the hash is not secret), but
                // `verify_slice` is the clean API for the comparison.
                if mac.verify_slice(hash).is_ok() {
                    positive = true;
                }
            }
            HostPattern::Plain { pattern, negated } => {
                if super::config::wildcard_match(pattern, name, true) {
                    if *negated {
                        return false;
                    }
                    positive = true;
                }
            }
        }
    }
    positive
}

/// Why a line gives no entry.
enum Skip {
    /// A well-formed line with a key of a type that is not implemented;
    /// `revoked` when it starts with the `@revoked` marker.
    Unsupported { revoked: bool, key_type: String },
    /// A line that cannot be parsed; `revoked` when it starts with the
    /// `@revoked` marker.
    Bad { revoked: bool, why: String },
}

/// The first string of a public key blob: the key's type.
fn blob_key_type(blob: &[u8]) -> Option<&str> {
    let (len, rest) = blob.split_first_chunk::<4>()?;
    let name = rest.get(..u32::from_be_bytes(*len) as usize)?;
    std::str::from_utf8(name).ok()
}

fn parse_line(line: &[u8], source: &str) -> Result<Option<Entry>, Skip> {
    let line = line.trim_ascii();
    if line.is_empty() || line.starts_with(b"#") {
        return Ok(None);
    }
    let mut fields = line
        .split(u8::is_ascii_whitespace)
        .filter(|field| !field.is_empty());
    // The fields that are used must be text; what follows the key (the
    // comment) is never looked at.
    let mut revoked = false;
    let mut next = |what: &str, revoked: bool| -> Result<&str, Skip> {
        let field = fields.next().ok_or_else(|| Skip::Bad {
            revoked,
            why: format!("missing {what}"),
        })?;
        std::str::from_utf8(field).map_err(|_| Skip::Bad {
            revoked,
            why: format!("the {what} is not UTF-8"),
        })
    };
    let mut first = next("host patterns", revoked)?;
    let marker = match first {
        "@revoked" => Marker::Revoked,
        "@cert-authority" => Marker::CertAuthority,
        m if m.starts_with('@') => {
            return Err(Skip::Bad {
                revoked,
                why: format!("unknown marker {m}"),
            });
        }
        _ => Marker::None,
    };
    revoked = marker == Marker::Revoked;
    let bad = |why: String| Skip::Bad { revoked, why };
    if marker != Marker::None {
        first = next("host patterns", revoked)?;
    }
    let keytype = next("key type", revoked)?;
    let blob = next("key", revoked)?;
    let blob = B64.decode(blob).map_err(|e| bad(format!("bad key: {e}")))?;
    let key = match PublicKey::from_blob(&blob) {
        Ok(key) => key,
        Err(e) => {
            // The line says what the key says, and it is a type that is
            // not implemented: nothing is wrong with the line.
            if e.kind() == fsfast_ssh::ErrorKind::Unsupported
                && blob_key_type(&blob) == Some(keytype)
            {
                return Err(Skip::Unsupported {
                    revoked,
                    key_type: keytype.to_owned(),
                });
            }
            return Err(bad(format!("bad key: {e}")));
        }
    };
    if key.algorithm().name() != keytype {
        return Err(bad(format!(
            "key type {keytype} does not match the key ({})",
            key.algorithm().name()
        )));
    }
    let mut hosts = Vec::new();
    for p in first.split(',').filter(|p| !p.is_empty()) {
        if let Some(h) = p.strip_prefix("|1|") {
            let (salt, hash) = h
                .split_once('|')
                .ok_or_else(|| bad("malformed hashed host".to_owned()))?;
            hosts.push(HostPattern::Hashed {
                salt: B64
                    .decode(salt)
                    .map_err(|e| bad(format!("bad salt: {e}")))?,
                hash: B64
                    .decode(hash)
                    .map_err(|e| bad(format!("bad hash: {e}")))?,
            });
        } else if let Some(n) = p.strip_prefix('!') {
            hosts.push(HostPattern::Plain {
                pattern: n.to_owned(),
                negated: true,
            });
        } else {
            hosts.push(HostPattern::Plain {
                pattern: p.to_owned(),
                negated: false,
            });
        }
    }
    Ok(Some(Entry {
        marker,
        hosts,
        key,
        source: source.to_owned(),
    }))
}

/// How many (file, line, key type) the process remembers to have warned
/// about ([`WarnedOnce`]). Known-hosts files are a few hundred lines and
/// such lines are rare in them; the limit is for a file that is made of
/// them, or that changes all the time.
const MAX_UNSUPPORTED_WARNINGS: usize = 4096;

/// The bytes kept of a key type in that memory. The names in use are at
/// most 50 bytes (`sk-ecdsa-sha2-nistp256-cert-v01@openssh.com`); a field
/// of a file can be as long as the file.
const MAX_WARNED_KEY_TYPE_LEN: usize = 64;

/// What [`WarnedOnce::note`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Warned {
    /// Not seen before, and recorded: warn.
    First,
    /// Seen before: say it quietly.
    Before,
    /// Not seen before and not recorded, because the memory is full.
    /// `first`: this is the first time that happens.
    Full { first: bool },
}

/// The lines with a key type that is not implemented that this process
/// has warned about, so that each is warned about once although the files
/// are read for every connection. At most [`MAX_UNSUPPORTED_WARNINGS`]
/// entries of a file name, a line number and at most
/// [`MAX_WARNED_KEY_TYPE_LEN`] bytes.
struct WarnedOnce {
    seen: std::collections::BTreeSet<(String, usize, String)>,
    full_reported: bool,
}

impl WarnedOnce {
    const fn new() -> Self {
        Self {
            seen: std::collections::BTreeSet::new(),
            full_reported: false,
        }
    }

    fn note(&mut self, source: &str, line: usize, key_type: &str) -> Warned {
        // The front of the type, cut at a character boundary.
        let mut end = key_type.len().min(MAX_WARNED_KEY_TYPE_LEN);
        while !key_type.is_char_boundary(end) {
            end -= 1;
        }
        let key_type = key_type.get(..end).unwrap_or_default();
        let entry = (source.to_owned(), line, key_type.to_owned());
        if self.seen.contains(&entry) {
            return Warned::Before;
        }
        if self.seen.len() >= MAX_UNSUPPORTED_WARNINGS {
            let first = !std::mem::replace(&mut self.full_reported, true);
            return Warned::Full { first };
        }
        self.seen.insert(entry);
        Warned::First
    }
}

static WARNED_UNSUPPORTED: Mutex<WarnedOnce> = Mutex::new(WarnedOnce::new());

/// Keys accepted by `auto_add` in this process, per `(lookup name)`.
static LEARNED: LazyLock<Mutex<HashMap<String, Vec<PublicKey>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Applies the policy to a presented key.
#[derive(Debug, Clone)]
pub struct HostKeyVerifier {
    policy: HostKeyPolicy,
    known: KnownHosts,
    host: String,
    port: u16,
    /// See [`Self::with_ssh_rsa_sha1_off`].
    ssh_rsa_sha1_off: bool,
}

impl HostKeyVerifier {
    /// A verifier for `host` (the name to look up: `HostKeyAlias` or the
    /// connection host) on `port`.
    pub fn new(policy: HostKeyPolicy, known: KnownHosts, host: &str, port: u16) -> Self {
        HostKeyVerifier {
            policy,
            known,
            host: host.to_owned(),
            port,
            ssh_rsa_sha1_off: false,
        }
    }

    /// Tells the verifier that the connection offers the `rsa-sha2-256`
    /// and `rsa-sha2-512` host key algorithms but not `ssh-rsa` (RSA
    /// with SHA-1), because `allow_ssh_rsa_sha1` is off. A mismatch
    /// against a recorded RSA key then says what that can mean: see
    /// [`Self::ssh_rsa_hint`]. Without this call no such thing is said.
    pub fn with_ssh_rsa_sha1_off(mut self, off: bool) -> Self {
        self.ssh_rsa_sha1_off = off;
        self
    }

    /// What to add to a mismatch when the host has an RSA key on record
    /// and presented a key of a type that is not on record at all.
    ///
    /// The recorded types are offered first, so `rsa-sha2-512` and
    /// `rsa-sha2-256` led our list, and a server that has an RSA host
    /// key and can sign with it under either name would have been
    /// negotiated to present it. It presented another key, so one of two
    /// things is true: it has no RSA host key (any more), or it can
    /// prove its RSA key only as `ssh-rsa`, with SHA-1 (OpenSSH before
    /// 7.2, some appliances), which we did not offer. The second is not
    /// an attack, and only the option lets us find out; the message says
    /// both, and the key is refused either way.
    ///
    /// Nothing is added when the presented key is itself RSA or of a
    /// type that is on record: then a recorded key of that type was
    /// there to be matched and is not the one presented, which SHA-1
    /// does not explain.
    fn ssh_rsa_hint(&self, key: &PublicKey, recorded: &[&'static str]) -> &'static str {
        let rsa = Algorithm::Rsa.name();
        let presented = key.algorithm().name();
        if self.ssh_rsa_sha1_off && recorded.contains(&rsa) && !recorded.contains(&presented) {
            ". An RSA key is recorded for this host, and the server did not present one \
             although RSA with SHA-2 (rsa-sha2-512, rsa-sha2-256) was offered first: either it has no RSA \
             host key any more, or it can sign with it only as ssh-rsa (RSA with SHA-1, e.g. \
             OpenSSH before 7.2), which is not offered because allow_ssh_rsa_sha1 is off. If \
             it is such a server, allow_ssh_rsa_sha1=true lets it present the recorded key"
        } else {
            ""
        }
    }

    /// Algorithms to prefer during key exchange.
    pub fn preferred_algorithms(&self) -> Vec<Algorithm> {
        let mut v = self.known.algorithms_for(&self.host, self.port);
        let name = lookup_name(&self.host, self.port);
        if let Some(keys) = LEARNED.lock().get(&name) {
            for k in keys {
                let a = k.algorithm();
                if !v.contains(&a) {
                    v.push(a);
                }
            }
        }
        v
    }

    /// Accept or reject `key`.
    pub fn verify(&self, key: &PublicKey) -> fsfast_core::Result<()> {
        let name = lookup_name(&self.host, self.port);
        let fp = key.fingerprint();
        let reject = |code: &str, msg: String| {
            Err(Error::new(ErrorKind::ConnectionFailed, msg)
                .with_detail(Detail::Code(code.to_owned()))
                .with_retryable(false))
        };
        match self.known.check(&self.host, self.port, key) {
            HostKeyMatch::Known => return Ok(()),
            HostKeyMatch::Revoked { source } => {
                return reject(
                    "HostKeyRevoked",
                    format!(
                        "host key {fp} ({}) of {name} is marked @revoked in {source}",
                        key.algorithm().name()
                    ),
                );
            }
            HostKeyMatch::Mismatch { source, recorded } => {
                return reject(
                    "HostKeyMismatch",
                    format!(
                        "host key verification failed: {name} presented {} key {fp}, which \
                         is none of the keys recorded for it ({}; first at {source}) \
                         (possible man-in-the-middle attack){}",
                        key.algorithm().name(),
                        recorded.join(", "),
                        self.ssh_rsa_hint(key, &recorded)
                    ),
                );
            }
            HostKeyMatch::Unknown => {}
        }
        let mut learned = LEARNED.lock();
        if let Some(keys) = learned.get(&name) {
            // A key learned by `auto_add` was never verified, so it does not
            // make the key "known" for `reject` (which, like a fresh
            // paramiko client with RejectPolicy, only trusts the known-hosts
            // files); it still pins the host against a different key.
            if keys.iter().any(|k| same_key(k, key)) {
                if self.policy != HostKeyPolicy::Reject {
                    return Ok(());
                }
            } else if !keys.is_empty() {
                // Whatever the type of the new key: see `KnownHosts::check`.
                return reject(
                    "HostKeyMismatch",
                    format!(
                        "host key verification failed: {name} presented {} key {fp}, which \
                         differs from the key accepted earlier in this process ({}) \
                         (possible man-in-the-middle attack)",
                        key.algorithm().name(),
                        key_types(keys.iter()).join(", ")
                    ),
                );
            }
        }
        match self.policy {
            HostKeyPolicy::AutoAdd => {
                tracing::info!(
                    "accepting unknown {} host key {fp} for {name} (host_key_policy=auto_add)",
                    key.algorithm().name()
                );
                learned.entry(name).or_default().push(key.clone());
                Ok(())
            }
            HostKeyPolicy::Warning => {
                tracing::warn!(
                    "unknown {} host key {fp} for {name} (host_key_policy=warning)",
                    key.algorithm().name()
                );
                Ok(())
            }
            HostKeyPolicy::Reject => reject(
                "HostKeyUnknown",
                format!(
                    "{name} is not in known_hosts and host_key_policy is 'reject' \
                     (server {} key {fp})",
                    key.algorithm().name()
                ),
            ),
        }
    }
}

/// Default known-hosts files: the user's, then the system's.
pub fn default_files(home: Option<&Path>) -> Vec<PathBuf> {
    let mut files = default_user_files(home);
    files.extend(default_global_files());
    files
}

/// The user's default files (`UserKnownHostsFile`); none without a home
/// directory.
pub(super) fn default_user_files(home: Option<&Path>) -> Vec<PathBuf> {
    home.map_or_else(Vec::new, |h| {
        vec![h.join(".ssh/known_hosts"), h.join(".ssh/known_hosts2")]
    })
}

/// The system's default files (`GlobalKnownHostsFile`).
pub(super) fn default_global_files() -> Vec<PathBuf> {
    vec![
        PathBuf::from("/etc/ssh/ssh_known_hosts"),
        PathBuf::from("/etc/ssh/ssh_known_hosts2"),
    ]
}

/// Forget every key accepted by `auto_add` (for tests).
#[doc(hidden)]
pub fn forget_learned_keys() {
    LEARNED.lock().clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    // Two ed25519 keys and an ecdsa key (public halves only).
    const K1: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIE3s/G1nMC66ima9H+Z6Sv0pAYq0tUewS/52TAp/oZ+n";
    const K2: &str = "AAAAC3NzaC1lZDI1NTE5AAAAILRE8DSyFxEgdZMM4miMVjqM5YgT1bwkzz5XRrp95Nyg";
    const EC: &str = "AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBFKcB7s+J+rjvBRb2Mld/UCy1ftO9/9jAZYod3XRAoYsQfCvu0xWBC+W5jfOwpfzFDKaZJCcRQuyhoMqftIA7oY=";

    /// An RSA key as a `.pub` line, and the blob of a key of a type that is
    /// not implemented (`ssh-dss`; the numbers are made up).
    const RSA_LINE: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQDTzs6Cz805olKj0wpnLYADGq0qePv3CRs9WPEqN2hksl3zzYEy+BZu4bT2H601SWZ277ifOzPHoHRa/uPCWPqGIdAMKCosE7vJ/K3e04GKtwTFUfRrpuqQ1z8kM1oqrQy3ViCgJ8X57jI+yZBW3n6+XHeBO6o5wZ51i6JIuIcYBYw8SyyDIjL0Zy0C+3dtqtDFMlXSEje41vjOKLLpVpxR51OoZKoMC0HVPBXSJ4j9Z/W1C/4fsntGQ8k7i0no/CEtouki32aCDsochxuIS28+X2OlGzpOCEPWTBU35dp0Wg9yfPB+VooiD65aB+z9fq9GFy3hSjfL8oDn8/jPA1Wt";
    const DSS: &str = "AAAAB3NzaC1kc3MAAAARAI8REREREREREREREREREREAAAAJAJ8iIiIiIiIiAAAAEDMzMzMzMzMzMzMzMzMzMzMAAAAQRERERERERERERERERERERA==";

    fn key(b: &str) -> PublicKey {
        PublicKey::from_blob(&B64.decode(b).unwrap()).unwrap()
    }

    /// Another RSA key than the one of `RSA_LINE` (public half).
    const RSA2: &str = "AAAAB3NzaC1yc2EAAAADAQABAAABAQC9d8ECT4HjJ1eI6QRP4lKIicYMeHtjtXO8f1yExye6fIx7P8xdEUgD5KDkV8rz0xboMDJDMQGiSU38GJGizrYuW9z/LCPOvlvVYzotDwvuK4eNTzzyJq8z/swilrtLFrEIaIXGqM9viJrOLFQoCqfokoWEvQe7fj9PjNtR6QHffd5bmjwMgaf/SB6QpeEo2nISURMwZJvN25LSsewpkYoftyG+r3PZRIxJuwRoLJoPLY7W5E41Qlss0b1H7BZYzIQ4KzFtyuFSymi7WTRKQbLYR4euKNx9axSjNsCMHmy3uyZICdMTwvBlkPdNbQxhNci/V095z6d3oAcYBOFyHRbR";

    // spec: none
    // Code review 2026-12-22, item M. With `allow_ssh_rsa_sha1` off, a
    // server that can prove its RSA host key only with SHA-1 (`ssh-rsa`;
    // OpenSSH before 7.2) presents another of its keys, and a host that
    // has only the RSA key on record is refused as a mismatch that looks
    // like an attack. It is still a mismatch and still refused; the
    // message now names the other explanation and the option. Not when
    // SHA-1 cannot be the explanation: a key of a recorded type, or an
    // RSA key, that is not the recorded one.
    #[test]
    fn a_mismatch_against_a_recorded_rsa_key_names_the_sha1_option_when_it_can_explain_it() {
        let rsa_blob = RSA_LINE.split(' ').nth(1).unwrap();
        let only_rsa = KnownHosts::parse(&format!("old.test {RSA_LINE}\n"), "kh");
        let verifier = |kh: &KnownHosts, off: bool| {
            HostKeyVerifier::new(HostKeyPolicy::Reject, kh.clone(), "old.test", 22)
                .with_ssh_rsa_sha1_off(off)
        };
        // The case: RSA on record, another type presented, the option off.
        for policy in POLICIES {
            let v = HostKeyVerifier::new(policy, only_rsa.clone(), "old.test", 22)
                .with_ssh_rsa_sha1_off(true);
            let e = v.verify(&key(K1)).unwrap_err();
            assert_eq!(code(&e).as_deref(), Some("HostKeyMismatch"), "{e}");
            assert_eq!(e.kind(), ErrorKind::ConnectionFailed);
            assert!(!e.is_retryable());
            let text = e.to_string();
            assert!(text.contains("man-in-the-middle"), "{text}");
            assert!(text.contains("allow_ssh_rsa_sha1"), "{text}");
            assert!(text.contains("SHA-1"), "{text}");
        }
        // The recorded key itself is accepted as before.
        verifier(&only_rsa, true).verify(&key(rsa_blob)).unwrap();

        let silent = |e: Error| {
            assert_eq!(code(&e).as_deref(), Some("HostKeyMismatch"), "{e}");
            let text = e.to_string();
            assert!(!text.contains("allow_ssh_rsa_sha1"), "{text}");
            assert!(!text.contains("SHA-1"), "{text}");
        };
        // `ssh-rsa` is offered (the option is on), or nothing is known
        // about what is offered: SHA-1 is not what kept the key away.
        silent(verifier(&only_rsa, false).verify(&key(K1)).unwrap_err());
        silent(
            HostKeyVerifier::new(HostKeyPolicy::Reject, only_rsa.clone(), "old.test", 22)
                .verify(&key(K1))
                .unwrap_err(),
        );
        // Another RSA key: the server did present an RSA key.
        silent(verifier(&only_rsa, true).verify(&key(RSA2)).unwrap_err());
        // A key of a type that is on record too, and is not that key.
        let both = KnownHosts::parse(
            &format!("old.test {RSA_LINE}\nold.test ssh-ed25519 {K1}\n"),
            "kh",
        );
        silent(verifier(&both, true).verify(&key(K2)).unwrap_err());
        // No RSA key on record.
        let ed = KnownHosts::parse(&format!("old.test ssh-ed25519 {K1}\n"), "kh");
        silent(verifier(&ed, true).verify(&key(EC)).unwrap_err());
    }

    fn hashed(name: &str, salt: &[u8]) -> String {
        let mut mac = Hmac::<Sha1>::new_from_slice(salt).unwrap();
        mac.update(name.as_bytes());
        format!(
            "|1|{}|{}",
            B64.encode(salt),
            B64.encode(mac.finalize().into_bytes())
        )
    }

    // spec: RFC4251:4.1:2 RFC4251:4.1:3 RFC4253:7.1:29
    // RFC 4251, 4.1: "Hosts MAY have multiple host keys using multiple
    // different algorithms. Multiple hosts MAY share the same host key."
    #[test]
    fn a_host_may_have_several_keys_and_hosts_may_share_one() {
        let kh = KnownHosts::parse(
            &format!(
                "a.test ssh-ed25519 {K1}\na.test ecdsa-sha2-nistp256 {EC}\nb.test,c.test ssh-ed25519 {K1}\nd.test ssh-ed25519 {K1}\n"
            ),
            "kh",
        );
        assert_eq!(kh.check("a.test", 22, &key(K1)), HostKeyMatch::Known);
        assert_eq!(kh.check("a.test", 22, &key(EC)), HostKeyMatch::Known);
        assert_eq!(kh.algorithms_for("a.test", 22).len(), 2);
        for host in ["b.test", "c.test", "d.test"] {
            assert_eq!(kh.check(host, 22, &key(K1)), HostKeyMatch::Known, "{host}");
        }
    }

    // spec: RFC4251:4.1:5 RFC4251:4.1:6
    // RFC 4251, 4.1: "The client has a local database that associates each host
    // name (as typed by the user) with the corresponding public host key."
    #[test]
    fn plain_and_hashed_entries_with_ports() {
        let text = format!(
            "# c\nexample.com,10.0.0.1 ssh-ed25519 {K1}\n{} ssh-ed25519 {K1} comment here\n\
             [Alt.Example]:2222 ssh-ed25519 {K2}\n",
            hashed("[127.0.0.1]:2222", b"0123456789abcdefghij")
        );
        let kh = KnownHosts::parse(&text, "kh");
        assert_eq!(kh.len(), 3);
        assert_eq!(kh.check("EXAMPLE.com", 22, &key(K1)), HostKeyMatch::Known);
        assert_eq!(kh.check("10.0.0.1", 22, &key(K1)), HostKeyMatch::Known);
        // Port 2222 entries do not match port 22 and vice versa.
        assert_eq!(
            kh.check("example.com", 2222, &key(K1)),
            HostKeyMatch::Unknown
        );
        assert_eq!(kh.check("127.0.0.1", 2222, &key(K1)), HostKeyMatch::Known);
        assert_eq!(kh.check("127.0.0.1", 22, &key(K1)), HostKeyMatch::Unknown);
        assert_eq!(kh.check("alt.example", 2222, &key(K2)), HostKeyMatch::Known);
        assert_eq!(
            kh.check("127.0.0.1", 2222, &key(K2)),
            HostKeyMatch::Mismatch {
                source: "kh:3".into(),
                recorded: vec!["ssh-ed25519"],
            }
        );
        // A key of another type than the recorded one is a mismatch too.
        assert_eq!(
            kh.check("example.com", 22, &key(EC)),
            HostKeyMatch::Mismatch {
                source: "kh:2".into(),
                recorded: vec!["ssh-ed25519"],
            }
        );
        assert_eq!(
            kh.algorithms_for("127.0.0.1", 2222),
            vec![Algorithm::Ed25519]
        );
    }

    // spec: OPENSSH-PROTOCOL:5.1:1
    // OpenSSH PROTOCOL, 5.1: algorithm name, then the base64 blob; a line whose
    // name is not the one in the blob is no entry (the ssh-rsa line here).
    #[test]
    fn wildcards_negation_markers_and_garbage() {
        let text = format!(
            "*.corp,!evil.corp ssh-ed25519 {K1}\n@revoked * ssh-ed25519 {K2}\n\
             @cert-authority *.corp ssh-ed25519 {K2}\nbroken line\n\
             host ssh-rsa {K1}\nhost ssh-ed25519 not-base64!\n@bogus h ssh-ed25519 {K1}\n"
        );
        let kh = KnownHosts::parse(&text, "kh");
        assert_eq!(kh.len(), 3);
        assert_eq!(kh.check("a.corp", 22, &key(K1)), HostKeyMatch::Known);
        assert_eq!(kh.check("evil.corp", 22, &key(K1)), HostKeyMatch::Unknown);
        assert!(matches!(
            kh.check("anything", 22, &key(K2)),
            HostKeyMatch::Revoked { .. }
        ));
    }

    // spec: RFC4251:4.1:9 RFC4251:4.1:10 RFC4251:4.1:12 RFC5656:4:14 RFC5656:4:15 RFC4251:9.3.4:1
    // RFC 4251, 4.1: check the host key; the "accept the first time, remember,
    // compare" strategy (auto_add) and an option that accepts no unverifiable key
    // (reject). RFC 4251, 9.3.4: a mismatch is reported.
    #[test]
    fn policy_matrix() {
        let _guard = LEARNED_TESTS.lock();
        forget_learned_keys();
        let kh = KnownHosts::parse(&format!("[known]:2200 ssh-ed25519 {K1}\n"), "kh");
        for policy in [
            HostKeyPolicy::AutoAdd,
            HostKeyPolicy::Warning,
            HostKeyPolicy::Reject,
        ] {
            let v = HostKeyVerifier::new(policy, kh.clone(), "known", 2200);
            v.verify(&key(K1)).unwrap();
            let e = v.verify(&key(K2)).unwrap_err();
            assert_eq!(e.kind(), ErrorKind::ConnectionFailed);
            assert!(!e.is_retryable());
            assert!(e.to_string().contains("HostKeyMismatch"), "{e}");
        }
        let unknown = |p| HostKeyVerifier::new(p, kh.clone(), "fresh-host", 2200);
        let e = unknown(HostKeyPolicy::Reject).verify(&key(K2)).unwrap_err();
        assert!(e.to_string().contains("HostKeyUnknown"), "{e}");
        // warning accepts without remembering...
        unknown(HostKeyPolicy::Warning).verify(&key(K2)).unwrap();
        unknown(HostKeyPolicy::Warning).verify(&key(K1)).unwrap();
        // ...auto_add remembers: a later different key of the same type is
        // rejected even under auto_add. A key learned (unverified) by
        // auto_add must not satisfy `reject`, which trusts only the
        // known-hosts files.
        unknown(HostKeyPolicy::AutoAdd).verify(&key(K2)).unwrap();
        unknown(HostKeyPolicy::AutoAdd).verify(&key(K2)).unwrap();
        unknown(HostKeyPolicy::Warning).verify(&key(K2)).unwrap();
        let e = unknown(HostKeyPolicy::Reject).verify(&key(K2)).unwrap_err();
        assert!(e.to_string().contains("HostKeyUnknown"), "{e}");
        let e = unknown(HostKeyPolicy::Warning)
            .verify(&key(K1))
            .unwrap_err();
        assert!(e.to_string().contains("HostKeyMismatch"), "{e}");
        let e = unknown(HostKeyPolicy::AutoAdd)
            .verify(&key(K1))
            .unwrap_err();
        assert!(e.to_string().contains("earlier in this process"), "{e}");
        assert_eq!(
            unknown(HostKeyPolicy::Reject).preferred_algorithms(),
            vec![Algorithm::Ed25519]
        );
        forget_learned_keys();
    }

    // spec: RFC4251:9.3.4:3
    // RFC 4251, 9.3.4: "the warning provide sufficient information to the
    // user": the host and port, the type and fingerprint of the key that
    // came, the types on record and the file and line of the first.
    #[test]
    fn a_mismatch_says_what_was_presented_and_what_is_on_record() {
        let kh = KnownHosts::parse(&format!("# c\n[h.test]:2200 ssh-ed25519 {K1}\n"), "kh");
        let v = HostKeyVerifier::new(HostKeyPolicy::Reject, kh, "h.test", 2200);
        let text = v.verify(&key(K2)).unwrap_err().to_string();
        let fp = key(K2).fingerprint().to_string();
        for part in ["[h.test]:2200", &fp, "ssh-ed25519", "kh:2"] {
            assert!(text.contains(part), "{part}: {text}");
        }
    }

    /// The tests that use the process-wide learned keys run one at a
    /// time: `forget_learned_keys` of one would unpin the host of another.
    static LEARNED_TESTS: Mutex<()> = Mutex::new(());

    fn code(e: &Error) -> Option<String> {
        e.details().iter().find_map(|d| match d {
            Detail::Code(c) => Some(c.clone()),
            _ => None,
        })
    }

    const POLICIES: [HostKeyPolicy; 3] = [
        HostKeyPolicy::AutoAdd,
        HostKeyPolicy::Warning,
        HostKeyPolicy::Reject,
    ];

    // spec: none
    // Security review 2026-12-22, finding 1. The reference is paramiko's
    // SSHClient.connect (client.py of 3.5.1): when the host has keys on
    // record and none of them is the key the server presents, it raises
    // BadHostKeyException before the missing-host-key policy is asked, also
    // when the recorded keys are of other types.
    #[test]
    fn a_key_of_another_type_than_the_recorded_ones_is_a_mismatch_in_every_policy() {
        let kh = KnownHosts::parse(
            &format!("pinned.test ssh-ed25519 {K1}\nother.test ecdsa-sha2-nistp256 {EC}\n"),
            "kh",
        );
        assert_eq!(
            kh.check("pinned.test", 22, &key(EC)),
            HostKeyMatch::Mismatch {
                source: "kh:1".into(),
                recorded: vec!["ssh-ed25519"],
            }
        );
        for policy in POLICIES {
            let v = HostKeyVerifier::new(policy, kh.clone(), "pinned.test", 22);
            let e = v.verify(&key(EC)).unwrap_err();
            assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{policy:?}");
            assert!(!e.is_retryable());
            assert_eq!(
                code(&e).as_deref(),
                Some("HostKeyMismatch"),
                "{policy:?}: {e}"
            );
            // The message names what is on record.
            let text = e.to_string();
            assert!(text.contains("ecdsa-sha2-nistp256"), "{text}");
            assert!(
                text.contains("ssh-ed25519") && text.contains("kh:1"),
                "{text}"
            );
            // The recorded key itself is still accepted.
            v.verify(&key(K1)).unwrap();
        }
        // Several recorded types are all named, each once.
        let kh = KnownHosts::parse(
            &format!("h ssh-ed25519 {K1}\nh ssh-ed25519 {K2}\nh,other ecdsa-sha2-nistp256 {EC}\n"),
            "kh",
        );
        let rsa = fsfast_ssh::keys::PublicKey::from_openssh_line(RSA_LINE)
            .unwrap()
            .0;
        assert_eq!(
            kh.check("h", 22, &rsa),
            HostKeyMatch::Mismatch {
                source: "kh:1".into(),
                recorded: vec!["ssh-ed25519", "ecdsa-sha2-nistp256"],
            }
        );
        // A host without an unmarked entry of its own is still unknown:
        // revocations and certificate authorities record no key for it.
        let kh = KnownHosts::parse(
            &format!("@revoked * ssh-ed25519 {K2}\n@cert-authority * ssh-ed25519 {K2}\n"),
            "kh",
        );
        assert_eq!(kh.check("h", 22, &key(EC)), HostKeyMatch::Unknown);
    }

    // spec: none
    // Security review 2026-12-22, finding 1, second half: a key that
    // `auto_add` accepted pins the host for the rest of the process against
    // every other key, not only against keys of its own type.
    #[test]
    fn a_learned_key_pins_the_host_against_keys_of_every_type() {
        let _guard = LEARNED_TESTS.lock();
        forget_learned_keys();
        let fresh = |p| HostKeyVerifier::new(p, KnownHosts::default(), "learned.test", 2022);
        fresh(HostKeyPolicy::AutoAdd).verify(&key(K2)).unwrap();
        for policy in POLICIES {
            let e = fresh(policy).verify(&key(EC)).unwrap_err();
            assert_eq!(
                code(&e).as_deref(),
                Some("HostKeyMismatch"),
                "{policy:?}: {e}"
            );
            let text = e.to_string();
            assert!(text.contains("earlier in this process"), "{text}");
            assert!(text.contains("ssh-ed25519"), "{text}");
        }
        // The learned key is not replaced or joined by the refused one.
        fresh(HostKeyPolicy::AutoAdd).verify(&key(K2)).unwrap();
        fresh(HostKeyPolicy::AutoAdd).verify(&key(EC)).unwrap_err();
        forget_learned_keys();
    }

    /// Collects the warnings logged while `body` runs.
    fn warnings(body: impl FnOnce()) -> Vec<String> {
        logged_up_to(tracing::Level::WARN, body)
            .into_iter()
            .map(|(_, text)| text)
            .collect()
    }

    /// Collects what is logged at `most` or a more severe level while
    /// `body` runs, with the level of each message.
    fn logged_up_to(most: tracing::Level, body: impl FnOnce()) -> Vec<(tracing::Level, String)> {
        use std::sync::Arc;
        use tracing::field::{Field, Visit};
        use tracing::span::{Attributes, Id, Record};
        use tracing::{Event, Level, Metadata, Subscriber};

        struct Text(String);
        impl Visit for Text {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        struct Capture(Level, Arc<Mutex<Vec<(Level, String)>>>);
        impl Subscriber for Capture {
            fn enabled(&self, metadata: &Metadata<'_>) -> bool {
                *metadata.level() <= self.0
            }
            fn new_span(&self, _: &Attributes<'_>) -> Id {
                Id::from_u64(1)
            }
            fn record(&self, _: &Id, _: &Record<'_>) {}
            fn record_follows_from(&self, _: &Id, _: &Id) {}
            fn event(&self, event: &Event<'_>) {
                let mut text = Text(String::new());
                event.record(&mut text);
                self.1.lock().push((*event.metadata().level(), text.0));
            }
            fn enter(&self, _: &Id) {}
            fn exit(&self, _: &Id) {}
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        tracing::subscriber::with_default(Capture(most, seen.clone()), body);
        let guard = seen.lock();
        guard.clone()
    }

    /// What `KnownHosts::load` gives, with its error as text.
    fn load(paths: &[PathBuf]) -> std::result::Result<KnownHosts, Error> {
        KnownHosts::load(paths)
    }

    // spec: none
    // Security review 2026-12-22, finding 2. OpenSSH (hostfile.c of 10.0p2,
    // hostkeys_foreach_file) reads the file line by line as bytes and skips
    // a line it cannot parse; one byte that is not UTF-8 must not make the
    // pins and revocations of the whole file vanish.
    #[test]
    fn bytes_that_are_not_utf8_cost_at_most_their_own_line() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("known_hosts");
        let mut bytes = format!("srv.test ssh-ed25519 {K1}\n").into_bytes();
        // A comment in Latin-1, a key line with a Latin-1 comment behind
        // the key, a host name that is not UTF-8, CR LF line ends.
        bytes.extend_from_slice(b"# B\xfcro\r\n");
        bytes.extend_from_slice(format!("two.test ssh-ed25519 {K2} B").as_bytes());
        bytes.extend_from_slice(b"\xfcro\r\n");
        bytes.extend_from_slice(b"b\xfcd.test");
        bytes.extend_from_slice(format!(" ssh-ed25519 {K2}\n").as_bytes());
        bytes.extend_from_slice(format!("@revoked * ecdsa-sha2-nistp256 {EC}\n").as_bytes());
        assert!(std::str::from_utf8(&bytes).is_err());
        std::fs::write(&file, &bytes).unwrap();

        let mut loaded = None;
        let logged = warnings(|| loaded = Some(load(std::slice::from_ref(&file))));
        let kh = loaded.unwrap().unwrap();
        assert_eq!(kh.len(), 3, "two keys and the revocation");
        assert_eq!(kh.check("srv.test", 22, &key(K1)), HostKeyMatch::Known);
        assert_eq!(kh.check("two.test", 22, &key(K2)), HostKeyMatch::Known);
        assert!(matches!(
            kh.check("srv.test", 22, &key(EC)),
            HostKeyMatch::Revoked { .. }
        ));
        // The pin still holds: another key for the host is refused.
        let v = HostKeyVerifier::new(HostKeyPolicy::AutoAdd, kh, "srv.test", 22);
        let e = v.verify(&key(K2)).unwrap_err();
        assert_eq!(code(&e).as_deref(), Some("HostKeyMismatch"), "{e}");
        // Only the line with the unusable host name was skipped, with a
        // warning that names the file and the line.
        let place = format!("{}:4", file.display());
        assert_eq!(logged.len(), 1, "{logged:?}");
        assert!(logged[0].contains(&place), "{logged:?}");
    }

    // spec: none
    // Security review 2026-12-22, finding 2: a line that cannot be parsed
    // is skipped with a warning that names the file and the line, a
    // revocation included (a lost revocation is a key trusted again).
    // Comments and blank lines are not worth a warning. (Keys of types we
    // do not implement, lines 8 and 9, are: see
    // `a_key_type_that_is_not_implemented_is_warned_about_once`.)
    #[test]
    fn a_bad_line_is_skipped_with_a_warning_that_names_file_and_line() {
        let text = format!(
            "# comment\n\nhost ssh-ed25519 {K1}\n@revoked * ssh-ed25519 not-base64!\n\
             broken\nhost ssh-rsa {K1}\n@bogus host ssh-ed25519 {K1}\n\
             host ssh-dss {DSS}\n@revoked * ssh-dss {DSS}\nhost ssh-ed25519 {K2}\n"
        );
        let mut kh = KnownHosts::default();
        let logged = warnings(|| kh = KnownHosts::parse(&text, "bad-lines-file"));
        assert_eq!(kh.len(), 2);
        let lines: Vec<&str> = logged
            .iter()
            .map(|m| m.split_whitespace().next().unwrap_or_default())
            .collect();
        assert_eq!(
            lines,
            [
                "bad-lines-file:4:",
                "bad-lines-file:5:",
                "bad-lines-file:6:",
                "bad-lines-file:7:",
                "bad-lines-file:8:",
                "bad-lines-file:9:"
            ],
            "{logged:?}"
        );
        assert!(logged[0].contains("@revoked"), "{logged:?}");
    }

    // spec: none
    // Security review 2026-12-22, open item 4: a well-formed line whose
    // key is of a type we do not implement pins nothing and revokes
    // nothing here, which its author does not expect: it is worth a
    // warning that names the file, the line and the type. Known-hosts
    // files are read again for every connection, so the warning is given
    // once per (file, line, key type) in a process and the line is
    // mentioned at debug level after that.
    #[test]
    fn a_key_type_that_is_not_implemented_is_warned_about_once() {
        use tracing::Level;
        let text = format!("host ssh-ed25519 {K1}\nhost ssh-dss {DSS}\n@revoked * ssh-dss {DSS}\n");
        let load = |source: &str| {
            let mut kh = KnownHosts::default();
            let logged = logged_up_to(Level::DEBUG, || kh = KnownHosts::parse(&text, source));
            assert_eq!(kh.len(), 1);
            logged
        };
        let first = load("warn-once-file");
        assert_eq!(first.len(), 2, "{first:?}");
        for ((level, message), line) in first.iter().zip([2, 3]) {
            assert_eq!(*level, Level::WARN, "{first:?}");
            assert!(
                message.contains(&format!("warn-once-file:{line}:")),
                "{first:?}"
            );
            assert!(message.contains("ssh-dss"), "{first:?}");
        }
        // The first is a pin that does not hold, the second a revocation
        // that does not: the message says which.
        assert!(!first[0].1.contains("@revoked"), "{first:?}");
        assert!(first[1].1.contains("@revoked"), "{first:?}");

        // The second and the third load: the same lines, at debug level.
        for _ in 0..2 {
            let again = load("warn-once-file");
            assert_eq!(again.len(), 2, "{again:?}");
            for ((level, message), line) in again.iter().zip([2, 3]) {
                assert_eq!(*level, Level::DEBUG, "{again:?}");
                assert!(
                    message.contains(&format!("warn-once-file:{line}:")),
                    "{again:?}"
                );
            }
        }
        // Another file is another warning.
        let other = load("warn-once-other-file");
        assert!(other.iter().all(|(level, _)| *level == Level::WARN));
        assert_eq!(other.len(), 2, "{other:?}");
    }

    // spec: none
    // Security review 2026-12-22, open item 4: what the process remembers
    // to warn once has a limit (MAX_UNSUPPORTED_WARNINGS entries, each key
    // type cut to MAX_WARNED_KEY_TYPE_LEN bytes); beyond it nothing is
    // recorded, the limit itself is reported once and further lines are
    // not warned about.
    #[test]
    fn the_memory_of_what_was_warned_about_is_bounded() {
        let mut warned = WarnedOnce::new();
        for line in 0..MAX_UNSUPPORTED_WARNINGS {
            assert_eq!(warned.note("f", line, "ssh-dss"), Warned::First);
        }
        assert_eq!(warned.note("f", 0, "ssh-dss"), Warned::Before);
        assert_eq!(
            warned.note("f", MAX_UNSUPPORTED_WARNINGS, "ssh-dss"),
            Warned::Full { first: true }
        );
        assert_eq!(
            warned.note("g", 1, "ssh-dss"),
            Warned::Full { first: false }
        );
        assert_eq!(warned.seen.len(), MAX_UNSUPPORTED_WARNINGS);
        // Still known: what was recorded before the limit.
        assert_eq!(warned.note("f", 7, "ssh-dss"), Warned::Before);

        // A key type of any length is one entry of bounded size, and two
        // long types that differ at the front are two entries.
        let mut warned = WarnedOnce::new();
        let long = "x".repeat(10_000);
        assert_eq!(warned.note("f", 1, &long), Warned::First);
        assert_eq!(warned.note("f", 1, &long), Warned::Before);
        assert_eq!(warned.note("f", 1, &format!("y{long}")), Warned::First);
        assert!(
            warned
                .seen
                .iter()
                .all(|(_, _, t)| t.len() <= MAX_WARNED_KEY_TYPE_LEN)
        );
        // Cut at a character boundary.
        let wide = "é".repeat(100);
        assert_eq!(warned.note("f", 2, &wide), Warned::First);
        assert_eq!(warned.note("f", 2, &wide), Warned::Before);
    }

    // spec: none
    // Security review 2026-12-22, finding 2: a known-hosts file that is
    // there and cannot be read fails the connection (its pins and
    // revocations are unknown); only a file that does not exist is skipped.
    // A directory in the file's place cannot be read as a file on any
    // system (EISDIR on Linux and macOS, access denied on Windows).
    #[test]
    fn a_file_that_cannot_be_read_fails_the_load_and_a_missing_one_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("known_hosts");
        std::fs::write(&good, format!("h ssh-ed25519 {K1}\n")).unwrap();
        let missing = dir.path().join("known_hosts2");
        let kh = load(&[missing.clone(), good.clone()]).unwrap();
        assert_eq!(kh.len(), 1);

        let blocked = dir.path().join("a-directory");
        std::fs::create_dir(&blocked).unwrap();
        let e = load(&[good, blocked.clone(), missing]).unwrap_err();
        assert!(!e.is_retryable());
        assert_eq!(code(&e).as_deref(), Some("KnownHostsUnreadable"), "{e}");
        let text = e.to_string();
        assert!(text.contains(&blocked.display().to_string()), "{text}");
        assert!(text.contains("known_hosts"), "{text}");
    }

    // spec: none
    // Security review 2026-12-22, finding 2, the case the review named: no
    // permission to read the file. Unix only: the test takes the read
    // permission away with a file mode, which Windows does not have.
    #[cfg(unix)]
    #[test]
    fn a_file_without_read_permission_fails_the_load() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("known_hosts");
        std::fs::write(&file, format!("h ssh-ed25519 {K1}\n")).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&file).is_ok() {
            // root (a CI container) reads the file whatever its mode.
            eprintln!("skipped: this user can read a file of mode 000");
            return;
        }
        let e = load(std::slice::from_ref(&file)).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
        assert_eq!(code(&e).as_deref(), Some("KnownHostsUnreadable"), "{e}");
        assert!(e.to_string().contains(&file.display().to_string()), "{e}");
    }

    /// Whether this user is stopped by file modes at all: root (a CI
    /// container) searches a directory of mode 000 and reads such a file.
    #[cfg(unix)]
    fn modes_are_enforced(dir: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        let probe = dir.join("probe");
        std::fs::create_dir(&probe).unwrap();
        std::fs::write(probe.join("f"), b"x").unwrap();
        std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o000)).unwrap();
        let enforced = std::fs::read(probe.join("f")).is_err();
        std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o700)).unwrap();
        if !enforced {
            eprintln!("skipped: this user (root?) is not stopped by a directory of mode 000");
        }
        enforced
    }

    fn defaults_of(home: &Path) -> Vec<KnownHostsFile> {
        default_files(Some(home))
            .into_iter()
            .take(2)
            .map(KnownHostsFile::default_location)
            .collect()
    }

    // spec: none
    // Owner's decision of 2026-12-22 (docs/phases/dependencies-plan.md,
    // section 20): a default known_hosts file that cannot be reached is
    // left out with a warning. Here the home directory is a file, as
    // `HOME=/dev/null` is in a container: Linux and macOS answer ENOTDIR
    // for `<file>/.ssh/known_hosts`, which is the case of the rule;
    // Windows answers ERROR_PATH_NOT_FOUND, which is "not found" and was
    // skipped silently before the rule (so no warning is required there).
    // The files that can be read are still read.
    #[test]
    fn default_files_under_a_home_that_is_a_file_are_left_out_with_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home-is-a-file");
        std::fs::write(&home, b"not a directory").unwrap();
        let good = dir.path().join("ssh_known_hosts");
        std::fs::write(&good, format!("h ssh-ed25519 {K1}\n")).unwrap();
        let mut files = defaults_of(&home);
        files.push(KnownHostsFile::default_location(&good));
        let mut loaded = None;
        let warned = warnings(|| loaded = Some(KnownHosts::load_files(&files)));
        let kh = loaded.unwrap().unwrap();
        assert_eq!(kh.len(), 1, "the readable file was not read");
        if cfg!(windows) {
            assert!(warned.len() <= 2, "{warned:?}");
        } else {
            assert_eq!(warned.len(), 2, "{warned:?}");
        }
        for (warning, file) in warned.iter().zip(&files) {
            assert!(
                warning.contains(&file.path.display().to_string()),
                "{warning}"
            );
            assert!(warning.contains("cannot be reached"), "{warning}");
        }
        // Once per file in a process: the next connection says it at
        // debug level.
        let again = logged_up_to(tracing::Level::DEBUG, || {
            KnownHosts::load_files(&files).unwrap();
        });
        assert!(
            again
                .iter()
                .all(|(level, _)| *level == tracing::Level::DEBUG),
            "{again:?}"
        );
        if !cfg!(windows) {
            assert_eq!(again.len(), 2, "{again:?}");
        }

        // The same paths, named by the user: fatal on the systems where
        // the path is not simply "not found".
        let named: Vec<PathBuf> = files.iter().map(|f| f.path.clone()).collect();
        let result = load(&named);
        if cfg!(windows) {
            // ERROR_PATH_NOT_FOUND is a file that does not exist.
            let _ = result;
        } else {
            let e = result.unwrap_err();
            assert_eq!(code(&e).as_deref(), Some("KnownHostsUnreadable"), "{e}");
            assert!(
                e.to_string().contains(&named[0].display().to_string()),
                "{e}"
            );
        }
    }

    // spec: none
    // The same decision, the other way of not reaching a file: `~/.ssh`
    // may not be searched (EACCES on Linux and macOS for the file and for
    // its entry alike). A default file is left out with a warning; a file
    // the user named in that directory still fails the load. Unix only:
    // the test takes the search permission away with a mode, which
    // Windows does not have.
    #[cfg(unix)]
    #[test]
    fn a_default_file_in_a_directory_that_may_not_be_searched_is_left_out_and_a_named_one_is_fatal()
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        if !modes_are_enforced(dir.path()) {
            return;
        }
        let home = dir.path().join("home");
        let ssh = home.join(".ssh");
        std::fs::create_dir_all(&ssh).unwrap();
        std::fs::write(ssh.join("known_hosts"), format!("h ssh-ed25519 {K1}\n")).unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o000)).unwrap();
        let files = defaults_of(&home);
        let mut loaded = None;
        let warned = warnings(|| loaded = Some(KnownHosts::load_files(&files)));
        let named = load(std::slice::from_ref(&files[0].path));
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();

        let kh = loaded.unwrap().unwrap();
        assert!(kh.is_empty());
        assert_eq!(warned.len(), 2, "{warned:?}");
        assert!(
            warned[0].contains(&files[0].path.display().to_string()),
            "{warned:?}"
        );
        assert!(warned[0].contains("cannot be reached"), "{warned:?}");

        let e = named.unwrap_err();
        assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
        assert_eq!(code(&e).as_deref(), Some("KnownHostsUnreadable"), "{e}");
    }

    // spec: none
    // What the decision did not change: a default file that exists and
    // cannot be read fails the load. Without read permission (EACCES on
    // the file itself: its entry can be asked for, so it is there), and
    // with a directory in its place (EISDIR on Linux and macOS, access
    // denied on Windows, where the entry can be asked for too).
    #[test]
    fn a_default_file_that_exists_and_cannot_be_read_still_fails_the_load() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join(".ssh/known_hosts")).unwrap();
        let files = defaults_of(&home);
        let mut loaded = None;
        let warned = warnings(|| loaded = Some(KnownHosts::load_files(&files)));
        let e = loaded.unwrap().unwrap_err();
        assert_eq!(code(&e).as_deref(), Some("KnownHostsUnreadable"), "{e}");
        assert!(
            e.to_string().contains(&files[0].path.display().to_string()),
            "{e}"
        );
        assert_eq!(warned, Vec::<String>::new());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if !modes_are_enforced(dir.path()) {
                return;
            }
            let home = dir.path().join("home2");
            std::fs::create_dir_all(home.join(".ssh")).unwrap();
            let file = home.join(".ssh/known_hosts");
            std::fs::write(&file, format!("h ssh-ed25519 {K1}\n")).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
            let files = defaults_of(&home);
            let mut loaded = None;
            let warned = warnings(|| loaded = Some(KnownHosts::load_files(&files)));
            let e = loaded.unwrap().unwrap_err();
            assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
            assert_eq!(code(&e).as_deref(), Some("KnownHostsUnreadable"), "{e}");
            assert!(e.to_string().contains(&file.display().to_string()), "{e}");
            assert_eq!(warned, Vec::<String>::new());
        }
    }

    #[test]
    fn policy_names() {
        assert_eq!(
            HostKeyPolicy::parse("auto_add"),
            Some(HostKeyPolicy::AutoAdd)
        );
        assert_eq!(
            HostKeyPolicy::parse("RejectPolicy"),
            Some(HostKeyPolicy::Reject)
        );
        assert_eq!(HostKeyPolicy::parse("nope"), None);
        assert_eq!(HostKeyPolicy::Warning.as_str(), "warning");
        assert_eq!(lookup_name("H", 22), "h");
        assert_eq!(lookup_name("H", 2), "[h]:2");
    }
}
