//! The IMAP listener: one connection of its own that waits for the server
//! to report news, over NOTIFY (RFC 5465) when the server has it, else over
//! IDLE (RFC 2177) on the inbox and, on connections of their own, on a few
//! more mailboxes worth hearing of, and asks the account's worker to sync
//! the mailbox that changed. What the server says that the person must see
//! (`[ALERT]`) goes out as it arrives.

use std::collections::HashMap;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use fluxmail_proto::{MailboxId, MailboxRole, ServerSettings};

use crate::driver::credentials;
use crate::idle::IdleStop;
use crate::shared::Ctx;
use crate::worker::publish_alerts;
use crate::{Credential, Error, IdleOutcome, Login, MailSession, RemoteError};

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
    let login = |credential: Credential<'_>| {
        ctx.shared.connector.connect(
            &imap.incoming,
            &Login {
                username: &imap.username,
                credential,
            },
        )
    };
    let (mut session, secret) = credentials::sign_in(ctx.shared, id, &imap.auth, login)?;
    let connect = || login(secret.credential());
    publish_alerts(ctx, session.take_alerts());
    if !stop.attach(session.interrupter()) {
        session.logout();
        return Ok(());
    }
    let outcome = if session.features().notify {
        notified(ctx, stop, session.as_mut(), &inbox)
    } else {
        idled_on_all(ctx, stop, session.as_mut(), &inbox, &connect)
    };
    stop.detach();
    publish_alerts(ctx, session.take_alerts());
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

/// Opens a logged-in session, again and again.
type Connect<'a> = &'a (dyn Fn() -> Result<Box<dyn MailSession>, RemoteError> + Sync);

/// Notes on `stop` that a wait begun at `since` held: the server ended it
/// in order, or the connection was lost only after the first retry wait's
/// worth of time. One that drops the connection as soon as it is asked to
/// wait does so every time, however well the login went.
fn note_wait(ctx: &Ctx<'_>, stop: &IdleStop, since: i64, answered: bool) {
    let lasted = ctx.shared.clock.now().saturating_sub(since);
    let lasted = Duration::from_secs(u64::try_from(lasted).unwrap_or(0));
    if answered || lasted >= ctx.shared.options.retry_base {
        stop.wait_held();
    }
}

/// Waits in IDLE on the inbox; the other mailboxes wait for the worker's
/// rounds, or for the listeners of [`idled_on_all`].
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
        let since = ctx.shared.clock.now();
        let outcome = session.idle(ctx.shared.options.idle_timeout);
        note_wait(ctx, stop, since, outcome.is_ok());
        publish_alerts(ctx, session.take_alerts());
        if outcome? == IdleOutcome::Changed {
            ctx.shared.request_mailbox(ctx.account, inbox.id);
        }
    }
    Ok(())
}

/// Waits in IDLE on the inbox over `session` and, without NOTIFY, on the
/// other mailboxes worth hearing of ([`extra_folders`]), each over a
/// connection of its own on its own thread. A server that refuses one of
/// those connections (too many of them, `[LIMIT]`) costs only that one:
/// the mailbox then waits for the worker's rounds, as every mailbox did
/// before. The extra connections end with the inbox's.
fn idled_on_all(
    ctx: &Ctx<'_>,
    stop: &IdleStop,
    session: &mut dyn MailSession,
    inbox: &Inbox,
    connect: Connect<'_>,
) -> Result<(), Error> {
    let extras = extra_folders(ctx, inbox)?;
    let ends: Vec<Arc<IdleStop>> = extras.iter().map(|_| Arc::new(IdleStop::new())).collect();
    for end in &ends {
        if !stop.link(end) {
            return Ok(());
        }
    }
    thread::scope(|scope| {
        for (folder, end) in extras.iter().zip(&ends) {
            let spawned = thread::Builder::new()
                .name(format!("fluxmail-idle-{}-{}", ctx.account, folder.id))
                .spawn_scoped(scope, move || {
                    // Scopes are per thread: without its own this connection
                    // would not go through the account's proxy.
                    let _scope = ctx.shared.network.enter(ctx.account);
                    if let Err(error) = idled_extra(ctx, end, folder, connect) {
                        log::debug!(
                            "account {}: no longer waiting on {}: {error}",
                            ctx.account,
                            folder.remote
                        );
                    }
                });
            if let Err(error) = spawned {
                log::warn!(
                    "account {}: cannot start a listener thread for {}: {error}",
                    ctx.account,
                    folder.remote
                );
            }
        }
        let outcome = idled(ctx, stop, session, inbox);
        for end in &ends {
            end.stop();
        }
        outcome
    })
}

/// One extra connection's worth of waiting on `folder`.
fn idled_extra(
    ctx: &Ctx<'_>,
    stop: &IdleStop,
    folder: &Inbox,
    connect: Connect<'_>,
) -> Result<(), Error> {
    let mut session = connect()?;
    publish_alerts(ctx, session.take_alerts());
    if !stop.attach(session.interrupter()) {
        session.logout();
        return Ok(());
    }
    let outcome = idled(ctx, stop, session.as_mut(), folder);
    stop.detach();
    session.logout();
    outcome
}

