//! Establishing an authenticated SSH connection with `fsfast-ssh` and
//! opening the `sftp` subsystem channel on it.

use std::path::PathBuf;
use std::time::Duration;

use parking_lot::Mutex;

use fsfast_core::{Detail, Error, ErrorKind, Result};
use fsfast_ssh::client::{
    self, ChannelReader, ChannelWriter, Client, ClientError, ClientErrorKind, ConnectionHandle,
};
use fsfast_ssh::keys::{KeyAlgorithm, PublicKey};
use fsfast_ssh::transport::{self, Cipher, DisconnectReason, Mac, NegotiatedAlgorithms};

use super::auth::{self, AuthParams};
use super::config::{self as sshconf, Context, Tokens};
use super::known_hosts::{self, HostKeyPolicy, HostKeyVerifier, KnownHosts, KnownHostsFile};
use crate::options::{SftpConfig, SshConfigSource};
use crate::text::{MAX_SERVER_LONG_TEXT, server_text};

/// Initial SSH channel window we grant the server. Large enough that the
/// window never limits a pipelined transfer (`max_inflight` x chunk is 16
/// MiB by default), so the server can stream continuously.
pub const CHANNEL_WINDOW: u32 = 64 << 20;

/// Largest SSH channel data string we accept. OpenSSH sends at most 32 KiB
/// of channel data per packet anyway.
pub const MAX_PACKET: u32 = 65_535;

/// Cipher preference: AEAD first (one pass for encryption and integrity),
/// AES-GCM before ChaCha20-Poly1305 because aws-lc uses AES-NI/PMULL.
const CIPHERS: &[Cipher] = &[
    Cipher::Aes128Gcm,
    Cipher::Aes256Gcm,
    Cipher::ChaCha20Poly1305,
    Cipher::Aes128Ctr,
    Cipher::Aes192Ctr,
    Cipher::Aes256Ctr,
];

/// Everything needed to open connections to one destination, resolved once
/// from the options, ssh_config and the environment.
#[derive(Debug, Clone)]
pub struct Target {
    /// fsspec's `host` (possibly an ssh_config alias).
    pub alias: String,
    /// Host to connect to (ssh_config `HostName`, brackets removed).
    pub connect_host: String,
    /// Port.
    pub port: u16,
    /// Remote user.
    pub user: String,
    /// Name looked up in known_hosts (`HostKeyAlias` or the host).
    pub key_host: String,
    /// Port used for the known_hosts lookup: the connection port, or 22
    /// (meaning "no `[name]:port` form") when `key_host` comes from
    /// `HostKeyAlias`, which OpenSSH looks up exactly as written.
    pub key_port: u16,
    /// Known-hosts files to load, each with whether it is a default
    /// location or one the options or ssh_config name: a default that
    /// cannot be reached is skipped, a named one never is
    /// ([`known_hosts`], "Reading the files").
    pub known_hosts_files: Vec<KnownHostsFile>,
    /// Policy for unknown keys.
    pub policy: HostKeyPolicy,
    /// Authentication material.
    pub auth: AuthParams,
    /// TCP connect timeout.
    pub connect_timeout: Option<Duration>,
    /// Banner + key exchange timeout.
    pub banner_timeout: Duration,
    /// Authentication timeout.
    pub auth_timeout: Duration,
    /// Channel open timeout.
    pub channel_timeout: Duration,
    /// Negotiate zlib compression.
    pub compress: bool,
    /// SSH keepalive interval.
    pub keepalive: Option<Duration>,
    /// paramiko `disabled_algorithms`.
    pub disabled: Vec<(String, Vec<String>)>,
    /// fsfast `allow_ssh_rsa_sha1`: `ssh-rsa` (RSA with SHA-1) for user
    /// keys and the host key.
    pub allow_ssh_rsa_sha1: bool,
}

/// The known-hosts files of ssh_config: those `UserKnownHostsFile` and
/// `GlobalKnownHostsFile` name, and the default files of the user or of the
/// system in the place of the one that is not set.
fn configured_known_hosts(
    user: Option<Vec<PathBuf>>,
    global: Option<Vec<PathBuf>>,
    home: Option<&std::path::Path>,
) -> Vec<KnownHostsFile> {
    let choose = |named: Option<Vec<PathBuf>>, defaults: Vec<PathBuf>| -> Vec<KnownHostsFile> {
        match named {
            Some(files) => files.into_iter().map(KnownHostsFile::named).collect(),
            None => defaults
                .into_iter()
                .map(KnownHostsFile::default_location)
                .collect(),
        }
    };
    let mut files = choose(user, known_hosts::default_user_files(home));
    files.extend(choose(global, known_hosts::default_global_files()));
    files
}

impl Target {
    /// Resolve `cfg` against ssh_config and the environment.
    pub fn resolve(cfg: &SftpConfig) -> Result<Target> {
        let home = super::home_dir();
        let home_s = home.as_ref().map(|h| h.to_string_lossy().into_owned());
        let local_user = super::local_user().unwrap_or_default();
        let files = match &cfg.ssh_config {
            SshConfigSource::Disabled => Vec::new(),
            SshConfigSource::Files(f) => f.clone(),
            SshConfigSource::Default => {
                let mut v = Vec::new();
                if let Some(h) = &home {
                    v.push(h.join(".ssh/config"));
                }
                v.push(PathBuf::from("/etc/ssh/ssh_config"));
                v
            }
        };
        let ctx = Context {
            home: home_s.clone(),
            local_user: local_user.clone(),
            remote_user: cfg.username.clone(),
        };
        let hc = sshconf::resolve(&cfg.host, &files, &ctx)?;
        for (kw, v) in [
            ("ProxyJump", &hc.proxy_jump),
            ("ProxyCommand", &hc.proxy_command),
        ] {
            if let Some(v) = v
                && !v.eq_ignore_ascii_case("none")
            {
                return Err(Error::unsupported(format!(
                    "sftp: ssh_config {kw} ({v}) for host {:?}; connect to the target directly or \
                     pass ssh_config=False to ignore the configuration",
                    cfg.host
                )));
            }
        }

        let raw_host = hc.hostname.clone().unwrap_or_else(|| cfg.host.clone());
        let connect_host = raw_host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(&raw_host)
            .to_owned();
        let port = cfg.port.or(hc.port).unwrap_or(crate::options::DEFAULT_PORT);
        let user = cfg
            .username
            .clone()
            .or_else(|| hc.user.clone())
            .filter(|u| !u.is_empty())
            .or_else(|| (!local_user.is_empty()).then(|| local_user.clone()))
            .ok_or_else(|| {
                Error::invalid_input("sftp: no username given and the local user is unknown")
            })?;
        let tokens = Tokens {
            home: home_s.as_deref(),
            host: &connect_host,
            alias: &cfg.host,
            port,
            remote_user: &user,
            local_user: &local_user,
        };
        let expand = |v: &str| PathBuf::from(sshconf::expand_tokens(v, &tokens));

        // Which files are defaults and which are named decides what an
        // unreachable one means (`known_hosts`, "Reading the files"): a
        // file of the `known_hosts` option or of ssh_config is named,
        // also when it is the path of a default.
        let known_hosts_files: Vec<KnownHostsFile> = match &cfg.known_hosts {
            Some(v) => v.iter().map(KnownHostsFile::named).collect(),
            None => {
                let named = |files: &Option<Vec<String>>| -> Option<Vec<PathBuf>> {
                    files.as_ref().map(|files| {
                        files
                            .iter()
                            .filter(|f| !f.eq_ignore_ascii_case("none"))
                            .map(|f| expand(f))
                            .collect()
                    })
                };
                configured_known_hosts(
                    named(&hc.user_known_hosts_files),
                    named(&hc.global_known_hosts_files),
                    home.as_deref(),
                )
            }
        };
        let policy = cfg
            .host_key_policy
            .unwrap_or(match hc.strict_host_key_checking.as_deref() {
                Some("yes" | "ask") => HostKeyPolicy::Reject,
                _ => HostKeyPolicy::AutoAdd,
            });

        let mut identity_files: Vec<PathBuf> =
            cfg.key_filenames.iter().map(|k| expand(k)).collect();
        for f in &hc.identity_files {
            let p = expand(f);
            if !identity_files.contains(&p) {
                identity_files.push(p);
            }
        }
        let mut default_identity_files = Vec::new();
        if cfg.look_for_keys
            && let Some(h) = &home
        {
            for dir in [".ssh", "ssh"] {
                for name in ["id_rsa", "id_ecdsa", "id_ed25519"] {
                    let p = h.join(dir).join(name);
                    if !identity_files.contains(&p) {
                        default_identity_files.push(p);
                    }
                }
            }
        }
        let agent_socket = if !cfg.allow_agent {
            None
        } else {
            identity_agent_socket(hc.identity_agent.as_deref(), &expand, &|k| {
                std::env::var_os(k)
            })
        };

        Ok(Target {
            alias: cfg.host.clone(),
            // OpenSSH looks a HostKeyAlias up verbatim (no `[alias]:port`);
            // only the real host name gets the port (put_host_port).
            key_port: if hc.host_key_alias.is_some() {
                22
            } else {
                port
            },
            key_host: hc
                .host_key_alias
                .clone()
                .unwrap_or_else(|| connect_host.clone()),
            connect_host,
            port,
            known_hosts_files,
            policy,
            auth: AuthParams {
                user: user.clone(),
                password: cfg.password.clone(),
                passphrase: cfg.passphrase.clone(),
                pkey: cfg.pkey.clone(),
                identity_files,
                default_identity_files,
                identities_only: hc.identities_only.unwrap_or(false),
                agent_socket,
                disabled_pubkeys: cfg.disabled("pubkeys").to_vec(),
            },
            user,
            connect_timeout: cfg.timeout.or(hc.connect_timeout),
            banner_timeout: cfg.banner_timeout,
            auth_timeout: cfg.auth_timeout,
            channel_timeout: cfg.channel_timeout,
            compress: cfg.compress || hc.compression.unwrap_or(false),
            keepalive: cfg.keepalive_interval.or(hc.server_alive_interval),
            disabled: cfg.disabled_algorithms.clone(),
            allow_ssh_rsa_sha1: cfg.allow_ssh_rsa_sha1,
        })
    }

