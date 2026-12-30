//! What an account signs in with: the secret behind its [`Auth`], and the
//! checks that settings and secret need before a login is tried.
//!
//! Every driver goes through here, so a new sign-in method (an API token,
//! an OAuth 2.0 grant) is added once, in [`resolve`] and [`kept`].

use std::borrow::Cow;

use fluxmail_proto::{
    AccountId, Auth, CryptoScheme, Endpoint, KeyId, KeyInfo, OAuthProvider, OAuthSasl, Security,
};

use crate::engine::authorize::{forget_token, kept_token, resolve_token};
use crate::engine::keys::secret_of;
use crate::shared::Shared;
use crate::{
    AuthError, AuthErrorKind, ClientCertificate, Credential, Error, RemoteError, RemoteErrorKind,
    SecretSlot, TokenPurpose,
};

/// A login secret, borrowed when supplied directly and owned otherwise.
pub(crate) enum Secret<'a> {
    /// A password or app password.
    Password(Cow<'a, str>),
    /// A static API token or an OAuth 2.0 access token, and how mail
    /// servers take it.
    Bearer(Cow<'a, str>, OAuthSasl),
    /// An S/MIME certificate of the key store and its private key.
    ClientCertificate {
        /// The end-entity certificate and its chain, DER, concatenated.
        certificates: Vec<u8>,
        /// PEM (PKCS #8).
        private_key: String,
    },
}

impl Secret<'_> {
    /// The credential a connector logs in with.
    pub(crate) fn credential(&self) -> Credential<'_> {
        match self {
            Self::Password(password) => Credential::Password(password),
            Self::Bearer(token, OAuthSasl::Auto) => Credential::Bearer(token),
            Self::Bearer(token, sasl) => Credential::OAuth { token, sasl: *sasl },
            Self::ClientCertificate {
                certificates,
                private_key,
            } => Credential::ClientCertificate(ClientCertificate {
                certificates,
                private_key,
            }),
        }
    }
}

/// The secret to sign `account` in with, as `auth` says. `supplied` is a
/// secret just given and not kept yet (an account being configured); it
/// wins over the stored one.
pub(crate) fn resolve<'a>(
    shared: &Shared,
    account: AccountId,
    auth: &Auth,
    supplied: Option<&'a str>,
) -> Result<Secret<'a>, Error> {
    resolve_for(shared, account, auth, supplied, TokenPurpose::Mail)
}

/// Logs `account` in to its mail server with the secret `auth` names, and
/// returns what `login` made and the secret the server took.
///
/// A provider can revoke an access token before it expires. When the server
/// rejects one kept from earlier, it is forgotten and the login tried once
/// more with a new one; a token issued just now is not at fault.
pub(crate) fn sign_in<T>(
    shared: &Shared,
    account: AccountId,
    auth: &Auth,
    login: impl Fn(Credential<'_>) -> Result<T, RemoteError>,
) -> Result<(T, Secret<'static>), Error> {
    sign_in_for(shared, account, auth, TokenPurpose::Mail, login)
}

/// Like [`sign_in`], with a token for a particular OAuth resource.
pub(crate) fn sign_in_for<T>(
    shared: &Shared,
    account: AccountId,
    auth: &Auth,
    purpose: TokenPurpose,
    login: impl Fn(Credential<'_>) -> Result<T, RemoteError>,
) -> Result<(T, Secret<'static>), Error> {
    let kept = match auth {
        Auth::OAuth2(_) => kept_token(shared, account, purpose)?,
        _ => None,
    };
    let secret = resolve_for(shared, account, auth, None, purpose)?;
    let rejected = match login(secret.credential()) {
        Ok(made) => return Ok((made, secret)),
        Err(error) => error,
    };
    match (&secret, kept) {
        (Secret::Bearer(used, _), Some(kept))
            if rejected.kind == RemoteErrorKind::Rejected && *used == kept =>
        {
            forget_token(shared, account, purpose, &kept)?;
        }
        _ => return Err(rejected.into()),
    }
    let secret = resolve_for(shared, account, auth, None, purpose)?;
    let made = login(secret.credential())?;
    Ok((made, secret))
}

/// Resolves a credential for a particular OAuth resource.
pub(crate) fn resolve_for<'a>(
    shared: &Shared,
    account: AccountId,
    auth: &Auth,
    supplied: Option<&'a str>,
    purpose: TokenPurpose,
) -> Result<Secret<'a>, Error> {
    match auth {
        Auth::Password | Auth::Token => {
            let value = match supplied {
                Some(value) => Cow::Borrowed(value),
                None => shared
                    .secrets
                    .get(SecretSlot::Password(account))?
                    .map(Cow::Owned)
                    .ok_or_else(|| match auth {
                        Auth::Token => AuthError::new(
                            AuthErrorKind::Denied,
                            format!("no API token is kept for account {account}"),
                        )
                        .into(),
                        _ => Error::PasswordMissing(account),
                    })?,
            };
            if *auth == Auth::Token {
                validate_token(&value)?;
                Ok(Secret::Bearer(value, OAuthSasl::Auto))
            } else {
                Ok(Secret::Password(value))
            }
        }
        Auth::OAuth2(provider) => {
            reject_oauth_secret(supplied)?;
            let sasl = match provider {
                OAuthProvider::Custom(custom) => custom.sasl,
                _ => OAuthSasl::Auto,
            };
            resolve_token(shared, account, provider, purpose)
                .map(|token| Secret::Bearer(Cow::Owned(token), sasl))
        }
        Auth::ClientCertificate(key) => {
            reject_certificate_secret(supplied)?;
            let (certificates, private_key) = client_certificate(shared, *key)?;
            Ok(Secret::ClientCertificate {
                certificates,
                private_key,
            })
        }
    }
}

