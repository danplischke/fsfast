//! `storage_options` of [`FtpFileSystem`](crate::FtpFileSystem).

use std::path::PathBuf;
use std::time::Duration;

use fsfast_core::{Error, OptionReader, Options, Result, Value};
use zeroize::Zeroizing;

use crate::control::Login;
use crate::proto::Encoding;
use crate::tls::Tls;

/// The port of the control connection (RFC 959, 8), with and without TLS.
pub const DEFAULT_PORT: u16 = 21;

/// `AbstractFileSystem` options fsspec accepts for every filesystem, and the
/// two of the reference that only the Python layer uses.
const IGNORED: &[&str] = &[
    "skip_instance_cache",
    "listings_expiry_time",
    "max_paths",
    "asynchronous",
    "loop",
    "url_query",
    "url_fragment",
    "block_size",
    "tempdir",
];

/// Typed options; the names are those of fsspec's `FTPFileSystem`.
#[derive(Debug, Clone)]
pub struct FtpConfig {
    /// `host`: name or address.
    pub host: String,
    /// `port`, 21 by default.
    pub port: u16,
    /// `username`, `password` and `acct`.
    pub login: Login,
    /// `timeout` in seconds, 30 by default: the bound on each connect, each
    /// reply, each wait for data, and the wait for a free connection.
    pub timeout: Duration,
    /// `tls=True`: explicit TLS, with `tls_verify` (on by default),
    /// `ca_bundle` and `tls_max_version` (`"1.2"` by default, or `"1.3"`).
    pub tls: Option<Tls>,
    /// `encoding`: `utf-8` (default) or `latin-1`.
    pub encoding: Encoding,
    /// fsfast: `connections`, the most control connections open at once, 4
    /// by default. Many servers limit them per client.
    pub connections: usize,
    /// fsfast: `atomic_writes`, off by default: files are written under
    /// another name in the same directory and renamed when complete.
    pub atomic_writes: bool,
    /// fsfast: `keepalive_interval` in seconds, 30 by default: idle
    /// connections are sent a `NOOP` this often. 0 sends none.
    pub keepalive_interval: Duration,
    /// fsfast: `info_expiry_time` in seconds, 1 by default: on a server with
    /// only `LIST`, how long `info` answers from the listing of a directory
    /// that it has read. 0 asks every time, which is also the default with
    /// `use_listings_cache=False`.
    pub info_expiry_time: Duration,
    /// How long the pool stays smaller after a server refused one connection
    /// more, before it tries again; 60 s. No option of `storage_options`.
    pub backoff: Duration,
}

impl FtpConfig {
    /// Read `options`; unknown names and unusable values are errors.
    pub fn from_options(options: Options) -> Result<FtpConfig> {
        let mut reader = OptionReader::new("ftp", options);
        let host = reader
            .string("host")?
            .filter(|host| !host.is_empty())
            .ok_or_else(|| Error::invalid_input("ftp: option 'host' is required"))?;
        let port = match reader.u64("port")? {
            None => DEFAULT_PORT,
            Some(port) => u16::try_from(port)
                .ok()
                .filter(|port| *port != 0)
                .ok_or_else(|| Error::invalid_input(format!("ftp: {port} is not a port")))?,
        };
        let encoding = match reader.string("encoding")? {
            None => Encoding::default(),
            Some(name) => Encoding::from_name(&name).ok_or_else(|| {
                Error::unsupported(format!(
                    "ftp: encoding {name:?} (utf-8 and latin-1 are available)"
                ))
            })?,
        };
        // One of them is the password.
        let mut text = |name: &str| -> Result<Zeroizing<Vec<u8>>> {
            let text = Zeroizing::new(reader.string(name)?.unwrap_or_default());
            encoding.encode(&text).map(Zeroizing::new)
        };
        let login = Login::new(&text("username")?, &text("password")?, &text("acct")?);
        let timeout = reader
            .duration_secs("timeout")?
            .unwrap_or(Duration::from_secs(30));
        let connections = reader.usize("connections")?.unwrap_or(4);
        if timeout.is_zero() || connections == 0 {
            return Err(Error::invalid_input(
                "ftp: options 'timeout' and 'connections' must be greater than zero",
            ));
        }
        let atomic_writes = reader.bool("atomic_writes")?.unwrap_or(false);
        let keepalive_interval = reader
            .duration_secs("keepalive_interval")?
            .unwrap_or(Duration::from_secs(30));
        let cached = reader.bool("use_listings_cache")?.unwrap_or(true);
        let info_expiry_time = reader
            .duration_secs("info_expiry_time")?
            .unwrap_or(Duration::from_secs(cached.into()));
        let secured = match reader.value("tls") {
            None | Some(Value::Null | Value::Bool(false)) => false,
            Some(Value::Bool(true)) => true,
            Some(_) => {
                return Err(Error::unsupported(
                    "ftp: implicit TLS (a string as option 'tls')",
                ));
            }
        };
        let verify = reader.bool("tls_verify")?.unwrap_or(true);
        let ca_bundle = reader.string("ca_bundle")?.map(PathBuf::from);
        let tls13 = match reader.string("tls_max_version")?.as_deref() {
            None | Some("1.2") => false,
            Some("1.3") => true,
            Some(other) => {
                return Err(Error::invalid_input(format!(
                    "ftp: tls_max_version {other:?} (\"1.2\" and \"1.3\" are available)"
                )));
            }
        };
        if !matches!(reader.value("ssl_context"), None | Some(Value::Null)) {
            return Err(Error::unsupported(
                "ftp: option 'ssl_context', a Python object",
            ));
        }
        reader.accept_ignored(IGNORED);
        reader.finish()?;
        let tls = secured
            .then(|| Tls::new(&host, verify, ca_bundle.as_deref(), tls13))
            .transpose()?;
        Ok(FtpConfig {
            host,
            port,
            login,
            timeout,
            tls,
            encoding,
            connections,
            atomic_writes,
            keepalive_interval,
            info_expiry_time,
            backoff: Duration::from_secs(60),
        })
    }
}