    fn disabled(&self, category: &str) -> &[String] {
        self.disabled
            .iter()
            .find(|(c, _)| c == category)
            .map_or(&[], |(_, v)| v.as_slice())
    }

    /// `user@host:port` for messages.
    pub fn describe(&self) -> String {
        format!("{}@{}:{}", self.user, self.connect_host, self.port)
    }

    /// The algorithm lists of the key exchange: the defaults of
    /// `fsfast-ssh` (the key exchange order is
    /// `fsfast_ssh::kex::Method::DEFAULT_ORDER`), without what
    /// `disabled_algorithms` names, and with compression only when
    /// `compress` asks for it.
    fn transport_config(&self, known_algorithms: &[KeyAlgorithm]) -> transport::Config {
        let d = transport::Config::default();
        let off = |cat: &str, name: &str| self.disabled(cat).iter().any(|n| n == name);
        let keep = |cat: &str, names: Vec<String>| -> Vec<String> {
            names.into_iter().filter(|n| !off(cat, n)).collect()
        };
        // Host key algorithms already recorded for this host come first,
        // so we negotiate a key that known_hosts can vouch for (as OpenSSH
        // does); RSA entries cover every rsa-sha2 signature variant.
        let key_type = |name: &str| fsfast_ssh::keys::verify::key_algorithm_of(name);
        // `allow_ssh_rsa_sha1`: `ssh-rsa` host key signatures (SHA-1) are
        // offered too, behind the rsa-sha2 names and, like every name,
        // unless `disabled_algorithms["keys"]` has it. The list is ours,
        // so the transport's own flag is set (the client then leaves the
        // list as it is).
        let mut offered = d.host_key.clone();
        if self.allow_ssh_rsa_sha1 {
            offered.push(transport::SSH_RSA_SHA1.to_owned());
        }
        let (known, unknown): (Vec<String>, Vec<String>) = offered
            .into_iter()
            .partition(|a| key_type(a).is_some_and(|t| known_algorithms.contains(&t)));
        let host_key = known.into_iter().chain(unknown).collect();
        let compression = if self.compress {
            transport::Config::compressed()
        } else {
            vec!["none".to_owned()]
        };
        transport::Config {
            software_version: identification(env!("CARGO_PKG_VERSION"))
                .trim_start_matches("SSH-2.0-")
                .to_owned(),
            kex: keep("kex", d.kex),
            host_key: keep("keys", host_key),
            allow_ssh_rsa_sha1: self.allow_ssh_rsa_sha1,
            ciphers: keep(
                "ciphers",
                CIPHERS.iter().map(|c| c.name().to_owned()).collect(),
            ),
            macs: keep(
                "macs",
                Mac::ALL.iter().map(|m| m.name().to_owned()).collect(),
            ),
            compression: keep("compression", compression),
            ..d
        }
    }
}

/// The warning for a connection whose server does not offer strict key
/// exchange and whose cipher mode is open to prefix truncation
/// ("Terrapin", CVE-2023-48795): see
/// [`NegotiatedAlgorithms::prefix_truncation_exposure`](fsfast_ssh::transport::NegotiatedAlgorithms::prefix_truncation_exposure).
/// The connection is made all the same, as OpenSSH makes it.
fn prefix_truncation_warning(
    desc: &str,
    negotiated: Option<&fsfast_ssh::transport::NegotiatedAlgorithms>,
) -> Option<String> {
    let mode = negotiated?.prefix_truncation_exposure()?;
    Some(format!(
        "the SSH server {desc} does not support strict key exchange and the connection uses \
         {mode}: it is open to the prefix truncation attack (Terrapin, CVE-2023-48795); \
         update the server, or take that mode out with `disabled_algorithms` (`ciphers`, `macs`)"
    ))
}

/// Algorithms negotiated by the key exchange (diagnostics).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Negotiated {
    /// Key exchange method.
    pub kex: String,
    /// Host key algorithm.
    pub host_key: String,
    /// Cipher (client to server).
    pub cipher: String,
    /// MAC (`none` for AEAD ciphers).
    pub mac: String,
    /// Compression (client to server).
    pub compression: String,
}

impl From<&NegotiatedAlgorithms> for Negotiated {
    fn from(n: &NegotiatedAlgorithms) -> Self {
        Negotiated {
            kex: n.kex.to_owned(),
            host_key: n.host_key.to_owned(),
            cipher: n.cipher_client_to_server.to_owned(),
            mac: n.mac_client_to_server.unwrap_or("none").to_owned(),
            compression: n.compression_client_to_server.to_owned(),
        }
    }
}

/// Asks the known-hosts policy about the server's host key and keeps its
/// reason for a rejection.
struct HostKeyCheck {
    verifier: HostKeyVerifier,
    verdict: Option<Error>,
}

