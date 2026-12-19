//! `storage_options` of [`FtpFileSystem`](crate::FtpFileSystem).

use std::time::Duration;

use fsfast_core::{Error, OptionReader, Options, Result, Value};
use zeroize::Zeroizing;

use crate::control::Login;
use crate::proto::Encoding;

/// The port of the control connection (RFC 959, 8), with and without TLS.
pub const DEFAULT_PORT: u16 = 21;

/// `AbstractFileSystem` options fsspec accepts for every filesystem, and the
/// two of the reference that only the Python layer uses.
const IGNORED: &[&str] = &[
    "skip_instance_cache",
    "use_listings_cache",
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
    /// `encoding`: `utf-8` (default) or `latin-1`.
    pub encoding: Encoding,
    /// fsfast: `connections`, the most control connections open at once, 4
    /// by default. Many servers limit them per client.
    pub connections: usize,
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
        match reader.value("tls") {
            None | Some(Value::Null | Value::Bool(false)) => {}
            Some(Value::Bool(true)) => return Err(Error::unsupported("ftp: tls=True (not yet)")),
            Some(_) => {
                return Err(Error::unsupported(
                    "ftp: implicit TLS (a string as option 'tls')",
                ));
            }
        }
        if !matches!(reader.value("ssl_context"), None | Some(Value::Null)) {
            return Err(Error::unsupported(
                "ftp: option 'ssl_context', a Python object",
            ));
        }
        reader.accept_ignored(IGNORED);
        reader.finish()?;
        Ok(FtpConfig {
            host,
            port,
            login,
            timeout,
            encoding,
            connections,
        })
    }
}