/// Whether the key store's entry can be a TLS client certificate: only an
/// issued S/MIME certificate whose private part is held can; the others have
/// no X.509 identity or no way to prove it.
pub(crate) fn check_client_certificate(info: &KeyInfo) -> Result<(), AuthError> {
    if info.scheme != CryptoScheme::Smime || !info.secret || info.pending {
        return Err(AuthError::new(
            AuthErrorKind::Invalid,
            "a TLS client certificate must be an issued S/MIME certificate whose private key is held",
        ));
    }
    Ok(())
}

/// The certificates (the end-entity one first, each DER, concatenated) and
/// the private key (PEM) of the key store's entry `id`, to present in a TLS
/// handshake. A key protected by a passphrase signs in only while it is
/// unlocked.
pub(crate) fn client_certificate(shared: &Shared, id: KeyId) -> Result<(Vec<u8>, String), Error> {
    let held = shared.lock()?.key(id)?.ok_or(Error::KeyNotFound(id))?;
    check_client_certificate(&held.info)?;
    let private_key = secret_of(shared, &held.info)?.ok_or_else(|| {
        let message = if held.info.protected {
            format!("the key of certificate {id} is locked: unlock it to sign in")
        } else {
            format!("the private key of certificate {id} is missing from the secret store")
        };
        AuthError::new(AuthErrorKind::Denied, message)
    })?;
    Ok((held.public, private_key))
}

/// The secret to keep in the secret store for `auth`, of the `secret` that
/// came with the settings; `None` when `auth` keeps none there.
pub(crate) fn kept<'a>(auth: &Auth, secret: Option<&'a str>) -> Result<Option<&'a str>, Error> {
    match auth {
        Auth::Password => match secret {
            Some(password) if !password.is_empty() => Ok(Some(password)),
            _ => Err(Error::EmptyPassword),
        },
        Auth::Token => {
            let token = secret.ok_or(Error::EmptyToken)?;
            validate_token(token)?;
            Ok(Some(token))
        }
        Auth::OAuth2(_) => {
            reject_oauth_secret(secret)?;
            Ok(None)
        }
        Auth::ClientCertificate(_) => {
            reject_certificate_secret(secret)?;
            Ok(None)
        }
    }
}

fn validate_token(token: &str) -> Result<(), Error> {
    if token.is_empty() {
        return Err(Error::EmptyToken);
    }
    if token.bytes().any(|byte| !byte.is_ascii_graphic()) {
        return Err(AuthError::new(
            AuthErrorKind::Invalid,
            "the API token contains invalid characters",
        )
        .into());
    }
    Ok(())
}

fn reject_oauth_secret(secret: Option<&str>) -> Result<(), Error> {
    if secret.is_some() {
        return Err(AuthError::new(
            AuthErrorKind::Invalid,
            "OAuth sign-in does not accept a supplied secret",
        )
        .into());
    }
    Ok(())
}

fn reject_certificate_secret(secret: Option<&str>) -> Result<(), Error> {
    if secret.is_some() {
        return Err(AuthError::new(
            AuthErrorKind::Invalid,
            "client certificate sign-in does not accept a supplied secret",
        )
        .into());
    }
    Ok(())
}

/// A server host is one token and its port a real one.
pub(crate) fn check_endpoint(endpoint: &Endpoint) -> Result<(), Error> {
    check_server(&endpoint.host, endpoint.port)
}

/// Whether `auth` may be used over `endpoint`: an OAuth 2.0 token never
/// crosses an unencrypted connection, and a TLS client certificate needs TLS.
/// A password may, as the person configured the endpoint by hand.
pub(crate) fn check_transport(auth: &Auth, endpoint: &Endpoint) -> Result<(), Error> {
    if endpoint.security != Security::Plain {
        return Ok(());
    }
    match auth {
        Auth::OAuth2(_) | Auth::Token => Err(AuthError::new(
            AuthErrorKind::Invalid,
            "an access token is never sent over an unencrypted connection",
        )
        .into()),
        Auth::ClientCertificate(_) => Err(AuthError::new(
            AuthErrorKind::Invalid,
            "a TLS client certificate needs an encrypted connection",
        )
        .into()),
        Auth::Password => Ok(()),
    }
}

/// See [`check_endpoint`].
pub(crate) fn check_server(host: &str, port: u16) -> Result<(), Error> {
    if host.is_empty() || host.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return Err(Error::InvalidHost);
    }
    if port == 0 {
        return Err(Error::InvalidPort);
    }
    Ok(())
}

/// A login name fits a protocol line.
pub(crate) fn check_username(username: &str) -> Result<(), Error> {
    if username.trim().is_empty() || username.chars().any(char::is_control) {
        return Err(Error::InvalidUsername);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
