//! TLS 1.3 identities and QUIC transport settings.
//!
//! The server generates a self-signed certificate at startup and advertises its SHA-256 in
//! `CS_SYSTEMINFO`; the client accepts exactly that certificate (no CA, no host name check).

use std::sync::Arc;
use std::time::Duration;

use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{IdleTimeout, TransportConfig, VarInt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};

use crate::{ALPN, QuicDlError};

/// TLS server name / certificate subject (not checked; the certificate is pinned).
pub(crate) const SERVER_NAME: &str = "etgold-quicdl";
/// A connection with no traffic for this long is closed.
const IDLE_TIMEOUT: Duration = Duration::from_secs(20);
/// Client keep-alive while the server is between chunks (rate limiting).
const KEEP_ALIVE: Duration = Duration::from_secs(5);
/// Per-connection send buffer on the server (40 MB/s at 100 ms RTT, bounded memory).
const SERVER_SEND_WINDOW: u64 = 4 * 1024 * 1024;
/// Client receive windows (stream / connection).
const CLIENT_STREAM_WINDOW: u32 = 8 * 1024 * 1024;
const CLIENT_CONNECTION_WINDOW: u32 = 16 * 1024 * 1024;
/// Concurrent file requests per connection.
const MAX_STREAMS: u32 = 4;

/// The server's certificate, private key and certificate fingerprint.
pub(crate) struct ServerIdentity {
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
    pub(crate) fingerprint: [u8; 32],
}

/// SHA-256 of a DER certificate.
pub(crate) fn fingerprint(cert: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(&Sha256::digest(cert));
    out
}

// Ephemeral self-signed P-256 cert pinned by SHA-256; keep the `ring` provider.
#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn tls_error(err: impl std::fmt::Display) -> QuicDlError {
    QuicDlError::Connection(format!("TLS setup: {err}"))
}

/// A fresh self-signed certificate (ECDSA P-256).
pub(crate) fn generate_identity() -> Result<ServerIdentity, QuicDlError> {
    let certified =
        rcgen::generate_simple_self_signed(vec![SERVER_NAME.to_owned()]).map_err(tls_error)?;
    let cert = certified.cert.der().clone();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        certified.signing_key.serialize_der(),
    ));
    Ok(ServerIdentity {
        fingerprint: fingerprint(cert.as_ref()),
        cert,
        key,
    })
}

fn transport(server: bool) -> Result<TransportConfig, QuicDlError> {
    let mut transport = TransportConfig::default();
    transport
        .max_idle_timeout(Some(
            IdleTimeout::try_from(IDLE_TIMEOUT).map_err(tls_error)?,
        ))
        .max_concurrent_uni_streams(VarInt::from_u32(0))
        .datagram_receive_buffer_size(None);
    if server {
        transport
            .max_concurrent_bidi_streams(VarInt::from_u32(MAX_STREAMS))
            .send_window(SERVER_SEND_WINDOW);
    } else {
        transport
            .max_concurrent_bidi_streams(VarInt::from_u32(0))
            .keep_alive_interval(Some(KEEP_ALIVE))
            .stream_receive_window(VarInt::from_u32(CLIENT_STREAM_WINDOW))
            .receive_window(VarInt::from_u32(CLIENT_CONNECTION_WINDOW));
    }
    Ok(transport)
}

/// QUIC server configuration for `identity`.
pub(crate) fn server_config(identity: &ServerIdentity) -> Result<quinn::ServerConfig, QuicDlError> {
    let mut tls = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(tls_error)?
        .with_no_client_auth()
        .with_single_cert(vec![identity.cert.clone()], identity.key.clone_key())
        .map_err(tls_error)?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let crypto = QuicServerConfig::try_from(tls).map_err(tls_error)?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    config
        .transport_config(Arc::new(transport(true)?))
        .migration(false);
    Ok(config)
}

/// QUIC client configuration that only trusts the certificate with `fingerprint`.
pub(crate) fn client_config(fingerprint: &[u8; 32]) -> Result<quinn::ClientConfig, QuicDlError> {
    let provider = provider();
    let verifier = Arc::new(PinnedCertificate {
        fingerprint: *fingerprint,
        provider: Arc::clone(&provider),
    });
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(tls_error)?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let crypto = QuicClientConfig::try_from(tls).map_err(tls_error)?;
    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
    config.transport_config(Arc::new(transport(false)?));
    Ok(config)
}

/// Accepts only the server certificate advertised in `CS_SYSTEMINFO`.
#[derive(Debug)]
struct PinnedCertificate {
    fingerprint: [u8; 32],
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedCertificate {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if fingerprint(end_entity.as_ref()) == self.fingerprint {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
