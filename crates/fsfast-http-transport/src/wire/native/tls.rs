//! TLS for the connector: one rustls configuration per client, and its ALPN
//! variant for HTTP/1.1 alone, which shares the session store.
//!
//! Certificates and names are verified by the system's verifier
//! (`rustls-platform-verifier`), with the roots of `ca_bundle` added, unless
//! `tls_verify` is off.

use std::io;
use std::path::Path;
use std::sync::Arc;

use fsfast_core::{Error, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::verify_server_name;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::ParsedCertificate;
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use rustls_platform_verifier::Verifier;
use tokio_rustls::TlsConnector;
use url::Host;

use super::connect::Stream;
use crate::config::HttpConfig;

const H2: &[u8] = b"h2";
const HTTP11: &[u8] = b"http/1.1";

/// The TLS configurations of one client.
pub(crate) struct Tls {
    /// Offers what the client's options ask for.
    pub(crate) offered: Arc<ClientConfig>,
    /// Offers `http/1.1` alone.
    pub(crate) http1: Arc<ClientConfig>,
    /// Offers no protocol: to a proxy that is asked for a tunnel, as today.
    bare: Arc<ClientConfig>,
}

fn build_failed(e: impl std::fmt::Display) -> Error {
    Error::invalid_input(format!("cannot build HTTP client: {e}"))
}

/// The certificate and name checks of the HTTP client, for a protocol that
/// does TLS itself (FTP): the system's verifier with the certificates of the
/// `ca_bundle` file trusted as well, names taken from subjectAltName alone.
/// Without `verify`, anything is accepted. Reads `ca_bundle`, if given.
pub fn certificate_verifier(
    ca_bundle: Option<&Path>,
    verify: bool,
    provider: Arc<CryptoProvider>,
) -> Result<Arc<dyn ServerCertVerifier>> {
    let roots = extra_roots(ca_bundle)?;
    if verify {
        system_verifier(roots, provider)
    } else {
        tracing::warn!("TLS certificate verification is disabled");
        Ok(Arc::new(AcceptAny))
    }
}

/// The certificates of the `ca_bundle` file, none without one.
fn extra_roots(ca_bundle: Option<&Path>) -> Result<Vec<CertificateDer<'static>>> {
    let Some(path) = ca_bundle else {
        return Ok(Vec::new());
    };
    // Construction-time only and small: read synchronously.
    let pem = std::fs::read(path)
        .map_err(|e| Error::invalid_input(format!("cannot read ca_bundle {path:?}: {e}")))?;
    let certs = CertificateDer::pem_slice_iter(&pem)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| Error::invalid_input(format!("invalid ca_bundle {path:?}: {e}")))?;
    if certs.is_empty() {
        return Err(Error::invalid_input(format!(
            "ca_bundle {path:?} contains no certificates"
        )));
    }
    Ok(certs)
}

/// The system's verifier, with `roots` trusted as well.
fn platform_verifier(
    roots: Vec<CertificateDer<'static>>,
    provider: Arc<CryptoProvider>,
) -> Result<Verifier> {
    if roots.is_empty() {
        return Verifier::new(provider).map_err(build_failed);
    }
    // The systems on which the verifier takes extra roots.
    #[cfg(any(all(unix, not(target_os = "android")), target_os = "windows"))]
    return Verifier::new_with_extra_roots(roots, provider).map_err(build_failed);
    #[cfg(not(any(all(unix, not(target_os = "android")), target_os = "windows")))]
    return Err(build_failed("ca_bundle is not supported on this system"));
}

/// The verifier of a client that verifies: the system's, and on systems that
/// may accept a name in the subject's CN field, [`BySubjectAltName`] over it.
fn system_verifier(
    roots: Vec<CertificateDer<'static>>,
    provider: Arc<CryptoProvider>,
) -> Result<Arc<dyn ServerCertVerifier>> {
    let system = platform_verifier(roots, provider)?;
    // Windows falls back to the CN field of a certificate without
    // alternative names, as macOS did before 10.15. Elsewhere the verifier
    // is webpki, which makes this very check itself.
    Ok(if cfg!(any(windows, target_vendor = "apple")) {
        Arc::new(BySubjectAltName(system))
    } else {
        Arc::new(system)
    })
}

