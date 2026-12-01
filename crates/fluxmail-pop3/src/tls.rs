//! TLS over rustls with the pure-Rust `ring` provider.

use std::net::TcpStream;
use std::sync::Arc;

use fluxmail_engine::RemoteError;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

use crate::error::no_connection;

/// A client configuration, or why none could be built. Building cannot fail
/// with the providers and protocol versions compiled in; the error is kept
/// instead of panicking so that it would surface as a failed connect.
pub(crate) type Config = Result<Arc<ClientConfig>, rustls::Error>;

/// The configuration for connecting to public mail servers: certificates
/// are verified against the Mozilla root set shipped in `webpki-roots`.
pub(crate) fn web_config() -> Config {
    config(RootCertStore::from_iter(
        webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
    ))
}

/// A configuration that trusts exactly `roots`, TLS 1.2 and 1.3, no client
/// certificate.
pub(crate) fn config(roots: RootCertStore) -> Config {
    // The provider is named, not left to the process default: another
    // dependency may enable a second one, and rustls then refuses to pick.
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Starts a TLS session with `host` over `tcp`: SNI and the certificate
/// check use `host`. The handshake runs on the first read or write.
pub(crate) fn connect(
    config: &Config,
    host: &str,
    tcp: TcpStream,
) -> Result<StreamOwned<ClientConnection, TcpStream>, RemoteError> {
    let config = config
        .as_ref()
        .map_err(|error| no_connection(format!("TLS is unavailable: {error}")))?;
    let name = ServerName::try_from(host.to_owned())
        .map_err(|_| no_connection(format!("{host:?} is not a valid server name")))?;
    let connection = ClientConnection::new(Arc::clone(config), name)
        .map_err(|error| no_connection(format!("TLS setup failed: {error}")))?;
    Ok(StreamOwned::new(connection, tcp))
}
