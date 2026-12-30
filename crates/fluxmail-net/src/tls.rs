//! Deciding whom a client trusts: the verifier behind every connection, the
//! error a refused certificate carries, and the client's own identity.

use std::fmt;
use std::io;
use std::sync::Arc;

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{
    AlertDescription, CertificateError, ClientConfig, DigitallySignedStruct, Error, OtherError,
    SignatureScheme,
};

use crate::revocation::{Refusal, Revocation};
use crate::{ConnectError, cert};

/// Why a server's certificate was refused, and which one it was: the
/// fingerprint is what a person pins to trust it.
#[derive(Debug)]
pub struct UntrustedCertificate {
    /// SHA-256 of the server's own (leaf) certificate; uppercase hex.
    pub sha256: String,
    /// What the verifier found wrong.
    pub reason: String,
    /// Whether the certificate chains to a trusted root and was revoked by
    /// its issuer: the one refusal that a pin, not a new authority, answers.
    pub revoked: bool,
}

impl fmt::Display for UntrustedCertificate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.revoked {
            write!(
                f,
                "the server's certificate has been revoked by its issuer (SHA-256 {}): {}",
                self.sha256, self.reason
            )
        } else {
            write!(
                f,
                "the server's certificate is not trusted (SHA-256 {}): {}",
                self.sha256, self.reason
            )
        }
    }
}

impl std::error::Error for UntrustedCertificate {}

/// The refusal inside an I/O error raised by a TLS handshake, if that is
/// what it is.
pub fn untrusted(error: &io::Error) -> Option<&UntrustedCertificate> {
    untrusted_in(error.get_ref()?.downcast_ref::<Error>()?)
}

/// What to say when the handshake inside `error` failed because the server
/// and FluxMail have no TLS version or cipher suite in common: unlike an
/// outage, waiting does not mend it. `None` for any other failure.
pub fn incompatible(error: &io::Error) -> Option<String> {
    let error = error.get_ref()?.downcast_ref::<Error>()?;
    // What the handshake found itself, and what a server says when it finds
    // nothing it can use in the client's offer.
    let none_in_common = matches!(
        error,
        Error::PeerIncompatible(_)
            | Error::AlertReceived(
                AlertDescription::HandshakeFailure
                    | AlertDescription::ProtocolVersion
                    | AlertDescription::InsufficientSecurity
            )
    );
    none_in_common.then(|| {
        format!(
            "the server and FluxMail share no TLS version or cipher suite, most likely because \
             the server's TLS is too old (FluxMail needs TLS 1.2 or 1.3 with ECDHE and AES-GCM \
             or ChaCha20): {error}"
        )
    })
}

/// The refusal inside a TLS error.
pub fn untrusted_in(error: &Error) -> Option<&UntrustedCertificate> {
    let Error::InvalidCertificate(CertificateError::Other(OtherError(other))) = error else {
        return None;
    };
    other.downcast_ref::<UntrustedCertificate>()
}

fn refusal(digest: &[u8; 32], reason: String, revoked: bool) -> Error {
    Error::InvalidCertificate(CertificateError::Other(OtherError(Arc::new(
        UntrustedCertificate {
            sha256: cert::hex(digest),
            reason,
            revoked,
        },
    ))))
}

/// The certificates a person trusts for one `host:port`, however they were
/// issued.
#[derive(Debug, Default, Clone)]
pub(crate) struct PinSet {
    /// SHA-256 of a leaf certificate's DER encoding.
    pub(crate) certificates: Vec<[u8; 32]>,
    /// SHA-256 of a leaf certificate's `SubjectPublicKeyInfo`: the key,
    /// whatever certificate carries it.
    pub(crate) keys: Vec<[u8; 32]>,
}

impl PinSet {
    fn accepts(&self, leaf: &[u8], digest: &[u8; 32]) -> bool {
        self.certificates.contains(digest)
            || (!self.keys.is_empty()
                && cert::spki_sha256(leaf).is_some_and(|key| self.keys.contains(&key)))
    }
}

