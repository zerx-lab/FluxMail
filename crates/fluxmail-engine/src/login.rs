use std::fmt;

use fluxmail_proto::OAuthSasl;

use crate::{RemoteError, RemoteErrorKind};

/// Whether a credential may be presented to a parsed target origin.
/// Connectors compare their canonical schemes and hosts and provide the
/// effective ports, including defaults. Every part of the origin must agree.
pub fn credential_origin_allowed(
    same_scheme: bool,
    same_host: bool,
    configured_port: u16,
    target_port: u16,
) -> bool {
    same_scheme && same_host && configured_port == target_port
}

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
    /// OAUTHBEARER, HTTP bearer). A mail protocol tries the mechanisms in its
    /// own order (see [`BearerMechanism`]).
    Bearer(&'a str),
    /// An OAuth 2.0 access token of a provider that names how mail servers
    /// take it. HTTP protocols send it like a [`Credential::Bearer`].
    OAuth {
        token: &'a str,
        /// What the provider asks for; [`OAuthSasl::Auto`] is
        /// [`Credential::Bearer`].
        sasl: OAuthSasl,
    },
    /// A TLS client certificate: presented in the handshake, and named by
    /// SASL `EXTERNAL` on the mail protocols. No password is sent.
    ClientCertificate(ClientCertificate<'a>),
}

/// A SASL mechanism an access token goes by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BearerMechanism {
    /// `XOAUTH2`, which Google, Microsoft and Yahoo defined.
    XOAuth2,
    /// `OAUTHBEARER` (RFC 7628).
    OAuthBearer,
}

impl BearerMechanism {
    /// The order a protocol that prefers `OAUTHBEARER` tries them in.
    pub const OAUTHBEARER_FIRST: &'static [Self] = &[Self::OAuthBearer, Self::XOAuth2];
    /// The order a protocol that prefers `XOAUTH2` tries them in.
    pub const XOAUTH2_FIRST: &'static [Self] = &[Self::XOAuth2, Self::OAuthBearer];

    /// The name the server announces it by.
    pub const fn name(self) -> &'static str {
        match self {
            Self::XOAuth2 => "XOAUTH2",
            Self::OAuthBearer => "OAUTHBEARER",
        }
    }
}

impl<'a> Credential<'a> {
    /// The access or API token, for a protocol that sends it as an HTTP
    /// bearer token; `None` for a password or a certificate.
    pub fn bearer(&self) -> Option<&'a str> {
        match *self {
            Self::Bearer(token) | Self::OAuth { token, .. } => Some(token),
            Self::Password(_) | Self::ClientCertificate(_) => None,
        }
    }

    /// The mechanisms a mail protocol may present the token with, in the
    /// order to try them; empty for a credential that is not a token. A
    /// provider that names its mechanism ([`Credential::OAuth`]) gets that one
    /// alone, else the protocol's own order, `habit`
    /// ([`BearerMechanism::OAUTHBEARER_FIRST`] or
    /// [`BearerMechanism::XOAUTH2_FIRST`]).
    pub fn bearer_mechanisms(
        &self,
        habit: &'static [BearerMechanism],
    ) -> &'static [BearerMechanism] {
        match self {
            Self::Bearer(_) => habit,
            Self::OAuth { sasl, .. } => match sasl {
                OAuthSasl::Auto => habit,
                OAuthSasl::XOAuth2 => &[BearerMechanism::XOAuth2],
                OAuthSasl::OAuthBearer => &[BearerMechanism::OAuthBearer],
            },
            Self::Password(_) | Self::ClientCertificate(_) => &[],
        }
    }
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
            Self::Bearer(_) | Self::OAuth { .. } => {
                "an access token is never sent over an unencrypted connection"
            }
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
            Self::OAuth { sasl, .. } => write!(f, "OAuth(<redacted>, {sasl:?})"),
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
    fn a_named_mechanism_replaces_the_protocols_order() {
        let habit = BearerMechanism::XOAUTH2_FIRST;
        let named = |sasl| Credential::OAuth { token: "t", sasl };
        assert_eq!(Credential::Bearer("t").bearer_mechanisms(habit), habit);
        assert_eq!(named(OAuthSasl::Auto).bearer_mechanisms(habit), habit);
        assert_eq!(
            named(OAuthSasl::OAuthBearer).bearer_mechanisms(habit),
            [BearerMechanism::OAuthBearer]
        );
        assert_eq!(
            named(OAuthSasl::XOAuth2).bearer_mechanisms(BearerMechanism::OAUTHBEARER_FIRST),
            [BearerMechanism::XOAuth2]
        );
        assert!(
            Credential::Password("p")
                .bearer_mechanisms(habit)
                .is_empty()
        );
        assert_eq!(named(OAuthSasl::XOAuth2).bearer(), Some("t"));
        assert_eq!(Credential::Password("p").bearer(), None);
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
            Credential::OAuth {
                token: "ya29.token",
                sasl: OAuthSasl::OAuthBearer,
            },
            Credential::ClientCertificate(certificate),
        ] {
            let error = credential.require_encryption(false).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Unsupported);
            assert!(credential.require_encryption(true).is_ok());
        }
    }
}
