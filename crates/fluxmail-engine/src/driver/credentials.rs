//! What an account signs in with: the secret behind its [`Auth`], and the
//! checks that settings and secret need before a login is tried.
//!
//! Every driver goes through here, so a new sign-in method (an API token,
//! an OAuth 2.0 grant) is added once, in [`resolve`] and [`kept`].

use std::borrow::Cow;

use fluxmail_proto::{AccountId, Auth, Endpoint};

use crate::shared::Shared;
use crate::{Credential, Error, SecretSlot};

/// The secret of one login: owned when it came from the secret store,
/// borrowed when it was just given. Token and OAuth 2.0 sign-in add a
/// `Bearer` variant here and offer it from [`resolve`].
pub(crate) enum Secret<'a> {
    /// A password or app password.
    Password(Cow<'a, str>),
}

impl Secret<'_> {
    /// The credential a connector logs in with.
    pub(crate) fn credential(&self) -> Credential<'_> {
        match self {
            Self::Password(password) => Credential::Password(password),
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
    match auth {
        Auth::Password => match supplied {
            Some(password) => Ok(Secret::Password(Cow::Borrowed(password))),
            None => shared
                .secrets
                .get(SecretSlot::Password(account))?
                .map(|password| Secret::Password(Cow::Owned(password)))
                .ok_or(Error::PasswordMissing(account)),
        },
        Auth::Token => Err(Error::Pending("token sign-in")),
        Auth::OAuth2(_) => Err(Error::Pending("OAuth 2.0 sign-in")),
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
        Auth::Token => Err(Error::Pending("token sign-in")),
        Auth::OAuth2(_) => Err(Error::Pending("OAuth 2.0 sign-in")),
    }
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
