//! JMAP accounts, including their account-wide EventSource stream.

use fluxmail_proto::{Account, AccountId, Event, JmapAccount, JmapSettings, ServerSettings};

use super::credentials;
use super::store::StoreDriver;
use super::{Driver, Placement};
use crate::idle::IdleStop;
use crate::shared::{Control, Ctx, Locked, Shared};
use crate::{
    AddressBookSession, Error, IdleOutcome, Login, RemoteError, RemoteErrorKind, Storage,
    StoreSession,
};

/// Opens the account's worker session.
pub(super) fn connect(ctx: &Ctx<'_>, settings: &JmapSettings) -> Result<Box<dyn Driver>, Error> {
    let session = open(ctx, settings)?;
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
    // Renewing the login should check the very mailbox that will use it.
    // Selecting the default *instead* of a named mailbox is an explicit
    // switch, so the server can choose anew in that case.
    let wanted = {
        let storage = shared.lock()?;
        if settings.account_id.is_none()
            && let Some(ServerSettings::Jmap(current)) =
                storage.account(account)?.and_then(|a| a.settings)
            && same_mailbox(&current, settings)
        {
            selected(&*storage, account, settings)?
        } else {
            settings.account_id.clone()
        }
    };
    login(shared, account, settings, supplied, wanted.as_deref())?.close();
    Ok(())
}

pub(crate) fn same_mailbox(a: &JmapSettings, b: &JmapSettings) -> bool {
    a.session_url == b.session_url && a.username == b.username && a.account_id == b.account_id
}

fn mismatch() -> Error {
    // An inconsistent session does not show that the old mailbox is gone.
    // MailboxUnavailable would permit discarding unsynced operations.
    Error::Remote(RemoteError::new(
        RemoteErrorKind::Protocol,
        "the JMAP session did not open the mailbox used by this account",
    ))
}

/// A server's default is a choice at first use. Subsequent sessions must
/// address the original mailbox explicitly, including those for submission.
pub(crate) fn selected(
    storage: &dyn Storage,
    account: AccountId,
    settings: &JmapSettings,
) -> Result<Option<String>, Error> {
    let Some(name) = storage.opened_mailbox(account)? else {
        return Ok(None);
    };
    let id = opened_id(settings, &name).ok_or_else(mismatch)?;
    Ok(Some(id.to_owned()))
}

fn opened_id<'a>(settings: &JmapSettings, name: &'a str) -> Option<&'a str> {
    name.strip_prefix(&mailbox_name(settings, "")).filter(|id| {
        !id.is_empty()
            && settings
                .account_id
                .as_deref()
                .is_none_or(|expected| expected == *id)
    })
}

/// Scope durable evidence (merge reports and reservations) to the mailbox
/// itself. The default setting can later refer to another mailbox. Use the
/// same key as choosing this mailbox explicitly, never an unresolved default.
/// Storage implementations can call this inside their existing transaction.
pub fn mailbox_evidence_key(account: &Account, opened: Option<&str>) -> Option<String> {
    let Some(ServerSettings::Jmap(settings)) = &account.settings else {
        return Some(account.mailbox_fingerprint());
    };
    if let Some(id) = &settings.account_id {
        return (!id.is_empty()).then(|| account.mailbox_fingerprint());
    }
    let id = opened_id(settings, opened?)?;
    let mut bound = account.clone();
    if let Some(ServerSettings::Jmap(settings)) = &mut bound.settings {
        settings.account_id = Some(id.to_owned());
    }
    Some(bound.mailbox_fingerprint())
}

pub(crate) fn evidence_key(
    storage: &dyn Storage,
    account: &Account,
) -> Result<Option<String>, Error> {
    let opened = match &account.settings {
        Some(ServerSettings::Jmap(s)) if s.account_id.is_none() => {
            storage.opened_mailbox(account.id)?
        }
        _ => None,
    };
    Ok(mailbox_evidence_key(account, opened.as_deref()))
}

fn current(
    storage: &dyn Storage,
    account: AccountId,
    settings: &JmapSettings,
) -> Result<Option<String>, Error> {
    if !matches!(
        storage.account(account)?.and_then(|a| a.settings),
        Some(ServerSettings::Jmap(current)) if same_mailbox(&current, settings)
    ) {
        return Err(Error::SyncStopped);
    }
    selected(storage, account, settings)
}

pub(crate) fn open(ctx: &Ctx<'_>, settings: &JmapSettings) -> Result<Box<dyn StoreSession>, Error> {
    bound(ctx.shared, ctx.account, settings, || ctx.lock())
}

pub(crate) fn open_for_rules(
    shared: &Shared,
    account: AccountId,
    settings: &JmapSettings,
) -> Result<Box<dyn StoreSession>, Error> {
    bound(shared, account, settings, || shared.lock())
}

fn bound<'a>(
    shared: &Shared,
    account: AccountId,
    settings: &JmapSettings,
    lock: impl Fn() -> Result<Locked<'a>, Error>,
) -> Result<Box<dyn StoreSession>, Error> {
    let cached = current(&*lock()?, account, settings)?;
    let wanted = cached.as_deref().or(settings.account_id.as_deref());
    let mut session = login(shared, account, settings, None, wanted)?;
    // Outbox, worker and subscription can race to establish the first
    // binding. Resolve a concurrent choice under the same lock as the save.
    let accept = || -> Result<(), Error> {
        let mut storage = lock()?;
        let active = current(&*storage, account, settings)?;
        let opened = session.opened_account();
        if active.is_some() && active.as_deref() != opened {
            return Err(mismatch());
        }
        if active.is_none()
            && let Some(opened) = opened
            && storage.set_opened_mailbox(account, &mailbox_name(settings, opened))?
        {
            storage.publish(Event::CalendarsChanged);
            storage.wake_snooze();
        }
        Ok(())
    };
    if let Err(error) = accept() {
        session.close();
        return Err(error);
    }
    Ok(session)
}

fn login(
    shared: &Shared,
    account: AccountId,
    settings: &JmapSettings,
    supplied: Option<&str>,
    wanted: Option<&str>,
) -> Result<Box<dyn StoreSession>, Error> {
    let connect = |credential: crate::Credential<'_>| {
        let login = Login {
            username: &settings.username,
            credential,
        };
        shared
            .jmap
            .connect_account(&settings.session_url, &login, wanted)
    };
    let mut session = if let Some(supplied) = supplied {
        // Verify exactly the supplied secret before storing it.
        let secret = credentials::resolve(shared, account, &settings.auth, Some(supplied))?;
        connect(secret.credential())?
    } else {
        credentials::sign_in(shared, account, &settings.auth, connect)?.0
    };
    if session.opened_account() == Some("")
        || (wanted.is_some() && session.opened_account() != wanted)
    {
        session.close();
        return Err(mismatch());
    }
    Ok(session)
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
    let mut session = open(ctx, &settings)?;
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