impl client::HostKeyVerifier for HostKeyCheck {
    fn verify(
        &mut self,
        key: &[u8],
        _algorithm: &str,
    ) -> impl Future<Output = std::result::Result<(), String>> + Send {
        let res = match PublicKey::from_blob(key) {
            Ok(key) => self.verifier.verify(&key),
            // Not reachable for the algorithms we offer: the signature of
            // such a key was just verified.
            Err(e) => Err(Error::new(
                ErrorKind::ConnectionFailed,
                format!("the server presented a host key that is not supported: {e}"),
            )
            .with_retryable(false)),
        };
        std::future::ready(match res {
            Ok(()) => Ok(()),
            Err(e) => {
                self.verdict = Some(e);
                // This text goes to the server in SSH_MSG_DISCONNECT: it
                // must not tell which file and line of ours disagrees.
                Err("host key verification failed".to_owned())
            }
        })
    }
}

/// What is logged for an SSH_MSG_USERAUTH_BANNER: the message without
/// trailing line breaks, control characters escaped (RFC 4252 section 5.4,
/// RFC 4251 section 9.2; inner CR LF become the visible `\r\n`, so a
/// multi-line banner is one log record), at most [`MAX_SERVER_LONG_TEXT`]
/// bytes of it.
fn banner_log_text(banner: &str) -> String {
    server_text(banner.trim_end(), MAX_SERVER_LONG_TEXT).into_owned()
}

/// RFC 4253 section 4.2: "The maximum length of the string is 255
/// characters, including the Carriage Return and Line Feed".
const MAX_IDENTIFICATION: usize = 255;

/// What precedes the crate version in our identification string.
const IDENTIFICATION_PREFIX: &str = "SSH-2.0-fsfast_";

/// Our SSH identification string for crate version `crate_version`, without
/// the CR LF that the transport appends: `SSH-2.0-fsfast_<version>`.
///
/// RFC 4253 section 4.2: the softwareversion "MUST consist of printable
/// US-ASCII characters, with the exception of whitespace characters and the
/// minus sign (-)". A Cargo version may contain a minus sign (the
/// pre-release separator), so every character outside 0x21..=0x7E and every
/// minus sign becomes one underscore: `0.2.0-rc.1+build5` is sent as
/// `SSH-2.0-fsfast_0.2.0_rc.1+build5`. A release version (`0.1.0`) is
/// unchanged. Mapped rather than dropped, so that `1.0.0-rc1` and `1.0.0rc1`
/// stay apart in a server's log. The version is cut so that the string with
/// CR LF fits the 255 bytes of the same section.
fn identification(crate_version: &str) -> String {
    let room = MAX_IDENTIFICATION - 2 - IDENTIFICATION_PREFIX.len();
    let mut id = String::with_capacity(IDENTIFICATION_PREFIX.len() + crate_version.len().min(room));
    id.push_str(IDENTIFICATION_PREFIX);
    // One ASCII byte per character, so `take` counts bytes of the result.
    id.extend(crate_version.chars().take(room).map(|c| match c {
        '-' => '_',
        '!'..='~' => c,
        _ => '_',
    }));
    id
}

/// The [`Detail::Code`] of an SSH client error's kind: the name of the
/// [`ClientErrorKind`] (`Disconnected`, `KeepaliveTimeout`, ...).
pub fn ssh_kind_code(kind: ClientErrorKind) -> String {
    format!("{kind:?}")
}

/// The [`Detail::Code`] of an `SSH_MSG_DISCONNECT` reason code: the name
/// RFC 4253, section 11.1, gives it (`SSH_DISCONNECT_PROTOCOL_ERROR`),
/// or `SSH_DISCONNECT_<number>` for a code the RFC does not define.
pub fn ssh_disconnect_code(reason: DisconnectReason) -> String {
    match reason.name() {
        Some(name) => format!("SSH_DISCONNECT_{name}"),
        None => format!("SSH_DISCONNECT_{}", reason.0),
    }
}

/// What a server's `SSH_MSG_DISCONNECT` with `reason` is for the caller
/// (RFC 4253, section 11.1, lists the codes), and whether the same
/// connection attempt may be made again: `None` leaves that to the kind.
///
/// A login that the server has ended must not be retried: the pool would
/// repeat it, and an OpenSSH server counts every failed login against
/// the client's address (`PerSourcePenalties`).
fn disconnect_kind(reason: DisconnectReason) -> (ErrorKind, Option<bool>) {
    use DisconnectReason as R;
    match reason {
        // The server will not talk to this host or this user, or has no
        // authentication method left for it: the answer is the same the
        // next time.
        R::HOST_NOT_ALLOWED_TO_CONNECT
        | R::AUTH_CANCELLED_BY_USER
        | R::NO_MORE_AUTH_METHODS_AVAILABLE
        | R::ILLEGAL_USER_NAME => (ErrorKind::PermissionDenied, Some(false)),
        // The server says that we, or the bytes between us, broke the
        // protocol; the kind is not retried.
        R::PROTOCOL_ERROR | R::KEY_EXCHANGE_FAILED | R::MAC_ERROR | R::COMPRESSION_ERROR => {
            (ErrorKind::Protocol, None)
        }
        // It does not offer the service (ssh-userauth, ssh-connection).
        R::SERVICE_NOT_AVAILABLE => (ErrorKind::Unsupported, None),
        // Nothing a second attempt changes.
        R::PROTOCOL_VERSION_NOT_SUPPORTED | R::HOST_KEY_NOT_VERIFIABLE => {
            (ErrorKind::ConnectionFailed, Some(false))
        }
        // "Slow down": retried with the backoff of a throttled request.
        R::TOO_MANY_CONNECTIONS => (ErrorKind::Throttled, None),
        // SSH_DISCONNECT_CONNECTION_LOST, SSH_DISCONNECT_BY_APPLICATION
        // (a server that is shut down or restarted), the reserved code
        // and codes the RFC does not define: a lost connection.
        _ => (ErrorKind::ConnectionFailed, None),
    }
}

/// Map an error of the SSH client to an fsfast error. The client's error
/// kind and, when an `SSH_MSG_DISCONNECT` was received or sent, its
/// reason code are attached as [`Detail::Code`]s ([`ssh_kind_code`],
/// [`ssh_disconnect_code`]).
pub fn map_ssh_error(e: ClientError, what: &str) -> Error {
    use ClientErrorKind as K;
    let msg = format!("{what}: {e}");
    let error = match e.kind() {
        K::Io => {
            let io = std::io::Error::from(e.io_kind().unwrap_or(std::io::ErrorKind::Other));
            Error::new(Error::from(io).kind(), msg)
        }
        K::KeepaliveTimeout => Error::new(ErrorKind::Timeout, msg),
        K::NoCommonAlgorithm | K::VersionUnsupported | K::InvalidConfig => {
            Error::new(ErrorKind::ConnectionFailed, msg).with_retryable(false)
        }
        K::Protocol | K::Integrity | K::Compression | K::KeyExchange | K::Crypto => {
            Error::new(ErrorKind::Protocol, msg)
        }
        // A key of ours that cannot make the signature asked for.
        K::Unsupported => Error::new(ErrorKind::Unsupported, msg),
        // The server's own goodbye: its reason code decides.
        K::Disconnected => {
            let (kind, retryable) = e
                .reason()
                .map_or((ErrorKind::ConnectionFailed, None), disconnect_kind);
            let error = Error::new(kind, msg);
            match retryable {
                Some(retryable) => error.with_retryable(retryable),
                None => error,
            }
        }
        _ => Error::new(ErrorKind::ConnectionFailed, msg),
    };
    let error = error.with_detail(Detail::Code(ssh_kind_code(e.kind())));
    match e.reason() {
        Some(reason) => error.with_detail(Detail::Code(ssh_disconnect_code(reason))),
        None => error,
    }
}

