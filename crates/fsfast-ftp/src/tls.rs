//! Explicit TLS (RFC 4217; plan, 6.9): the settings of a filesystem, the
//! session of each control connection, and a connection that may be in the
//! clear or in TLS.
//!
//! Certificates and names are checked as by fsfast's HTTP client. There is
//! one TLS configuration, and so one store of sessions, per control
//! connection: its data connections resume that session, which servers
//! require (RFC 4217, 10.2).

use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use fsfast_core::{Error, ErrorKind, Result};
use futures::FutureExt;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::client::Resumption;
use tokio_rustls::rustls::client::danger::ServerCertVerifier;
use tokio_rustls::rustls::crypto::CryptoProvider;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{self, AlertDescription, ClientConfig};

/// The sessions a control connection keeps for its data connections: one of
/// TLS 1.2, or the tickets of TLS 1.3, each good once.
const SESSIONS: usize = 8;

/// How to do TLS with one server.
#[derive(Debug, Clone)]
pub struct Tls {
    provider: Arc<CryptoProvider>,
    verifier: Arc<dyn ServerCertVerifier>,
    name: ServerName<'static>,
    /// Offer TLS 1.3 from the start.
    tls13: bool,
}

/// What one control connection and its data connections handshake with.
#[derive(Debug, Clone)]
pub(crate) struct TlsSession {
    config: Arc<ClientConfig>,
    name: ServerName<'static>,
}

impl Tls {
    /// TLS with `host`, which the certificate has to name. Trusts the
    /// system's roots and those of `ca_bundle` (PEM, read now); without
    /// `verify`, anything. Offers TLS 1.2, and 1.3 as well with `tls13`.
    pub fn new(host: &str, verify: bool, ca_bundle: Option<&Path>, tls13: bool) -> Result<Tls> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verifier =
            fsfast_http_transport::certificate_verifier(ca_bundle, verify, provider.clone())?;
        let name = ServerName::try_from(host.to_owned()).map_err(|e| {
            Error::invalid_input(format!("ftp: {host:?} cannot be checked by TLS: {e}"))
        })?;
        Ok(Tls {
            provider,
            verifier,
            name,
            tls13,
        })
    }

    /// Whether TLS 1.3 is offered from the start.
    pub(crate) fn offers_tls13(&self) -> bool {
        self.tls13
    }

    /// The session of a new control connection.
    pub(crate) fn session(&self, tls13: bool) -> Result<TlsSession> {
        let versions: &[&rustls::SupportedProtocolVersion] = match tls13 || self.tls13 {
            true => &[&rustls::version::TLS13, &rustls::version::TLS12],
            false => &[&rustls::version::TLS12],
        };
        let mut config = ClientConfig::builder_with_provider(self.provider.clone())
            .with_protocol_versions(versions)
            .map_err(|e| Error::unsupported(format!("ftp: TLS: {e}")))?
            .dangerous()
            .with_custom_certificate_verifier(self.verifier.clone())
            .with_no_client_auth();
        config.resumption = Resumption::in_memory_sessions(SESSIONS);
        Ok(TlsSession {
            config: Arc::new(config),
            name: self.name.clone(),
        })
    }
}

impl TlsSession {
    /// The client's handshake over `stream`.
    pub(crate) async fn handshake(&self, stream: TcpStream) -> io::Result<TlsStream<TcpStream>> {
        TlsConnector::from(self.config.clone())
            .connect(self.name.clone(), stream)
            .await
    }
}

fn tls_error(e: &io::Error) -> Option<&rustls::Error> {
    e.get_ref()?.downcast_ref()
}

/// The server answered the hello with a protocol-version alert.
pub(crate) fn wants_another_version(e: &io::Error) -> bool {
    matches!(
        tls_error(e),
        Some(rustls::Error::AlertReceived(
            AlertDescription::ProtocolVersion
        ))
    )
}

/// The error for a failed handshake. One that the two sides disagree about
/// will not go better the next time.
pub(crate) fn handshake_error(what: &str, e: io::Error) -> Error {
    let repeatable = tls_error(&e).is_none();
    Error::new(ErrorKind::ConnectionFailed, format!("{what}: {e}"))
        .with_retryable(repeatable)
        .with_source(e)
}

/// A connection, in the clear or in TLS.
#[derive(Debug)]
pub(crate) enum Wire {
    Clear(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl Wire {
    pub(crate) fn is_tls(&self) -> bool {
        matches!(self, Wire::Tls(_))
    }

    /// Whether the session of this connection can be resumed any number of
    /// times, as that of TLS 1.2 can.
    pub(crate) fn resumes_again(&self) -> bool {
        match self {
            Wire::Clear(_) => false,
            Wire::Tls(stream) => {
                stream.get_ref().1.protocol_version() == Some(rustls::ProtocolVersion::TLSv1_2)
            }
        }
    }

    /// At the end of what the other side sent: whether it came
    /// without a `close_notify`.
    pub(crate) fn ended_without_notice(&mut self) -> bool {
        match self {
            Wire::Clear(_) => false,
            Wire::Tls(stream) => !stream
                .get_mut()
                .1
                .process_new_packets()
                .is_ok_and(|state| state.peer_has_closed()),
        }
    }

    /// Read what is there without waiting.
    pub(crate) fn try_read_some(&mut self, buf: &mut bytes::BytesMut) -> io::Result<usize> {
        match self {
            Wire::Clear(stream) => stream.try_read_buf(buf),
            // Nothing that was read is lost when the read is given up: it
            // stays with the session. Without the task's budget, which could
            // make data that is there look absent.
            Wire::Tls(_) => tokio::task::unconstrained(self.read_buf(buf))
                .now_or_never()
                .unwrap_or_else(|| Err(io::ErrorKind::WouldBlock.into())),
        }
    }
}

impl AsyncRead for Wire {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Wire::Clear(stream) => Pin::new(stream).poll_read(cx, buf),
            Wire::Tls(stream) => match Pin::new(stream).poll_read(cx, buf) {
                // Closed without a `close_notify`, which servers do. What
                // says that the data is complete is the reply and the size.
                Poll::Ready(Err(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    Poll::Ready(Ok(()))
                }
                other => other,
            },
        }
    }
}

impl AsyncWrite for Wire {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Wire::Clear(stream) => Pin::new(stream).poll_write(cx, buf),
            Wire::Tls(stream) => Pin::new(stream).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Wire::Clear(stream) => Pin::new(stream).poll_flush(cx),
            Wire::Tls(stream) => Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Wire::Clear(stream) => Pin::new(stream).poll_shutdown(cx),
            Wire::Tls(stream) => Pin::new(stream).poll_shutdown(cx),
        }
    }
}
