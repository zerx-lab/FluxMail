//! Signing in with OAuth 2.0 or an API token.
//!
//! Not implemented yet. The methods below answer the two proto commands;
//! the slice that fills them in also fills in the `Token` and `OAuth2`
//! arms of `driver::credentials` (`resolve` and `kept`), which is where
//! every driver gets its [`Login`](crate::Login) from.

use fluxmail_proto::{AccountId, OAuthProvider};

use super::Engine;
use crate::Error;

impl Engine {
    /// [`Command::Authorize`](fluxmail_proto::Command::Authorize).
    pub(super) fn authorize(
        &self,
        _account: AccountId,
        _provider: OAuthProvider,
    ) -> Result<(), Error> {
        Err(Error::Pending("Authorize"))
    }

    /// [`Command::CompleteAuthorization`](fluxmail_proto::Command::CompleteAuthorization).
    pub(super) fn complete_authorization(
        &self,
        _account: AccountId,
        _redirect_url: String,
    ) -> Result<(), Error> {
        Err(Error::Pending("CompleteAuthorization"))
    }
}