/// [`map_ssh_error`] for an error **during authentication**. One case
/// is different there: OpenSSH ends a login that has used up
/// `MaxAuthTries` with `SSH_MSG_DISCONNECT`, reason
/// `SSH_DISCONNECT_PROTOCOL_ERROR`, "Too many authentication failures"
/// (`auth.c`, `auth_maxtries_exceeded`); so do its other refusals in
/// this phase. Before the user is logged in, a server's disconnect with
/// that reason is therefore a refused login: `PermissionDenied`, not
/// retried.
pub fn map_auth_error(e: ClientError, what: &str) -> Error {
    let refused = e.kind() == ClientErrorKind::Disconnected
        && e.reason() == Some(DisconnectReason::PROTOCOL_ERROR);
    let error = map_ssh_error(e, what);
    if refused {
        error
            .with_kind(ErrorKind::PermissionDenied)
            .with_retryable(false)
    } else {
        error
    }
}

/// A handshake that failed before the key exchange completed, without a
/// host key verdict: the server dropped the connection. A bare "Disconnected"
/// does not tell why, and the common cause is the server refusing this
/// client address: OpenSSH accepts and immediately closes connections it
/// throttles (`MaxStartups`) or penalises (`PerSourcePenalties`, on by
/// default since OpenSSH 9.8, e.g. after repeated connections that
/// disconnect without authenticating or fail authentication). Only for
/// retryable `ConnectionFailed` errors (a dropped connection, not an
/// algorithm mismatch); keeps the kind.
fn closed_before_kex(e: Error) -> Error {
    let msg = format!(
        "{} (the server closed the connection before the key exchange completed; an OpenSSH \
         server does this when it refuses this client address, e.g. MaxStartups or \
         PerSourcePenalties after repeated failed or unauthenticated connections: see the \
         server's log)",
        e.message()
    );
    Error::new(e.kind(), msg)
}

async fn within<T>(
    d: Option<Duration>,
    what: &str,
    fut: impl Future<Output = Result<T>>,
) -> Result<T> {
    match d {
        Some(d) => tokio::time::timeout(d, fut)
            .await
            .map_err(|_| Error::timeout(format!("{what} timed out after {d:?}")))?,
        None => fut.await,
    }
}

/// The agent socket for ssh_config `IdentityAgent` (`None` when the
/// keyword is absent), as OpenSSH resolves it: `none` disables the agent;
/// `SSH_AUTH_SOCK` (or no keyword) uses that environment variable; `$NAME`
/// reads the environment variable `NAME` (unset or empty disables the
/// agent, an invalid name is ignored); anything else is a path with `~` and
/// `%` tokens expanded.
fn identity_agent_socket(
    value: Option<&str>,
    expand: &dyn Fn(&str) -> PathBuf,
    getenv: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    let from_env = |name: &str| getenv(name).filter(|s| !s.is_empty()).map(PathBuf::from);
    match value {
        None | Some("SSH_AUTH_SOCK") => from_env("SSH_AUTH_SOCK"),
        Some(a) if a.eq_ignore_ascii_case("none") => None,
        Some(a) => match a.strip_prefix('$') {
            Some(name) => {
                let valid = !name.is_empty()
                    && !name.starts_with(|c: char| c.is_ascii_digit())
                    && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                if !valid {
                    tracing::debug!(
                        "ssh_config IdentityAgent {a:?}: invalid environment variable name"
                    );
                    return None;
                }
                from_env(name)
            }
            None => Some(expand(a)),
        },
    }
}

/// Where a connection is in its life.
enum State {
    /// Authenticated; the channel is not opened yet.
    Authenticated(Box<Client<tokio::net::TcpStream>>),
    /// The channel is open (or was): the driver task runs the connection.
    Running(ConnectionHandle),
    /// Opening the channel failed, or the connection was disconnected
    /// before it was opened.
    Closed,
}

/// An authenticated SSH connection.
pub struct SshConnection {
    state: Mutex<State>,
    desc: String,
    /// The algorithms of the first key exchange.
    negotiated: Negotiated,
}

impl std::fmt::Debug for SshConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshConnection")
            .field("target", &self.desc)
            .finish()
    }
}

impl SshConnection {
    /// Connect and authenticate.
    pub async fn connect(t: &Target) -> Result<SshConnection> {
        // The handshake's state (key exchange, authentication, the
        // transport) is about 100 KiB. Boxed, it is allocated when a
        // connection is made; inline, it would be part of the future of
        // every filesystem call that may have to connect, and allocated
        // and moved on each `info()`.
        Box::pin(Self::connect_boxed(t)).await
    }

    async fn connect_boxed(t: &Target) -> Result<SshConnection> {
        let desc = t.describe();
        // Known hosts are re-read for every connection, so edits apply
        // without recreating the filesystem.
        let known = KnownHosts::load_files(&t.known_hosts_files)?;
        let verifier = HostKeyVerifier::new(t.policy, known, &t.key_host, t.key_port);
        let mut config = client::Config::new(t.user.clone());
        config.transport = t.transport_config(&verifier.preferred_algorithms());
        // For the message of a mismatch against a recorded RSA key: the
        // RSA names with SHA-2 are offered (not all of them are disabled)
        // and `ssh-rsa` is not, because the option is off.
        let rsa_sha2_offered = config
            .transport
            .host_key
            .iter()
            .any(|name| name == "rsa-sha2-512" || name == "rsa-sha2-256");
        let verifier = verifier.with_ssh_rsa_sha1_off(!t.allow_ssh_rsa_sha1 && rsa_sha2_offered);
        config.channel.initial_window = CHANNEL_WINDOW;
        config.channel.max_packet = MAX_PACKET;
        config.keepalive_interval = t.keepalive;
        config.allow_ssh_rsa_sha1 = t.allow_ssh_rsa_sha1;

        let addr = (t.connect_host.as_str(), t.port);
        let tcp = within(t.connect_timeout, &format!("connecting to {desc}"), async {
            tokio::net::TcpStream::connect(addr).await.map_err(|e| {
                let msg = format!("connecting to {desc}: {e}");
                Error::new(Error::from(e).kind(), msg)
            })
        })
        .await?;
        // Requests are batched by our writer task and by the SSH driver;
        // Nagle would only delay the small READ requests.
        if let Err(e) = tcp.set_nodelay(true) {
            tracing::debug!("set_nodelay failed: {e}");
        }

        let mut check = HostKeyCheck {
            verifier,
            verdict: None,
        };
        let handshake = Some(match t.connect_timeout {
            Some(c) => c.min(t.banner_timeout),
            None => t.banner_timeout,
        });
        let res = within(handshake, &format!("SSH handshake with {desc}"), async {
            Client::connect(tcp, config, &mut check)
                .await
                .map_err(|e| map_ssh_error(e, &format!("SSH handshake with {desc}")))
        })
        .await;
        let mut client = match res {
            Ok(c) => c,
            Err(e) => {
                // A rejected host key: report the verifier's reason.
                if let Some(v) = check.verdict.take() {
                    return Err(v);
                }
                // `Client::connect` returns when the key exchange is done,
                // so every failure here came before that.
                if e.kind() == ErrorKind::ConnectionFailed && e.is_retryable() {
                    return Err(closed_before_kex(e));
                }
                return Err(e);
            }
        };
        if let Some(warning) = prefix_truncation_warning(&desc, client.negotiated()) {
            tracing::warn!("{warning}");
        }
        let negotiated = client
            .negotiated()
            .map(Negotiated::from)
            .unwrap_or_default();
        client.on_banner(|message, _language| {
            tracing::debug!(
                "SSH banner: {}",
                banner_log_text(&String::from_utf8_lossy(message))
            );
        });
        within(
            Some(t.auth_timeout),
            &format!("authentication to {desc}"),
            auth::authenticate(&mut client, &t.auth, &desc),
        )
        .await?;
        tracing::debug!("SSH connection to {desc} established: {negotiated:?}");
        Ok(SshConnection {
            state: Mutex::new(State::Authenticated(Box::new(client))),
            desc,
            negotiated,
        })
    }

