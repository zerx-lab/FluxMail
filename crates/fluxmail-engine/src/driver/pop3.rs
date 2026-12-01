//! The POP3 driver seam: an account whose mail is downloaded over POP3 and
//! kept in local folders (see [`Placement::Local`](super::Placement)).
//!
//! Not implemented yet: the functions below are where it plugs in, with the
//! signatures [`super`] calls them by.

use fluxmail_proto::{AccountId, Pop3Settings};

use super::Driver;
use crate::Error;
use crate::shared::{Ctx, Shared};

/// Logs in to the account's POP3 server.
pub(super) fn connect(_ctx: &Ctx<'_>, _settings: &Pop3Settings) -> Result<Box<dyn Driver>, Error> {
    Err(unsupported())
}

/// See [`super::validate`].
pub(super) fn validate<'a>(
    _settings: &'a Pop3Settings,
    _secret: Option<&'a str>,
) -> Result<Option<&'a str>, Error> {
    Err(unsupported())
}

/// See [`super::verify`].
pub(super) fn verify(
    _shared: &Shared,
    _account: AccountId,
    _settings: &Pop3Settings,
    _supplied: Option<&str>,
) -> Result<(), Error> {
    Err(unsupported())
}

fn unsupported() -> Error {
    Error::Pending("POP3 accounts")
}
