//! JMAP accounts, including their account-wide EventSource stream.

use fluxmail_proto::{AccountId, Event, JmapAccount, JmapSettings, ServerSettings};

use super::credentials;
use super::store::StoreDriver;
use super::{Driver, Placement};
use crate::idle::IdleStop;
use crate::shared::{Control, Ctx, Shared};
use crate::{AddressBookSession, Error, IdleOutcome, Login, StoreSession};

/// Opens the account's worker session.
pub(super) fn connect(ctx: &Ctx<'_>, settings: &JmapSettings) -> Result<Box<dyn Driver>, Error> {
    let session = open(ctx.shared, ctx.account, settings, None)?;
    if let Some(opened) = session.opened_account() {
        let mut storage = ctx.lock()?;
        if storage.set_opened_mailbox(ctx.account, &mailbox_name(settings, opened))? {
            storage.publish(Event::CalendarsChanged);
            storage.wake_snooze();
        }
    }
    Ok(Box::new(StoreDriver::new(
        session,
        Placement::Direct,
        Some(listen),
    )))
}

/// Names the mail account `opened` of a login across servers and logins,
/// whose ids are only unique within one.
pub(crate) fn mailbox_name(settings: &JmapSettings, opened: &str) -> String {
    format!("{}\n{}\n{opened}", settings.session_url, settings.username)
}

/// Checks the session endpoint and credentials before sign-in.
pub(super) fn validate<'a>(
    settings: &'a JmapSettings,
    secret: Option<&'a str>,
) -> Result<Option<&'a str>, Error> {
    credentials::check_username(&settings.username)?;
    let endpoint = settings.session_url.as_str();
    let authority = endpoint
        .get(..8)
        .filter(|scheme| scheme.eq_ignore_ascii_case("https://"))
        .and_then(|_| endpoint.get(8..))
        .and_then(|rest| rest.split(['/', '?', '#']).next());
    if endpoint
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
        || authority.is_none_or(|host| host.is_empty() || host.contains(['@', '\\']))
    {
        return Err(Error::InvalidHost);
    }
    credentials::kept(&settings.auth, secret)
}

/// Proves the credentials work before they are stored.
pub(super) fn verify(
    shared: &Shared,
    account: AccountId,
    settings: &JmapSettings,
    supplied: Option<&str>,
) -> Result<(), Error> {
    open(shared, account, settings, supplied)?.close();
    Ok(())
}

/// Opens a session to the account's JMAP server.
pub(crate) fn open(
    shared: &Shared,
    account: AccountId,
    settings: &JmapSettings,
    supplied: Option<&str>,
) -> Result<Box<dyn StoreSession>, Error> {
    let secret = credentials::resolve(shared, account, &settings.auth, supplied)?;
    let login = Login {
        username: &settings.username,
        credential: secret.credential(),
    };
    Ok(shared.jmap.connect_account(
        &settings.session_url,
        &login,
        settings.account_id.as_deref(),
    )?)
}

/// The mail accounts the login may open (RFC 8620 §2).
pub(super) fn accounts(
    shared: &Shared,
    account: AccountId,
    settings: &JmapSettings,
) -> Result<Vec<JmapAccount>, Error> {
    let (accounts, _) = credentials::sign_in(shared, account, &settings.auth, |credential| {
        let login = Login {
            username: &settings.username,
            credential,
        };
        shared.jmap.accounts(&settings.session_url, &login)
    })?;
    Ok(accounts)
}

/// Opens the account's address book on its JMAP server (RFC 9610) with the
/// credentials of its mail.
pub(super) fn address_book(
    shared: &Shared,
    account: AccountId,
    settings: &JmapSettings,
) -> Result<Box<dyn AddressBookSession>, Error> {
    let secret = credentials::resolve(shared, account, &settings.auth, None)?;
    let login = Login {
        username: &settings.username,
        credential: secret.credential(),
    };
    Ok(shared.jmap.address_book(&settings.session_url, &login)?)
}

fn listen(ctx: &Ctx<'_>, stop: &IdleStop) -> Result<(), Error> {
    let account = ctx
        .lock()?
        .account(ctx.account)?
        .ok_or(Error::AccountNotFound(ctx.account))?;
    let Some(ServerSettings::Jmap(settings)) = account.settings else {
        return Err(Error::SyncStopped);
    };
    if stop.is_stopped() {
        return Ok(());
    }
    let mut session = open(ctx.shared, ctx.account, &settings, None)?;
    let result = if session.features().push && stop.attach(session.interrupter()) {
        wait_for_changes(ctx, stop, session.as_mut())
    } else {
        Ok(())
    };
    stop.detach();
    session.close();
    if stop.is_stopped() { Ok(()) } else { result }
}

fn wait_for_changes(
    ctx: &Ctx<'_>,
    stop: &IdleStop,
    session: &mut dyn StoreSession,
) -> Result<(), Error> {
    while !stop.is_stopped() {
        if session.wait(ctx.shared.options.idle_timeout)? == IdleOutcome::Changed
            && !stop.is_stopped()
            && !ctx.shared.send(ctx.account, Control::Sync)
        {
            break;
        }
    }
    Ok(())
}