/// The trust anchors plus the certificates that may stand in for them.
#[derive(Debug)]
pub(crate) struct Verifier {
    pub(crate) inner: Arc<WebPkiServerVerifier>,
    /// The leaf certificates, or keys, the person pinned for this
    /// `host:port`. One is accepted whatever its chain, name, dates or
    /// revocation say; the handshake signature is still checked against its
    /// key.
    pub(crate) pins: PinSet,
    /// Revocation checks of a chain that verified; `None` switches them off.
    pub(crate) revocation: Option<Revocation>,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let digest = cert::sha256(end_entity.as_ref());
        if self.pins.accepts(end_entity.as_ref(), &digest) {
            return Ok(ServerCertVerified::assertion());
        }
        self.inner
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
            .map_err(|error| match error {
                Error::InvalidCertificate(reason) => refusal(&digest, format!("{reason:?}"), false),
                other => other,
            })?;
        if let Some(revocation) = &self.revocation {
            revocation
                .check(end_entity, intermediates, server_name, ocsp_response, now)
                .map_err(|refused| match refused {
                    Refusal::Revoked(by) => {
                        refusal(&digest, format!("revoked according to {by}"), true)
                    }
                    Refusal::Other(Error::InvalidCertificate(reason)) => {
                        refusal(&digest, format!("{reason:?}"), false)
                    }
                    Refusal::Other(other) => other,
                })?;
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// Completes a handshake with any certificate so that what the server
/// presents can be read. A connection made with it carries no data: the
/// caller reads the chain and closes.
#[derive(Debug)]
pub(crate) struct Inspector(pub(crate) WebPkiSupportedAlgorithms);

impl ServerCertVerifier for Inspector {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

/// A certificate chain and its private key, to prove the client's identity
/// during the TLS handshake.
pub struct ClientIdentity {
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    /// SHA-256 of the chain's DER encodings, which names the identity in
    /// the TLS configurations kept for reuse.
    id: [u8; 32],
}

impl ClientIdentity {
    /// `certificates` is the end-entity certificate followed by its chain,
    /// each DER, concatenated; `private_key` is PEM (PKCS #8, PKCS #1 or
    /// SEC1).
    pub fn from_parts(certificates: &[u8], private_key: &str) -> Result<Self, ConnectError> {
        let chain: Vec<_> = cert::split_der(certificates)
            .map_err(|error| ConnectError::Identity(error.to_string()))?
            .into_iter()
            .map(|der| CertificateDer::from(der.to_vec()))
            .collect();
        if chain.is_empty() {
            return Err(ConnectError::Identity("no certificate".to_owned()));
        }
        let key = PrivateKeyDer::from_pem_slice(private_key.as_bytes())
            .map_err(|error| ConnectError::Identity(format!("unreadable private key: {error}")))?;
        Ok(Self {
            chain,
            key,
            id: cert::sha256(certificates),
        })
    }

    pub(crate) fn id(&self) -> [u8; 32] {
        self.id
    }
}

impl Clone for ClientIdentity {
    fn clone(&self) -> Self {
        Self {
            chain: self.chain.clone(),
            key: self.key.clone_key(),
            id: self.id,
        }
    }
}

// The key must not show up in logs.
impl fmt::Debug for ClientIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientIdentity")
            .field("certificates", &self.chain.len())
            .field("key", &"<redacted>")
            .finish()
    }
}

/// A TLS client configuration: how servers are verified and which identity
/// the client offers. Connections made from clones of it share one TLS
/// session store, so a later connection to a server can resume an earlier
/// session instead of starting a full handshake.
#[derive(Clone)]
pub struct TlsConfig(pub(crate) Arc<ClientConfig>);

impl TlsConfig {
    /// Whether `other` is the same configuration, with the same session
    /// store.
    pub fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for TlsConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsConfig").finish_non_exhaustive()
    }
}

/// TLS 1.2 and 1.3 with `provider`, `verifier` and `identity`.
pub(crate) fn config(
    provider: &Arc<CryptoProvider>,
    verifier: Arc<dyn ServerCertVerifier>,
    identity: Option<&ClientIdentity>,
) -> Result<TlsConfig, ConnectError> {
    let builder = ClientConfig::builder_with_provider(Arc::clone(provider))
        .with_safe_default_protocol_versions()
        .map_err(ConnectError::TlsConfig)?
        .dangerous()
        .with_custom_certificate_verifier(verifier);
    let config = match identity {
        Some(identity) => builder
            .with_client_auth_cert(identity.chain.clone(), identity.key.clone_key())
            .map_err(ConnectError::TlsConfig)?,
        None => builder.with_no_client_auth(),
    };
    Ok(TlsConfig(Arc::new(config)))
}