    /// Open a session channel and start the `sftp` subsystem on it. A
    /// connection carries one channel: a second call fails.
    pub async fn open_sftp_channel(
        &self,
        timeout: Duration,
    ) -> Result<(ChannelReader, ChannelWriter)> {
        let desc = self.desc.clone();
        let taken = std::mem::replace(&mut *self.state.lock(), State::Closed);
        let client = match taken {
            State::Authenticated(client) => client,
            other => {
                *self.state.lock() = other;
                return Err(Error::connection(format!(
                    "the SSH connection to {desc} already carries its channel"
                )));
            }
        };
        let channel = within(
            Some(timeout),
            &format!("opening the SFTP channel to {desc}"),
            // Boxed for the reason given in `connect`.
            Box::pin(async {
                client
                    .open_subsystem("sftp")
                    .await
                    .map_err(|e| match e.kind() {
                        ClientErrorKind::SubsystemRefused => Error::new(
                            ErrorKind::Unsupported,
                            format!("{desc} refused the sftp subsystem"),
                        )
                        .with_detail(Detail::Code("SubsystemRefused".into())),
                        ClientErrorKind::ChannelOpenRefused => {
                            map_ssh_error(e, &format!("opening a session channel to {desc}"))
                        }
                        ClientErrorKind::ConnectionClosed
                        | ClientErrorKind::ChannelClosed
                        | ClientErrorKind::Closed => Error::connection(format!(
                            "{desc} closed the channel while starting the sftp subsystem"
                        )),
                        _ => map_ssh_error(e, "requesting the sftp subsystem"),
                    })
            }),
        )
        .await?;
        *self.state.lock() = State::Running(channel.handle);
        Ok((channel.reader, channel.writer))
    }

    /// The algorithms in use (as of the latest key exchange).
    pub fn negotiated(&self) -> Negotiated {
        match &*self.state.lock() {
            State::Running(handle) => handle
                .negotiated()
                .as_ref()
                .map(Negotiated::from)
                .unwrap_or_else(|| self.negotiated.clone()),
            _ => self.negotiated.clone(),
        }
    }

    /// Whether the connection is closed.
    pub fn is_closed(&self) -> bool {
        match &*self.state.lock() {
            State::Authenticated(_) => false,
            State::Running(handle) => handle.is_closed(),
            State::Closed => true,
        }
    }

    /// `user@host:port`.
    pub fn describe(&self) -> &str {
        &self.desc
    }

