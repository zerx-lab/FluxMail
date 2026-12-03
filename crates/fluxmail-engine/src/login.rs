use std::fmt;

use crate::{RemoteError, RemoteErrorKind};

/// What a connector logs in with: the login name and the secret that proves
/// it. Borrowed from the engine's secret store for the length of one call.
#[derive(Clone, Copy)]
pub struct Login<'a> {
    pub username: &'a str,
    pub credential: Credential<'a>,
}

/// The secret half of a [`Login`].
#[derive(Clone, Copy)]
pub enum Credential<'a> {
    /// A password or app password (SASL PLAIN / LOGIN, HTTP Basic).
    Password(&'a str),
    /// An OAuth 2.0 access token or a static API token (SASL XOAUTH2 /
    /// OAUTHBEARER, HTTP bearer).
    Bearer(&'a str),
    /// A TLS client certificate: presented in the handshake, and named by
    /// SASL `EXTERNAL` on the mail protocols. No password is sent.
    ClientCertificate(ClientCertificate<'a>),
}

impl Credential<'_> {
    /// Refuses a credential that must not cross a connection that is not
    /// encrypted: an access token is never sent in the clear, and a client
    /// certificate is a TLS handshake. A password may, as a person who chose
    /// an unencrypted connection by hand accepts that.
    pub fn require_encryption(&self, encrypted: bool) -> Result<(), RemoteError> {
        if encrypted {
            return Ok(());
        }
        let message = match self {
            Self::Password(_) => return Ok(()),
            Self::Bearer(_) => "an access token is never sent over an unencrypted connection",
            Self::ClientCertificate(_) => "a TLS client certificate needs an encrypted connection",
        };
        Err(RemoteError::new(RemoteErrorKind::Unsupported, message))
    }
}

/// A certificate and the private key that proves it is the client's.
#[derive(Clone, Copy)]
pub struct ClientCertificate<'a> {
    /// The end-entity certificate followed by its chain, each DER,
    /// concatenated.
    pub certificates: &'a [u8],
    /// The private key, PEM (PKCS #8).
    pub private_key: &'a str,
}

// Neither type prints its secret: logs and panics must not leak it.
impl fmt::Debug for Login<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Login")
            .field("username", &self.username)
            .field("credential", &self.credential)
            .finish()
    }
}

impl fmt::Debug for Credential<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Password(_) => f.write_str("Password(<redacted>)"),
            Self::Bearer(_) => f.write_str("Bearer(<redacted>)"),
            Self::ClientCertificate(_) => f.write_str("ClientCertificate(<redacted>)"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_never_shows_the_secret() {
        let password = Login {
            username: "ada@example.com",
            credential: Credential::Password("hunter2"),
        };
        let bearer = Login {
            username: "ada@example.com",
            credential: Credential::Bearer("ya29.token"),
        };
        let shown = format!("{password:?} {bearer:?}");
        assert!(shown.contains("ada@example.com"));
        assert!(!shown.contains("hunter2"));
        assert!(!shown.contains("ya29.token"));
    }

    #[test]
    fn only_a_password_may_cross_an_unencrypted_connection() {
        let certificate = ClientCertificate {
            certificates: b"",
            private_key: "",
        };
        assert!(
            Credential::Password("hunter2")
                .require_encryption(false)
                .is_ok()
        );
        for credential in [
            Credential::Bearer("ya29.token"),
            Credential::ClientCertificate(certificate),
        ] {
            let error = credential.require_encryption(false).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Unsupported);
            assert!(credential.require_encryption(true).is_ok());
        }
    }
}
