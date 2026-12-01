//! What an account signs in with: the secret behind its [`Auth`], and the
//! checks that settings and secret need before a login is tried.
//!
//! Every driver goes through here, so a new sign-in method (an API token,
//! an OAuth 2.0 grant) is added once, in [`resolve`] and [`kept`].

use std::borrow::Cow;

use fluxmail_proto::{AccountId, Auth, Endpoint};

use crate::engine::authorize::resolve_token;
use crate::shared::Shared;
use crate::{AuthError, AuthErrorKind, Credential, Error, SecretSlot, TokenPurpose};

/// A login secret, borrowed when supplied directly and owned otherwise.
pub(crate) enum Secret<'a> {
    /// A password or app password.
    Password(Cow<'a, str>),
    /// A static API token or an OAuth 2.0 access token.
    Bearer(Cow<'a, str>),
}

impl Secret<'_> {
    /// The credential a connector logs in with.
    pub(crate) fn credential(&self) -> Credential<'_> {
        match self {
            Self::Password(password) => Credential::Password(password),
            Self::Bearer(token) => Credential::Bearer(token),
        }
    }
}

/// The secret to sign `account` in with, as `auth` says. `supplied` is a
/// secret just given and not kept yet (an account being configured); it
/// wins over the stored one.
pub(crate) fn resolve<'a>(
    shared: &Shared,
    account: AccountId,
    auth: Auth,
    supplied: Option<&'a str>,
) -> Result<Secret<'a>, Error> {
    resolve_for(shared, account, auth, supplied, TokenPurpose::Mail)
}

/// Resolves a credential for a particular OAuth resource.
pub(crate) fn resolve_for<'a>(
    shared: &Shared,
    account: AccountId,
    auth: Auth,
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
            if auth == Auth::Token {
                validate_token(&value)?;
                Ok(Secret::Bearer(value))
            } else {
                Ok(Secret::Password(value))
            }
        }
        Auth::OAuth2(provider) => {
            reject_oauth_secret(supplied)?;
            resolve_token(shared, account, provider, purpose)
                .map(|token| Secret::Bearer(Cow::Owned(token)))
        }
    }
}

/// The secret to keep in the secret store for `auth`, of the `secret` that
/// came with the settings; `None` when `auth` keeps none there.
pub(crate) fn kept(auth: Auth, secret: Option<&str>) -> Result<Option<&str>, Error> {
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

/// A server host is one token and its port a real one.
pub(crate) fn check_endpoint(endpoint: &Endpoint) -> Result<(), Error> {
    if endpoint.host.is_empty()
        || endpoint
            .host
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(Error::InvalidHost);
    }
    if endpoint.port == 0 {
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