    /// Send a disconnect message (best effort).
    pub async fn disconnect(&self) {
        let state = std::mem::replace(&mut *self.state.lock(), State::Closed);
        match state {
            State::Authenticated(client) => client.disconnect().await,
            // Dropping the handle afterwards changes nothing: the driver
            // has stopped.
            State::Running(handle) => handle.disconnect().await,
            State::Closed => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: none
    // Security review 2026-12-22, note on Terrapin (CVE-2023-48795): a
    // connection without strict key exchange in a mode the attack works
    // on is made, and the log says so, naming the server and the mode.
    #[test]
    fn a_mode_open_to_prefix_truncation_is_warned_about() {
        let strict = fsfast_ssh::transport::NegotiatedAlgorithms {
            kex: "curve25519-sha256",
            host_key: "ssh-ed25519",
            cipher_client_to_server: "chacha20-poly1305@openssh.com",
            cipher_server_to_client: "chacha20-poly1305@openssh.com",
            mac_client_to_server: None,
            mac_server_to_client: None,
            compression_client_to_server: "none",
            compression_server_to_client: "none",
            strict_kex: true,
        };
        assert_eq!(prefix_truncation_warning("u@old:22", Some(&strict)), None);
        assert_eq!(prefix_truncation_warning("u@old:22", None), None);
        let open = fsfast_ssh::transport::NegotiatedAlgorithms {
            strict_kex: false,
            ..strict
        };
        let warning = prefix_truncation_warning("u@old:22", Some(&open)).expect("a warning");
        for part in [
            "u@old:22",
            "chacha20-poly1305@openssh.com",
            "strict key exchange",
            "CVE-2023-48795",
        ] {
            assert!(warning.contains(part), "{warning}");
        }
        let gcm = fsfast_ssh::transport::NegotiatedAlgorithms {
            cipher_client_to_server: "aes128-gcm@openssh.com",
            cipher_server_to_client: "aes128-gcm@openssh.com",
            ..open
        };
        assert_eq!(prefix_truncation_warning("u@old:22", Some(&gcm)), None);
    }

    // spec: SSH-AGENT:4:5 SSH-AGENT:4:6
    // draft-ietf-sshm-ssh-agent, 4: the endpoint is named by SSH_AUTH_SOCK.
    #[test]
    fn identity_agent_env_vars() {
        let expand = |v: &str| PathBuf::from(v.replace('~', "/home/u"));
        let getenv = |k: &str| match k {
            "SSH_AUTH_SOCK" => Some("/run/agent.sock".into()),
            "MY_AGENT" => Some("/run/my.sock".into()),
            "EMPTY" => Some("".into()),
            _ => None,
        };
        let r = |v| identity_agent_socket(v, &expand, &getenv);
        assert_eq!(r(None), Some(PathBuf::from("/run/agent.sock")));
        assert_eq!(
            r(Some("SSH_AUTH_SOCK")),
            Some(PathBuf::from("/run/agent.sock"))
        );
        assert_eq!(
            r(Some("$SSH_AUTH_SOCK")),
            Some(PathBuf::from("/run/agent.sock"))
        );
        assert_eq!(r(Some("$MY_AGENT")), Some(PathBuf::from("/run/my.sock")));
        assert_eq!(r(Some("$UNSET_VAR")), None);
        assert_eq!(r(Some("$EMPTY")), None);
        assert_eq!(r(Some("$1BAD")), None);
        assert_eq!(r(Some("none")), None);
        assert_eq!(r(Some("~/agent")), Some(PathBuf::from("/home/u/agent")));
    }

    fn resolve_with_config(text: &str, port: u16) -> Target {
        let dir = tempfile::tempdir().unwrap();
        let cfgf = dir.path().join("config");
        std::fs::write(&cfgf, text).unwrap();
        let mut cfg = SftpConfig::new("example.test").with_port(port);
        cfg.username = Some("u".into());
        cfg.ssh_config = SshConfigSource::Files(vec![cfgf]);
        Target::resolve(&cfg).unwrap()
    }

    fn without_ssh_config() -> SftpConfig {
        let mut cfg = SftpConfig::new("example.test");
        cfg.username = Some("u".into());
        cfg.ssh_config = SshConfigSource::Disabled;
        cfg
    }

    // spec: RFC4253:4.1:1
    // RFC 4253, 4.1: "the server normally listens for connections on port
    // 22", which is where we connect when no port is given.
    #[test]
    fn the_default_port_is_22() {
        assert_eq!(Target::resolve(&without_ssh_config()).unwrap().port, 22);
    }

    // spec: none
    // RFC 4251, 4.1: "Implementations SHOULD NOT normally allow such
    // connections by default". Deviation: without an ssh_config setting an
    // unknown host key is accepted and remembered, as with paramiko's
    // AutoAddPolicy, which the reference fsspec implementation sets.
    #[test]
    fn unknown_host_keys_are_accepted_by_default() {
        let target = Target::resolve(&without_ssh_config()).unwrap();
        assert_eq!(target.policy, HostKeyPolicy::AutoAdd);
    }

    // spec: RFC4251:4.3:2 RFC4251:4.3:4 RFC5656:8.1:2
    // RFC 4251, 4.3: the configuration mechanism covers the encryption, MAC
    // and compression algorithms and the public key and key exchange
    // methods; RFC 5656, 8.1: an administrator can disable a curve. Each
    // entry of `disabled_algorithms` (and `compress`) changes what we offer.
    #[test]
    fn every_kind_of_algorithm_can_be_configured() {
        let mut cfg = without_ssh_config();
        let all = Target::resolve(&cfg).unwrap().transport_config(&[]);
        let pairs = [
            ("kex", "curve25519-sha256"),
            ("keys", "ecdsa-sha2-nistp256"),
            ("ciphers", "aes128-ctr"),
            ("macs", "hmac-sha2-256"),
        ];
        cfg.disabled_algorithms = pairs
            .iter()
            .map(|(kind, name)| ((*kind).to_owned(), vec![(*name).to_owned()]))
            .collect();
        let some = Target::resolve(&cfg).unwrap().transport_config(&[]);
        for (before, after, name) in [
            (&all.kex, &some.kex, pairs[0].1),
            (&all.host_key, &some.host_key, pairs[1].1),
            (&all.ciphers, &some.ciphers, pairs[2].1),
            (&all.macs, &some.macs, pairs[3].1),
        ] {
            assert!(before.iter().any(|n| n == name), "{name} is offered");
            let rest: Vec<&String> = before.iter().filter(|n| *n != name).collect();
            assert_eq!(after.iter().collect::<Vec<_>>(), rest);
        }
        assert_eq!(all.compression, ["none"]);
        cfg.compress = true;
        let compressed = Target::resolve(&cfg).unwrap().transport_config(&[]);
        assert_ne!(compressed.compression, ["none"]);
    }

    // spec: none
    // RFC 4251, 9.3.8: "It is RECOMMENDED that the algorithms be sorted by
    // cryptographic strength, strongest first." Deviation: the ciphers
    // lead with AES-128-GCM, before AES-256-GCM and ChaCha20-Poly1305.
    #[test]
    fn the_cipher_order_is_not_strongest_first() {
        let config = Target::resolve(&without_ssh_config())
            .unwrap()
            .transport_config(&[]);
        assert_eq!(
            config.ciphers[..3],
            [
                "aes128-gcm@openssh.com",
                "aes256-gcm@openssh.com",
                "chacha20-poly1305@openssh.com"
            ]
        );
    }

    // spec: none
    // `allow_ssh_rsa_sha1` (fsfast's own option): the host key algorithms
    // we offer name "ssh-rsa" only with it, behind the rsa-sha2 names
    // also when known_hosts has an RSA key for the host, and never when
    // `disabled_algorithms["keys"]` names it. Every such configuration is
    // one the transport accepts.
    #[test]
    fn ssh_rsa_host_keys_are_offered_only_with_the_option() {
        let target = |allow: bool, disabled: &[&str]| {
            let mut cfg = SftpConfig::new("example.test");
            cfg.username = Some("u".into());
            cfg.ssh_config = SshConfigSource::Disabled;
            cfg.allow_ssh_rsa_sha1 = allow;
            cfg.disabled_algorithms = vec![(
                "keys".to_owned(),
                disabled.iter().map(|n| (*n).to_owned()).collect(),
            )];
            Target::resolve(&cfg).unwrap()
        };
        let usable = |c: &transport::Config| {
            fsfast_ssh::transport::Transport::new(c.clone(), std::time::Instant::now()).is_ok()
        };
        let default = transport::Config::default().host_key;
        assert!(!default.iter().any(|n| n == "ssh-rsa"));

        let off = target(false, &[]).transport_config(&[]);
        assert_eq!(off.host_key, default);
        assert!(!off.allow_ssh_rsa_sha1);
        assert!(usable(&off));
        let off = target(false, &[]).transport_config(&[KeyAlgorithm::Rsa]);
        assert!(!off.host_key.iter().any(|n| n == "ssh-rsa"));
        assert!(usable(&off));

        let on = target(true, &[]).transport_config(&[]);
        assert!(on.allow_ssh_rsa_sha1);
        assert_eq!(on.host_key.last().map(String::as_str), Some("ssh-rsa"));
        assert_eq!(on.host_key[..default.len()], default[..]);
        assert!(usable(&on));
        // A known RSA key brings the RSA names to the front, SHA-1 last
        // of them.
        let on = target(true, &[]).transport_config(&[KeyAlgorithm::Rsa]);
        assert_eq!(
            on.host_key[..3],
            ["rsa-sha2-512", "rsa-sha2-256", "ssh-rsa"]
        );
        assert_eq!(on.host_key.len(), default.len() + 1);
        assert!(usable(&on));

        let on = target(true, &["ssh-rsa"]).transport_config(&[KeyAlgorithm::Rsa]);
        assert!(!on.host_key.iter().any(|n| n == "ssh-rsa"));
        assert!(usable(&on));
    }

    // spec: none
    // Owner's decision of 2026-12-22 (`known_hosts`, "Reading the
    // files"): only a default location may be skipped when it cannot be
    // reached. The files of the `known_hosts` option and of ssh_config's
    // UserKnownHostsFile/GlobalKnownHostsFile are named, the rest of the
    // list are defaults.
    #[test]
    fn known_hosts_files_are_marked_as_named_or_default() {
        let t = resolve_with_config("Host other\n  User x\n", 22);
        assert!(!t.known_hosts_files.is_empty());
        assert!(t.known_hosts_files.iter().all(|f| f.is_default), "{t:?}");

        let t = resolve_with_config("Host *\n  UserKnownHostsFile /named/user_kh\n", 22);
        let named: Vec<_> = t
            .known_hosts_files
            .iter()
            .filter(|f| !f.is_default)
            .collect();
        assert_eq!(named.len(), 1, "{:?}", t.known_hosts_files);
        assert_eq!(named[0].path, PathBuf::from("/named/user_kh"));
        assert!(
            t.known_hosts_files
                .iter()
                .any(|f| f.is_default && f.path == std::path::Path::new("/etc/ssh/ssh_known_hosts")),
            "{:?}",
            t.known_hosts_files
        );

        let t = resolve_with_config("Host *\n  GlobalKnownHostsFile /named/global_kh\n", 22);
        let named: Vec<_> = t
            .known_hosts_files
            .iter()
            .filter(|f| !f.is_default)
            .collect();
        assert_eq!(named.len(), 1, "{:?}", t.known_hosts_files);
        assert_eq!(named[0].path, PathBuf::from("/named/global_kh"));

        let mut cfg = SftpConfig::new("example.test");
        cfg.username = Some("u".into());
        cfg.ssh_config = SshConfigSource::Disabled;
        cfg.known_hosts = Some(vec![PathBuf::from("/etc/ssh/ssh_known_hosts")]);
        let t = Target::resolve(&cfg).unwrap();
        assert_eq!(
            t.known_hosts_files,
            [KnownHostsFile::named("/etc/ssh/ssh_known_hosts")]
        );
    }

    // spec: none
    // ssh_config(5): UserKnownHostsFile and GlobalKnownHostsFile are
    // independent, each with a default of its own. Without a home directory
    // there are no default user files, and the system's stay the system's:
    // naming a user file must not drop the keys pinned in them.
    #[test]
    fn the_system_known_hosts_stay_without_a_home_directory() {
        let system = ["/etc/ssh/ssh_known_hosts", "/etc/ssh/ssh_known_hosts2"]
            .map(KnownHostsFile::default_location);
        let named = KnownHostsFile::named("/named/kh");
        let one = || Some(vec![PathBuf::from("/named/kh")]);

        let files = configured_known_hosts(one(), None, None);
        assert_eq!(files, [&[named.clone()][..], &system[..]].concat());
        assert_eq!(configured_known_hosts(None, one(), None), [named]);
        assert_eq!(configured_known_hosts(None, None, None), system);
    }

    #[test]
    fn host_key_alias_is_looked_up_without_port() {
        // OpenSSH looks a HostKeyAlias up verbatim, whatever the port.
        let t = resolve_with_config("Host *\n  HostKeyAlias myalias\n", 2222);
        assert_eq!(t.key_host, "myalias");
        assert_eq!(known_hosts::lookup_name(&t.key_host, t.key_port), "myalias");
        // Without an alias, non-default ports use `[host]:port`.
        let t = resolve_with_config("Host other\n  User x\n", 2222);
        assert_eq!(
            known_hosts::lookup_name(&t.key_host, t.key_port),
            "[example.test]:2222"
        );
    }

    // spec: RFC4252:5.4:7 RFC4252:5.4:8 RFC4251:9.2:1
    // RFC 4252, 5.4 "Banner Message": "If the 'message' string is displayed,
    // control character filtering, discussed in [SSH-ARCH], SHOULD be used
    // to avoid attacks by sending terminal control characters"; "The
    // 'message' may consist of multiple lines, with line breaks indicated by
    // CRLF pairs". What we log for a hostile banner has no control
    // character and is one line; a harmless one reads as sent.
    #[test]
    fn banner_is_filtered_before_it_is_logged() {
        let text = banner_log_text("\x1b[2J\x1b[HWelcome\u{9b}0m\r\nline 2\x07\r\n");
        assert_eq!(text, "\\x1b[2J\\x1b[HWelcome\\u{009b}0m\\r\\nline 2\\x07");
        assert!(!text.chars().any(char::is_control), "{text:?}");
        assert_eq!(
            banner_log_text("Authorised use only.\r\n"),
            "Authorised use only."
        );
        // Bounded by `MAX_SERVER_LONG_TEXT`, and marked when cut.
        let text = banner_log_text(&"b".repeat(100_000));
        assert_eq!(
            text,
            format!("{}... [truncated after 8192 bytes]", "b".repeat(8192))
        );
    }

    /// Whether `b` may appear in a softwareversion: printable US-ASCII
    /// (0x21..=0x7E; 0x20 is whitespace) except the minus sign.
    fn allowed_in_softwareversion(b: u8) -> bool {
        (0x21..=0x7e).contains(&b) && b != b'-'
    }

    // spec: RFC4253:4.2:19
    // RFC 4253, 4.2 "Protocol Version Exchange": "Both the 'protoversion'
    // and 'softwareversion' strings MUST consist of printable US-ASCII
    // characters, with the exception of whitespace characters and the minus
    // sign (-)"; "The null character MUST NOT be sent"; protoversion "2.0";
    // no comments, so no space.
    #[test]
    fn identification_softwareversion_has_only_allowed_characters() {
        // A Cargo pre-release version with build metadata.
        assert_eq!(
            identification("0.2.0-rc.1+build5"),
            "SSH-2.0-fsfast_0.2.0_rc.1+build5"
        );
        assert_eq!(
            identification("1.0.0-alpha-2"),
            "SSH-2.0-fsfast_1.0.0_alpha_2"
        );
        // Every byte value, and a non-ASCII character (one underscore per
        // character, not per byte).
        let all: String = (0u8..=0x7f).map(|b| b as char).collect::<String>() + "é\u{9b}\u{2028}";
        for v in [all.as_str(), "1.0 beta", "1.0\t\r\n", "\0", "", "-", "ü"] {
            let id = identification(v);
            let (proto, software) = id
                .strip_prefix("SSH-")
                .and_then(|r| r.split_once('-'))
                .unwrap();
            assert_eq!(proto, "2.0");
            assert!(software.starts_with("fsfast_"), "{id:?}");
            assert!(
                software.bytes().all(allowed_in_softwareversion),
                "{v:?} gave {id:?}"
            );
            // One character out for each character in.
            assert_eq!(
                software.len(),
                "fsfast_".len() + v.chars().count(),
                "{v:?} gave {id:?}"
            );
        }
        // Allowed characters are kept as they are, in order.
        let kept: String = (0x21u8..=0x7e)
            .filter(|b| *b != b'-')
            .map(|b| b as char)
            .collect();
        assert_eq!(identification(&kept), format!("SSH-2.0-fsfast_{kept}"));
        assert_eq!(identification("a b-c\u{7f}d"), "SSH-2.0-fsfast_a_b_c_d");
    }

    // spec: RFC4253:4.2:9
    // RFC 4253, 4.2: "The maximum length of the string is 255 characters,
    // including the Carriage Return and Line Feed."
    #[test]
    fn identification_is_at_most_255_bytes_with_cr_lf() {
        assert_eq!(MAX_IDENTIFICATION, 255);
        let room = 255 - 2 - "SSH-2.0-fsfast_".len();
        assert_eq!(room, 238);
        // At the limit: kept whole.
        let v = "9".repeat(room);
        let id = identification(&v);
        assert_eq!(id, format!("SSH-2.0-fsfast_{v}"));
        assert_eq!(id.len() + 2, 255);
        // One more, and far more: cut to the limit.
        for n in [room + 1, 10_000] {
            let id = identification(&"9".repeat(n));
            assert_eq!(id.len() + 2, 255, "version of {n} bytes");
            assert_eq!(id, format!("SSH-2.0-fsfast_{v}"));
        }
        // Multi-byte characters count once each after mapping.
        assert_eq!(identification(&"é".repeat(room + 5)).len() + 2, 255);
    }

    // spec: RFC4253:4.2:1 RFC4253:4:2
    // RFC 4253, 4.2: "both sides MUST send an identification string";
    // "SSH-protoversion-softwareversion SP comments CR LF"; "MUST be
    // terminated by a single Carriage Return (CR) and a single Line Feed
    // (LF) character". Read from the socket: the bytes this crate's version
    // puts on the wire are the same as before the softwareversion was
    // sanitised (`SSH-2.0-fsfast_` plus the Cargo version, here 0.1.0).
    #[tokio::test]
    async fn identification_on_the_wire_is_unchanged_for_this_version() {
        use tokio::io::AsyncReadExt;
        let version = env!("CARGO_PKG_VERSION");
        assert_eq!(
            identification(version),
            format!("SSH-2.0-fsfast_{version}"),
            "a release version must pass through unchanged"
        );
        assert_eq!(identification("0.1.0"), "SSH-2.0-fsfast_0.1.0");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            // The client speaks first (we send nothing): read its line.
            let mut line = Vec::new();
            let mut b = [0u8; 1];
            while !line.ends_with(b"\n") && line.len() < 300 {
                if sock.read(&mut b).await.unwrap() == 0 {
                    break;
                }
                line.push(b[0]);
            }
            line
        });
        let mut cfg = SftpConfig::new("127.0.0.1").with_port(port);
        cfg.username = Some("u".into());
        cfg.ssh_config = SshConfigSource::Disabled;
        cfg.known_hosts = Some(vec![]);
        let t = Target::resolve(&cfg).unwrap();
        let client = tokio::spawn(async move { SshConnection::connect(&t).await.map(|_| ()) });
        let line = tokio::time::timeout(Duration::from_secs(10), server)
            .await
            .unwrap()
            .unwrap();
        client.abort();
        assert_eq!(
            String::from_utf8(line).unwrap(),
            format!("SSH-2.0-fsfast_{version}\r\n")
        );
    }

