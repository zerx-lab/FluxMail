//! The Microsoft Graph driver seam: an account whose mail lives in
//! Microsoft 365 (see [`Placement::Pending`](super::Placement)).
//!
//! Not implemented yet: the functions below are where it plugs in, with the
//! signatures [`super`] calls them by.

use fluxmail_proto::AccountId;

use super::Driver;
use crate::Error;
use crate::shared::{Ctx, Shared};

/// Opens a session with Microsoft Graph for the account.
pub(super) fn connect(_ctx: &Ctx<'_>) -> Result<Box<dyn Driver>, Error> {
    Err(unsupported())
}

/// See [`super::validate`].
pub(super) fn validate(_secret: Option<&str>) -> Result<Option<&str>, Error> {
    Err(unsupported())
}

/// See [`super::verify`].
pub(super) fn verify(
    _shared: &Shared,
    _account: AccountId,
    _supplied: Option<&str>,
) -> Result<(), Error> {
    Err(unsupported())
}

fn unsupported() -> Error {
    Error::Pending("Microsoft Graph accounts")
}
