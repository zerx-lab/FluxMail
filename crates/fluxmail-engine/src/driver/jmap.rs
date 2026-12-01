//! The JMAP driver seam: an account whose mail lives behind a JMAP server
//! (see [`Placement::Direct`](super::Placement)).
//!
//! Not implemented yet: the functions below are where it plugs in, with the
//! signatures [`super`] calls them by.

use fluxmail_proto::{AccountId, JmapSettings};

use super::Driver;
use crate::Error;
use crate::shared::{Ctx, Shared};

/// Opens a session with the account's JMAP server.
pub(super) fn connect(_ctx: &Ctx<'_>, _settings: &JmapSettings) -> Result<Box<dyn Driver>, Error> {
    Err(unsupported())
}

/// See [`super::validate`].
pub(super) fn validate<'a>(
    _settings: &'a JmapSettings,
    _secret: Option<&'a str>,
) -> Result<Option<&'a str>, Error> {
    Err(unsupported())
}

/// See [`super::verify`].
pub(super) fn verify(
    _shared: &Shared,
    _account: AccountId,
    _settings: &JmapSettings,
    _supplied: Option<&str>,
) -> Result<(), Error> {
    Err(unsupported())
}

fn unsupported() -> Error {
    Error::Pending("JMAP accounts")
}