    fn codes(e: &Error) -> Vec<String> {
        e.details()
            .iter()
            .filter_map(|d| match d {
                Detail::Code(c) => Some(c.clone()),
                _ => None,
            })
            .collect()
    }

    fn disconnected(reason: DisconnectReason) -> ClientError {
        ClientError::new(ClientErrorKind::Disconnected, "the server disconnected")
            .with_reason(reason)
    }

    // spec: RFC4251:4.5:5
    // Code review 2026-12-22, item L; CLAUDE.md, "attach the native code
    // as a Detail". The codes of RFC 4253, section 11.1, by what they
    // mean for a retry: a login that the server ended is a refusal and
    // is not made again by the pool.
    #[test]
    fn a_disconnect_keeps_its_reason_code_and_a_refused_login_is_not_retried() {
        use DisconnectReason as R;
        let e = map_ssh_error(disconnected(R::NO_MORE_AUTH_METHODS_AVAILABLE), "login");
        assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
        assert!(!e.is_retryable());
        assert_eq!(
            codes(&e),
            [
                "Disconnected",
                "SSH_DISCONNECT_NO_MORE_AUTH_METHODS_AVAILABLE"
            ]
        );
        for reason in [
            R::HOST_NOT_ALLOWED_TO_CONNECT,
            R::AUTH_CANCELLED_BY_USER,
            R::ILLEGAL_USER_NAME,
        ] {
            let e = map_ssh_error(disconnected(reason), "login");
            assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{reason}");
            assert!(!e.is_retryable(), "{reason}");
        }
        // Not transient either, each for its own reason.
        for (reason, kind) in [
            (R::PROTOCOL_ERROR, ErrorKind::Protocol),
            (R::KEY_EXCHANGE_FAILED, ErrorKind::Protocol),
            (R::MAC_ERROR, ErrorKind::Protocol),
            (R::COMPRESSION_ERROR, ErrorKind::Protocol),
            (R::SERVICE_NOT_AVAILABLE, ErrorKind::Unsupported),
            (
                R::PROTOCOL_VERSION_NOT_SUPPORTED,
                ErrorKind::ConnectionFailed,
            ),
            (R::HOST_KEY_NOT_VERIFIABLE, ErrorKind::ConnectionFailed),
        ] {
            let e = map_ssh_error(disconnected(reason), "x");
            assert_eq!(e.kind(), kind, "{reason}");
            assert!(!e.is_retryable(), "{reason}");
        }
        // What may pass: the pool tries again.
        for (reason, kind) in [
            (R::CONNECTION_LOST, ErrorKind::ConnectionFailed),
            (R::BY_APPLICATION, ErrorKind::ConnectionFailed),
            (R::RESERVED, ErrorKind::ConnectionFailed),
            (R::TOO_MANY_CONNECTIONS, ErrorKind::Throttled),
            (DisconnectReason(77), ErrorKind::ConnectionFailed),
        ] {
            let e = map_ssh_error(disconnected(reason), "x");
            assert_eq!(e.kind(), kind, "{reason}");
            assert!(e.is_retryable(), "{reason}");
        }
        // A code the RFC does not name is kept as its number.
        let e = map_ssh_error(disconnected(DisconnectReason(77)), "x");
        assert_eq!(codes(&e), ["Disconnected", "SSH_DISCONNECT_77"]);
    }

