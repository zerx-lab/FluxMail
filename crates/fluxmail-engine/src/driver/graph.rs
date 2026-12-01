//! Microsoft Graph accounts sign in with the Microsoft Graph OAuth scopes.

use fluxmail_proto::{AccountId, ServerSettings};

use super::credentials;
use super::store::StoreDriver;
use super::{Driver, Placement};
use crate::shared::{Ctx, Shared};
use crate::{Error, Login, StoreSession, TokenPurpose};

/// Opens the account's worker session.
pub(super) fn connect(ctx: &Ctx<'_>) -> Result<Box<dyn Driver>, Error> {
    let session = open(ctx.shared, ctx.account, None)?;
    Ok(Box::new(StoreDriver::new(
        session,
        Placement::Pending,
        None,
    )))
}

/// Checks which credential is kept before sign-in.
pub(super) fn validate(secret: Option<&str>) -> Result<Option<&str>, Error> {
    credentials::kept(ServerSettings::Graph.auth(), secret)
}

/// Proves the OAuth grant works before the settings are stored.
pub(super) fn verify(
    shared: &Shared,
    account: AccountId,
    supplied: Option<&str>,
) -> Result<(), Error> {
    open(shared, account, supplied)?.close();
    Ok(())
}

fn open(
    shared: &Shared,
    account: AccountId,
    supplied: Option<&str>,
) -> Result<Box<dyn StoreSession>, Error> {
    let secret = credentials::resolve_for(
        shared,
        account,
        ServerSettings::Graph.auth(),
        supplied,
        TokenPurpose::Graph,
    )?;
    let login = Login {
        username: "",
        credential: secret.credential(),
    };
    Ok(shared.graph.connect("", &login)?)
}
