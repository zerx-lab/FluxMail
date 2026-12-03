//! Microsoft Graph accounts sign in with the Microsoft Graph OAuth scopes.

use fluxmail_proto::{AccountId, EmailAddress, GraphSettings};

use super::credentials;
use super::store::StoreDriver;
use super::{Driver, Placement};
use crate::shared::{Ctx, Shared};
use crate::{AddressBookSession, Error, Login, StoreSession, TokenPurpose};

/// Opens the account's worker session.
pub(super) fn connect(ctx: &Ctx<'_>, settings: &GraphSettings) -> Result<Box<dyn Driver>, Error> {
    let session = open(ctx.shared, ctx.account, settings, None)?;
    Ok(Box::new(StoreDriver::new(
        session,
        Placement::Pending,
        None,
    )))
}

/// Checks which credential is kept before sign-in.
pub(super) fn validate(secret: Option<&str>) -> Result<Option<&str>, Error> {
    credentials::kept(&GraphSettings::AUTH, secret)
}

/// Proves the OAuth grant works, and that the signed-in person may open the
/// shared mailbox when the settings name one, before the settings are
/// stored: the session's first requests read that mailbox's folders, which
/// the server refuses without access.
pub(super) fn verify(
    shared: &Shared,
    account: AccountId,
    settings: &GraphSettings,
    supplied: Option<&str>,
) -> Result<(), Error> {
    open(shared, account, settings, supplied)?.close();
    Ok(())
}

/// Opens the account's Graph contacts, in the shared mailbox when the
/// settings name one, with a token of their own: a grant made before
/// FluxMail asked for contacts cannot get one, and only the contacts fail.
pub(super) fn address_book(
    shared: &Shared,
    account: AccountId,
    settings: &GraphSettings,
) -> Result<Box<dyn AddressBookSession>, Error> {
    let secret = credentials::resolve_for(
        shared,
        account,
        &GraphSettings::AUTH,
        None,
        TokenPurpose::GraphContacts,
    )?;
    let login = Login {
        username: settings.mailbox.as_ref().map_or("", EmailAddress::as_str),
        credential: secret.credential(),
    };
    Ok(shared.graph.address_book("", &login)?)
}

fn open(
    shared: &Shared,
    account: AccountId,
    settings: &GraphSettings,
    supplied: Option<&str>,
) -> Result<Box<dyn StoreSession>, Error> {
    let secret = credentials::resolve_for(
        shared,
        account,
        &GraphSettings::AUTH,
        supplied,
        TokenPurpose::Graph,
    )?;
    let login = Login {
        // The mailbox to open; empty for the signed-in person's own.
        username: settings.mailbox.as_ref().map_or("", EmailAddress::as_str),
        credential: secret.credential(),
    };
    Ok(shared.graph.connect("", &login)?)
}