    // spec: none
    // Code review 2026-12-22, item L: every error of the SSH client
    // carries the client's kind, and the reason code of a disconnect we
    // sent ourselves.
    #[test]
    fn every_ssh_error_carries_the_clients_kind() {
        let e = map_ssh_error(
            ClientError::new(ClientErrorKind::KeepaliveTimeout, "silent"),
            "x",
        );
        assert_eq!(e.kind(), ErrorKind::Timeout);
        assert_eq!(codes(&e), ["KeepaliveTimeout"]);
        let ours = ClientError::new(ClientErrorKind::Protocol, "bad packet")
            .with_reason(DisconnectReason::PROTOCOL_ERROR);
        let e = map_ssh_error(ours, "x");
        assert_eq!(e.kind(), ErrorKind::Protocol);
        assert_eq!(codes(&e), ["Protocol", "SSH_DISCONNECT_PROTOCOL_ERROR"]);
        let e = map_ssh_error(
            ClientError::new(ClientErrorKind::Unsupported, "this key cannot sign that"),
            "x",
        );
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert!(!e.is_retryable());
    }

    // spec: none
    // Code review 2026-12-22, item L. OpenSSH's sshd ends a login over
    // MaxAuthTries with SSH_DISCONNECT_PROTOCOL_ERROR, "Too many
    // authentication failures" (auth.c): during authentication that is a
    // refused login, and the server's words are in the message.
    #[test]
    fn too_many_authentication_failures_is_a_refused_login() {
        let said = ClientError::new(
            ClientErrorKind::Disconnected,
            "the server disconnected: PROTOCOL_ERROR (2): \"Too many authentication failures\"",
        )
        .with_reason(DisconnectReason::PROTOCOL_ERROR);
        let e = map_auth_error(said.clone(), "password authentication to u@h:22");
        assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
        assert!(!e.is_retryable());
        assert!(
            e.to_string().contains("Too many authentication failures"),
            "{e}"
        );
        assert_eq!(codes(&e), ["Disconnected", "SSH_DISCONNECT_PROTOCOL_ERROR"]);
        // After the login the same code is a protocol error.
        assert_eq!(map_ssh_error(said, "x").kind(), ErrorKind::Protocol);
        // A connection lost during the login is still a lost connection.
        let lost = map_auth_error(disconnected(DisconnectReason::CONNECTION_LOST), "x");
        assert_eq!(lost.kind(), ErrorKind::ConnectionFailed);
        assert!(lost.is_retryable());
    }

    /// A server that accepts and immediately closes the connection (what a
    /// penalising or throttling OpenSSH does) is reported with the likely
    /// cause, not a bare "Disconnected", and stays retryable.
    #[tokio::test]
    async fn connection_closed_before_kex_explains_why() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    return;
                };
                drop(sock);
            }
        });
        let mut cfg = SftpConfig::new("127.0.0.1").with_port(port);
        cfg.username = Some("u".into());
        cfg.ssh_config = SshConfigSource::Disabled;
        cfg.known_hosts = Some(vec![]);
        let t = Target::resolve(&cfg).unwrap();
        let e = SshConnection::connect(&t).await.unwrap_err();
        server.abort();
        assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{e}");
        assert!(e.is_retryable(), "{e}");
        let msg = e.to_string();
        assert!(
            msg.contains("before the key exchange completed") && msg.contains("PerSourcePenalties"),
            "{msg}"
        );
    }
}