/// The mailboxes besides the inbox that get a connection of their own, at
/// most [`idle_connections`](crate::EngineOptions::idle_connections) minus
/// one: Sent, then Drafts (mail others' clients put there), Junk (where a
/// server filter files mail), All Mail and Trash (where other clients move
/// it), then the other mailboxes that hold unread mail, the most unread
/// first. What does not fit under the limit is left to the worker's rounds.
/// Where the server has NOTIFY none of this is needed: one connection
/// watches them all.
fn extra_folders(ctx: &Ctx<'_>, inbox: &Inbox) -> Result<Vec<Inbox>, Error> {
    let cap = usize::try_from(ctx.shared.options.idle_connections.saturating_sub(1))
        .unwrap_or(usize::MAX);
    if cap == 0 {
        return Ok(Vec::new());
    }
    let mut ranked: Vec<_> = ctx
        .lock()?
        .mailboxes(Some(ctx.account))?
        .into_iter()
        .filter(|stored| {
            stored.mailbox.selectable
                && !stored.local
                && stored.mailbox.id != inbox.id
                && !crate::ops::is_placeholder(&stored.remote)
        })
        .filter_map(|stored| {
            let rank = match stored.mailbox.role {
                MailboxRole::Sent => 0,
                MailboxRole::Drafts => 1,
                MailboxRole::Junk => 2,
                MailboxRole::All => 3,
                MailboxRole::Trash => 4,
                MailboxRole::Archive | MailboxRole::Other if stored.mailbox.unread > 0 => 5,
                _ => return None,
            };
            Some((rank, std::cmp::Reverse(stored.mailbox.unread), stored))
        })
        .collect();
    ranked.sort_by_key(|(rank, unread, stored)| (*rank, *unread, stored.mailbox.id));
    Ok(ranked
        .into_iter()
        .take(cap)
        .map(|(_, _, stored)| Inbox {
            id: stored.mailbox.id,
            remote: stored.remote,
        })
        .collect())
}

/// How long the listener waits for news, after the folder tree changed,
/// before it looks whether the worker has stored the new folder list.
const SETTLE: Duration = Duration::from_millis(250);

/// How many times it looks before it stops expecting a change of the stored
/// folders (a subscription changes none).
const SETTLE_LOOKS: u32 = 40;

/// Waits for NOTIFY events about the inbox and every other mailbox that
/// holds mail. A change of the folder tree has the worker sync everything,
/// the folder list included, and renews the request as soon as the worker
/// has stored the new list, so mail that lands in a new folder is heard of;
/// the request is also renewed each time a wait times out.
fn notified(
    ctx: &Ctx<'_>,
    stop: &IdleStop,
    session: &mut dyn MailSession,
    inbox: &Inbox,
) -> Result<(), Error> {
    let mut watched = watch(ctx, inbox, session)?;
    ctx.shared.request_mailbox(ctx.account, inbox.id);
    let mut settling = 0;
    while !stop.is_stopped() {
        let timeout = if settling > 0 {
            SETTLE.min(ctx.shared.options.idle_timeout)
        } else {
            ctx.shared.options.idle_timeout
        };
        let since = ctx.shared.clock.now();
        let news = session.wait_changes(timeout);
        note_wait(ctx, stop, since, news.is_ok());
        publish_alerts(ctx, session.take_alerts());
        let news = news?;
        let quiet = news.is_empty();
        if news.folders {
            ctx.shared.request_sync(ctx.account);
            settling = SETTLE_LOOKS;
        }
        for remote in news.mailboxes {
            let mailbox = if remote == inbox.remote {
                Some(inbox.id)
            } else {
                watched.get(&remote).copied()
            };
            if let Some(mailbox) = mailbox {
                ctx.shared.request_mailbox(ctx.account, mailbox);
            }
        }
        if settling > 0 {
            // Looking is a read of storage: the request to the server is
            // renewed only for a changed list, or news arriving between two
            // renewals could be lost.
            if stored_folders(ctx, inbox)? == watched {
                settling = settling.saturating_sub(1);
            } else {
                settling = 0;
                let stored = watch(ctx, inbox, session)?;
                // Mail that came to a new folder before the request reached
                // the server is announced by nobody: have it synced once.
                for (remote, mailbox) in &stored {
                    if !watched.contains_key(remote) {
                        ctx.shared.request_mailbox(ctx.account, *mailbox);
                    }
                }
                watched = stored;
            }
        } else if quiet {
            watched = watch(ctx, inbox, session)?;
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
    let others = stored_folders(ctx, inbox)?;
    let names: Vec<String> = others.keys().cloned().collect();
    session.notify(Some(&inbox.remote), &names)?;
    Ok(others)
}

/// The mailboxes other than the inbox that are stored and can hold mail,
/// by their server names.
fn stored_folders(ctx: &Ctx<'_>, inbox: &Inbox) -> Result<HashMap<String, MailboxId>, Error> {
    Ok(ctx
        .lock()?
        .mailboxes(Some(ctx.account))?
        .into_iter()
        .filter(|stored| stored.mailbox.selectable && stored.mailbox.id != inbox.id)
        .filter(|stored| !crate::ops::is_placeholder(&stored.remote))
        .map(|stored| (stored.remote, stored.mailbox.id))
        .collect())
}