/// What `V` accepts, provided that a subjectAltName entry matches the host:
/// RFC 9110, 4.3.4: "A reference identity of type CN-ID MUST NOT be used by
/// clients."
#[derive(Debug)]
pub(super) struct BySubjectAltName<V>(pub(super) V);

impl<V: ServerCertVerifier> ServerCertVerifier for BySubjectAltName<V> {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let verified = self.0.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        )?;
        verify_server_name(&ParsedCertificate::try_from(end_entity)?, server_name)?;
        Ok(verified)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

impl Tls {
    /// Set up for `cfg`. Reads the `ca_bundle` file, if configured.
    pub(crate) fn new(cfg: &HttpConfig) -> Result<Self> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verifier =
            certificate_verifier(cfg.ca_bundle.as_deref(), cfg.tls_verify, provider.clone())?;
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(build_failed)?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        config.alpn_protocols = match (cfg.http2, cfg.http2_prior_knowledge) {
            (false, _) => vec![HTTP11.to_vec()],
            (true, true) => vec![H2.to_vec()],
            (true, false) => vec![H2.to_vec(), HTTP11.to_vec()],
        };
        // A clone shares the session store: resumption works across both.
        let mut http1 = config.clone();
        http1.alpn_protocols = vec![HTTP11.to_vec()];
        let mut bare = config.clone();
        bare.alpn_protocols = Vec::new();
        Ok(Tls {
            bare: Arc::new(bare),
            offered: Arc::new(config),
            http1: Arc::new(http1),
        })
    }

    /// The handshake with a proxy, verified against the proxy's own name.
    /// `tunnel`: it will be asked for one (over HTTP/1.1, with no protocol
    /// offered), else requests are sent to it, in what it selects of what an
    /// origin would be offered. Returns whether it selected HTTP/2.
    pub(crate) async fn handshake_proxy(
        &self,
        host: &Host<&str>,
        stream: Box<dyn Stream>,
        tunnel: bool,
        http1_only: bool,
    ) -> io::Result<(Box<dyn Stream>, bool)> {
        let config = match (tunnel, http1_only) {
            (true, _) => &self.bare,
            (false, true) => &self.http1,
            (false, false) => &self.offered,
        };
        let tls = connect(config, host, stream).await?;
        let selected_h2 = tls.get_ref().1.alpn_protocol() == Some(H2);
        Ok((Box::new(tls), selected_h2))
    }

    /// The client handshake with `host` (the URL's, never an address it
    /// resolved to) over `stream`. Returns the TLS stream and whether the
    /// server selected HTTP/2. An IP literal is checked against the
    /// certificate as an address and sends no SNI.
    pub(crate) async fn handshake(
        &self,
        host: &Host<&str>,
        stream: Box<dyn Stream>,
        http1_only: bool,
    ) -> io::Result<(Box<dyn Stream>, bool)> {
        let config = if http1_only {
            &self.http1
        } else {
            &self.offered
        };
        let tls = connect(config, host, stream).await?;
        let selected_h2 = tls.get_ref().1.alpn_protocol() == Some(H2);
        Ok((Box::new(tls), selected_h2))
    }
}

async fn connect(
    config: &Arc<ClientConfig>,
    host: &Host<&str>,
    stream: Box<dyn Stream>,
) -> io::Result<tokio_rustls::client::TlsStream<Box<dyn Stream>>> {
    let name = match host {
        Host::Domain(name) => ServerName::try_from((*name).to_owned())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?,
        Host::Ipv4(ip) => ServerName::IpAddress((*ip).into()),
        Host::Ipv6(ip) => ServerName::IpAddress((*ip).into()),
    };
    TlsConnector::from(config.clone())
        .connect(name, stream)
        .await
}

/// `tls_verify=false`: any certificate, any name, any signature, as before.
#[derive(Debug)]
pub(super) struct AcceptAny;

impl ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        use SignatureScheme as S;
        vec![
            S::RSA_PKCS1_SHA1,
            S::ECDSA_SHA1_Legacy,
            S::RSA_PKCS1_SHA256,
            S::ECDSA_NISTP256_SHA256,
            S::RSA_PKCS1_SHA384,
            S::ECDSA_NISTP384_SHA384,
            S::RSA_PKCS1_SHA512,
            S::ECDSA_NISTP521_SHA512,
            S::RSA_PSS_SHA256,
            S::RSA_PSS_SHA384,
            S::RSA_PSS_SHA512,
            S::ED25519,
            S::ED448,
        ]
    }
}
