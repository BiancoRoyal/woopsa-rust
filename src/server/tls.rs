//! HTTPS serving (feature `tls`).

use std::io;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum_server::tls_rustls::{RustlsAcceptor, RustlsConfig};
use rustls::ServerConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

use super::ServerLimits;

/// Two round trips, so much less than a request may need.
const MAX_HANDSHAKE_TIME: Duration = Duration::from_secs(10);

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, error.to_string())
}

/// Serve `router` over HTTPS (TLS 1.2 and 1.3) on `listener`.
///
/// `certificate_chain_pem` starts with the server certificate, followed by
/// the intermediate certificates. Limits and how to stop it are the same as for
/// [`serve_http`](super::serve_http).
pub async fn serve_tls(
    listener: tokio::net::TcpListener,
    router: Router,
    private_key_pem: &[u8],
    certificate_chain_pem: &[u8],
) -> io::Result<()> {
    let limits = ServerLimits::default();
    serve_tls_with(
        listener,
        router,
        private_key_pem,
        certificate_chain_pem,
        &limits,
    )
    .await
}

/// [`serve_tls`] with other limits.
pub async fn serve_tls_with(
    listener: tokio::net::TcpListener,
    router: Router,
    private_key_pem: &[u8],
    certificate_chain_pem: &[u8],
    limits: &ServerLimits,
) -> io::Result<()> {
    let key = PrivateKeyDer::from_pem_slice(private_key_pem)
        .map_err(|e| invalid(format!("private key: {e}")))?;
    let chain = CertificateDer::pem_slice_iter(certificate_chain_pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| invalid(format!("certificate: {e}")))?;

    // An explicit provider keeps this independent of the process default,
    // which other crates may have set or left ambiguous.
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(invalid)?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .map_err(invalid)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];

    let tls = RustlsAcceptor::new(RustlsConfig::from_config(Arc::new(config)))
        .handshake_timeout(limits.header_timeout.min(MAX_HANDSHAKE_TIME))
        .acceptor(super::connection::Acceptor::new(limits));
    let server = axum_server::from_tcp(listener.into_std()?)?.acceptor(tls);
    let (server, _stop) = super::with_limits(server, limits);
    let router = super::routes::with_limits(router, limits);
    server.serve(router.into_make_service()).await
}

/// Generate a self-signed certificate for the given DNS names or IP addresses;
/// returns `(private_key_pem, certificate_pem)`.
///
/// Meant for tests and closed networks: clients must be given the certificate,
/// see `WoopsaClient::with_root_certificate`.
pub fn generate_self_signed_cert(names: &[&str]) -> io::Result<(String, String)> {
    let names: Vec<String> = names.iter().map(|name| (*name).to_string()).collect();
    let certified = rcgen::generate_simple_self_signed(names).map_err(invalid)?;
    Ok((certified.signing_key.serialize_pem(), certified.cert.pem()))
}
