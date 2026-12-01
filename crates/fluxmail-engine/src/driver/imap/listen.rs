//! The IMAP listener: one connection of its own that waits for the server
//! to report news, over NOTIFY (RFC 5465) when the server has it, else over
//! IDLE (RFC 2177) on the inbox, and asks the account's worker to sync the
//! mailbox that changed.

use std::collections::HashMap;

use fluxmail_proto::{MailboxId, MailboxRole, ServerSettings};

use crate::driver::credentials;
use crate::idle::IdleStop;
use crate::shared::Ctx;
use crate::{Error, IdleOutcome, Login, MailSession};

/// One connection's worth of listening: from login until it fails or the
/// listener is stopped. `Ok` also when there is no inbox to listen on yet.
pub(crate) fn listen(ctx: &Ctx<'_>, stop: &IdleStop) -> Result<(), Error> {
    let id = ctx.account;
    let settings = ctx
        .lock()?
        .account(id)?
        .and_then(|account| account.settings)
        .ok_or(Error::AccountNotConfigured(id))?;
    let ServerSettings::Imap(imap) = settings else {
        return Ok(());
    };
    let Some(inbox) = inbox(ctx)? else {
        log::debug!("account {id}: no inbox to listen on yet");
        return Ok(());
    };
    let secret = credentials::resolve(ctx.shared, id, imap.auth, None)?;
    let mut session = ctx.shared.connector.connect(
        &imap.incoming,
        &Login {
            username: &imap.username,
            credential: secret.credential(),
        },
    )?;
    if !stop.attach(session.interrupter()) {
        session.logout();
        return Ok(());
    }
    let outcome = if session.features().notify {
        notified(ctx, stop, session.as_mut(), &inbox)
    } else {
        idled(ctx, stop, session.as_mut(), &inbox)
    };
    stop.detach();
    session.logout();
    outcome
}

/// The account's inbox: its id and its name on the server.
struct Inbox {
    id: MailboxId,
    remote: String,
}

fn inbox(ctx: &Ctx<'_>) -> Result<Option<Inbox>, Error> {
    Ok(ctx
        .lock()?
        .mailboxes(Some(ctx.account))?
        .into_iter()
        .find(|stored| stored.mailbox.role == MailboxRole::Inbox)
        .map(|stored| Inbox {
            id: stored.mailbox.id,
            remote: stored.remote,
        }))
}

/// Waits in IDLE on the inbox; the other mailboxes wait for the worker's
/// rounds.
fn idled(
    ctx: &Ctx<'_>,
    stop: &IdleStop,
    session: &mut dyn MailSession,
    inbox: &Inbox,
) -> Result<(), Error> {
    session.enter(&inbox.remote)?;
    // Mail that came between the worker's last look and this selection is
    // announced by nobody: have the worker look once more.
    ctx.shared.request_mailbox(ctx.account, inbox.id);
    while !stop.is_stopped() {
        if session.idle(ctx.shared.options.idle_timeout)? == IdleOutcome::Changed {
            ctx.shared.request_mailbox(ctx.account, inbox.id);
        }
    }
    Ok(())
}

/// Waits for NOTIFY events about the inbox and every other mailbox that
/// holds mail. The request is renewed each time a wait times out, which
/// also brings in folders created since.
fn notified(
    ctx: &Ctx<'_>,
    stop: &IdleStop,
    session: &mut dyn MailSession,
    inbox: &Inbox,
) -> Result<(), Error> {
    let mut watched = watch(ctx, inbox, session)?;
    ctx.shared.request_mailbox(ctx.account, inbox.id);
    while !stop.is_stopped() {
        let changed = session.wait_changes(ctx.shared.options.idle_timeout)?;
        if changed.is_empty() {
            watched = watch(ctx, inbox, session)?;
            continue;
        }
        for remote in changed {
            let mailbox = if remote == inbox.remote {
                Some(inbox.id)
            } else {
                watched.get(&remote).copied()
            };
            if let Some(mailbox) = mailbox {
                ctx.shared.request_mailbox(ctx.account, mailbox);
            }
        }
    }
    Ok(())
}

/// Asks the server to report changes in the inbox and in the other
/// mailboxes that can hold mail; returns those by their server names.
fn watch(
    ctx: &Ctx<'_>,
    inbox: &Inbox,
    session: &mut dyn MailSession,
) -> Result<HashMap<String, MailboxId>, Error> {
    let others: HashMap<String, MailboxId> = ctx
        .lock()?
        .mailboxes(Some(ctx.account))?
        .into_iter()
        .filter(|stored| stored.mailbox.selectable && stored.mailbox.id != inbox.id)
        .filter(|stored| !crate::ops::is_placeholder(&stored.remote))
        .map(|stored| (stored.remote, stored.mailbox.id))
        .collect();
    let names: Vec<String> = others.keys().cloned().collect();
    session.notify(Some(&inbox.remote), &names)?;
    Ok(others)
}
