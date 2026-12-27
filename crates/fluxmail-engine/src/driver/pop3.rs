//! The POP3 maildrop feeds an inbox on this device. Each operation uses a
//! fresh transaction so polling sees new mail and the maildrop lock is released.

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::time::Duration;

use fluxmail_proto::{AccountId, MailboxId, Pop3Retention, Pop3Settings, ServerSettings};

use super::credentials::{self, check_endpoint, check_transport, check_username};
use super::{Between, Driver, Listen, Reply, Request, Scope, Serve, stored_reply};
use crate::pop::{History, maildrop_prefix};
use crate::shared::{Ctx, Locked, Shared, Signals};
use crate::{
    Credential, Error, Login, PopEntry, PopExpire, PopSession, RemoteError, RemoteErrorKind,
};

mod download;
mod search;
#[cfg(test)]
mod tests;

struct PopDriver {
    settings: Pop3Settings,
    /// What the server last announced with `LOGIN-DELAY`: the least time it
    /// wants between two sign-ins.
    login_delay: Option<Duration>,
}

/// Prepares the worker's driver. A POP3 connection locks a snapshot of the
/// maildrop, so it is opened for the next operation rather than kept idle.
pub(super) fn connect(_ctx: &Ctx<'_>, settings: &Pop3Settings) -> Result<Box<dyn Driver>, Error> {
    Ok(Box::new(PopDriver {
        settings: settings.clone(),
        login_delay: None,
    }))
}

/// See [`super::validate`].
pub(super) fn validate<'a>(
    settings: &'a Pop3Settings,
    secret: Option<&'a str>,
) -> Result<Option<&'a str>, Error> {
    for endpoint in [&settings.incoming, &settings.outgoing] {
        check_endpoint(endpoint)?;
        check_transport(&settings.auth, endpoint)?;
    }
    check_username(&settings.username)?;
    credentials::kept(&settings.auth, secret)
}

/// See [`super::verify`].
pub(super) fn verify(
    shared: &Shared,
    account: AccountId,
    settings: &Pop3Settings,
    supplied: Option<&str>,
) -> Result<(), Error> {
    let secret = credentials::resolve(shared, account, &settings.auth, supplied)?;
    log_in(shared, settings, secret.credential())?.quit()?;
    Ok(())
}

fn log_in(
    shared: &Shared,
    settings: &Pop3Settings,
    credential: Credential<'_>,
) -> Result<Box<dyn PopSession>, RemoteError> {
    shared.pop3.connect(
        &settings.incoming,
        &Login {
            username: &settings.username,
            credential,
        },
    )
}

impl Driver for PopDriver {
    fn sync(
        &mut self,
        ctx: &Ctx<'_>,
        scope: &Scope,
        between: &mut Between<'_>,
    ) -> Result<(), Error> {
        ctx.signals.push_started();
        let Some(inbox) = download::inbox(ctx, scope)? else {
            return Ok(());
        };
        if between(self).is_break() || ctx.signals.is_stopped() {
            return Ok(());
        }
        let tx = Transaction::open(ctx, &self.settings)?;
        self.login_delay = tx.session.features().login_delay;
        match tx.round(ctx, inbox, between) {
            // New settings end the round just as `between` does.
            Err(Error::SyncStopped) => Ok(()),
            outcome => outcome,
        }
    }

    fn listener(&self) -> Option<Listen> {
        None
    }

    fn min_poll_interval(&self) -> Option<Duration> {
        self.login_delay
    }

    fn hang_up(&mut self) {
        // Operations own their transactions. Dropping one never commits DELE.
    }
}

impl Serve for PopDriver {
    fn serve(&mut self, ctx: &Ctx<'_>, request: &Request) -> Result<Reply, Error> {
        if let Some(reply) = stored_reply(&*ctx.lock()?, request)? {
            return Ok(reply);
        }
        if let Some(reply) = download::local_reply(ctx, request)? {
            return Ok(reply);
        }
        let mut tx = Transaction::open(ctx, &self.settings)?;
        self.login_delay = tx.session.features().login_delay;
        let reply = tx.answer(ctx, request)?;
        tx.finish(ctx, &mut |_| ControlFlow::Continue(()))?;
        Ok(reply)
    }
}

/// One snapshot. A dropped transaction rolls back any successful DELEs.
struct Transaction<'a> {
    session: Box<dyn PopSession>,
    signals: &'a Signals,
    /// What happens to downloaded messages on the server, after what the
    /// server itself announced.
    retention: Pop3Retention,
    prefix: String,
    entries: Option<Vec<PopEntry>>,
    history: Option<(MailboxId, History)>,
    /// The ledger: each UIDL this maildrop gave us, with the time it was
    /// first downloaded.
    downloaded: HashMap<String, i64>,
}

/// The policy the engine carries out on a server that announced `expire`.
/// `EXPIRE 0` (RFC 2449) is a server that does not keep a message once it
/// was retrieved: whatever the person chose, the message is gone from the
/// server after the download. Other `EXPIRE` values, and `NEVER`, change
/// nothing: the server deleting a message sooner than the policy asks for
/// is seen as the message leaving the maildrop.
fn effective_retention(chosen: Pop3Retention, expire: Option<PopExpire>) -> Pop3Retention {
    match expire {
        Some(PopExpire::Days(0)) => Pop3Retention::DeleteAfterDownload,
        _ => chosen,
    }
}

const DAY: i64 = 24 * 60 * 60;

impl<'a> Transaction<'a> {
    fn open(ctx: &Ctx<'a>, settings: &Pop3Settings) -> Result<Self, Error> {
        let prefix = maildrop_prefix(settings);
        let downloaded = ctx
            .lock()?
            .downloaded_uidls(ctx.account)?
            .into_iter()
            .filter_map(|(mut key, at)| {
                if !key.starts_with(prefix.as_str()) {
                    return None;
                }
                drop(key.drain(..prefix.len()));
                Some((key, at))
            })
            .collect();
        let (session, _) =
            credentials::sign_in(ctx.shared, ctx.account, &settings.auth, |credential| {
                log_in(ctx.shared, settings, credential)
            })?;
        ctx.signals.set_session_interrupt(session.interrupter());
        let retention = effective_retention(settings.retention, session.features().expire);
        Ok(Self {
            session,
            signals: ctx.signals,
            retention,
            prefix,
            entries: None,
            history: None,
            downloaded,
        })
    }

    fn round(
        mut self,
        ctx: &Ctx<'_>,
        inbox: MailboxId,
        between: &mut Between<'_>,
    ) -> Result<(), Error> {
        if between(&mut self).is_break() || self.signals.is_stopped() {
            return Ok(());
        }
        let ControlFlow::Continue(refusal) = self.download(ctx, inbox, between)? else {
            return Ok(());
        };
        // A queued stop or reconfiguration must be seen before DELE.
        if between(&mut self).is_break() || self.signals.is_stopped() {
            return Ok(());
        }
        self.finish(ctx, between)?;
        refusal.map_or(Ok(()), Err)
    }

    fn listing(&mut self) -> Result<&[PopEntry], Error> {
        if self.entries.is_none() {
            self.entries = Some(self.session.list()?);
        }
        Ok(self.entries.as_deref().unwrap_or_default())
    }

    fn finish(mut self, ctx: &Ctx<'_>, between: &mut Between<'_>) -> Result<(), Error> {
        if self.signals.is_stopped() {
            return Ok(());
        }
        let forget = if let Some(entries) = &self.entries {
            let present: HashSet<&str> = entries.iter().map(|entry| entry.uid.as_str()).collect();
            if let Some((inbox, history)) = &mut self.history {
                history.prune(ctx, *inbox, &present, &self.downloaded)?;
            }
            // Messages the server no longer lists are done with, whatever
            // the policy, and do not depend on the outcome of QUIT.
            let mut forget: Vec<String> = self
                .downloaded
                .keys()
                .filter(|uid| !present.contains(uid.as_str()))
                .map(|uid| self.key(uid))
                .collect();
            if !forget.is_empty() {
                ctx.lock()?.forget_downloaded(ctx.account, &forget)?;
                forget.clear();
            }
            let due = self.due(ctx, entries)?;
            // Take the ledger snapshot before servicing any requests
            // between DELE and QUIT. New downloads were not marked.
            forget.extend(due.iter().map(|entry| self.key(&entry.uid)));
            if !due.is_empty() {
                let numbers: Vec<u32> = due.iter().map(|entry| entry.number).collect();
                self.session.delete(&numbers)?;
                if between(&mut self).is_break() || self.signals.is_stopped() {
                    return Ok(());
                }
            }
            forget
        } else {
            Vec::new()
        };
        self.session.quit()?;
        if !forget.is_empty() {
            ctx.lock()?.forget_downloaded(ctx.account, &forget)?;
        }
        Ok(())
    }

    /// The listed messages this maildrop gave us that the policy has the
    /// server delete now.
    fn due<'b>(&self, ctx: &Ctx<'_>, entries: &'b [PopEntry]) -> Result<Vec<&'b PopEntry>, Error> {
        if self.retention == Pop3Retention::Keep {
            return Ok(Vec::new());
        }
        let mut ours = entries
            .iter()
            .filter(|entry| self.downloaded.contains_key(&entry.uid))
            .peekable();
        if ours.peek().is_none() {
            return Ok(Vec::new());
        }
        Ok(match self.retention {
            Pop3Retention::Keep => Vec::new(),
            Pop3Retention::DeleteAfterDownload => ours.collect(),
            Pop3Retention::DeleteAfterDays(days) => {
                let cutoff = ctx
                    .shared
                    .clock
                    .now()
                    .saturating_sub(i64::from(days).saturating_mul(DAY));
                ours.filter(|entry| {
                    self.downloaded
                        .get(&entry.uid)
                        .is_some_and(|at| *at <= cutoff)
                })
                .collect()
            }
            Pop3Retention::DeleteWhenDeletedLocally => {
                let kept = self.kept_uids(ctx)?;
                ours.filter(|entry| !kept.contains(entry.uid.as_str()))
                    .collect()
            }
        })
    }

    /// The UIDLs of this maildrop whose messages are still here: stored and
    /// not in the trash.
    fn kept_uids(&self, ctx: &Ctx<'_>) -> Result<HashSet<String>, Error> {
        let remote_ids = ctx.lock()?.remote_ids_outside_trash(ctx.account)?;
        Ok(remote_ids
            .iter()
            .filter_map(|id| id.strip_prefix(self.prefix.as_str()))
            .filter_map(|id| id.split_once(' '))
            .map(|(uid, _)| uid.to_owned())
            .collect())
    }

    fn key(&self, uid: &str) -> String {
        format!("{}{uid}", self.prefix)
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        self.signals.set_session_interrupt(None);
    }
}

impl Serve for Transaction<'_> {
    fn serve(&mut self, ctx: &Ctx<'_>, request: &Request) -> Result<Reply, Error> {
        if let Some(reply) = stored_reply(&*ctx.lock()?, request)? {
            return Ok(reply);
        }
        if let Some(reply) = download::local_reply(ctx, request)? {
            return Ok(reply);
        }
        self.answer(ctx, request)
    }
}

impl Transaction<'_> {
    fn answer(&mut self, ctx: &Ctx<'_>, request: &Request) -> Result<Reply, Error> {
        match request {
            Request::Body { id, location } => {
                let raw = self.content(ctx, *id, location)?;
                Ok(Reply::Body(Box::new(crate::parse::body(*id, &raw))))
            }
            Request::Source { id, location } => {
                Ok(Reply::Source(self.content(ctx, *id, location)?))
            }
            Request::Part {
                id, location, part, ..
            }
            | Request::PartRange {
                id, location, part, ..
            } => {
                let raw = self.content(ctx, *id, location)?;
                crate::parse::part(&raw, part)
                    .map(Reply::Part)
                    .ok_or_else(|| protocol(format!("message {id} has no part {}", part.0)))
            }
            Request::Older { mailbox, count } => {
                self.older(ctx, *mailbox, *count)?;
                Ok(Reply::Done)
            }
            Request::Search {
                mailboxes,
                criteria,
                limit,
            } => Ok(Reply::Found(self.search(ctx, mailboxes, criteria, *limit)?)),
            Request::Quota => Err(unsupported("POP3 does not report account quotas")),
            // The engine refuses these before they reach POP3 (`driver::lacks`,
            // and the rules of a POP3 account are kept by the engine).
            Request::Structures { .. }
            | Request::Archive { .. }
            | Request::OpenArchived { .. }
            | Request::List { .. }
            | Request::Heads { .. }
            | Request::Raw { .. }
            | Request::Rules
            | Request::SetRules(_)
            | Request::Vacation
            | Request::SetVacation(_)
            | Request::UpdateIdentity(_)
            | Request::CreateIdentity(_)
            | Request::DestroyIdentity { .. }
            | Request::Principals
            | Request::Acl { .. }
            | Request::AclRights { .. }
            | Request::SetAcl { .. }
            | Request::DeleteAcl { .. }
            | Request::SetFocused { .. }
            | Request::KeywordColors
            | Request::SetKeywordColor { .. }
            | Request::QuotaRoots
            | Request::SetQuota { .. } => Err(unsupported("POP3 does not serve this request")),
            // A POP3 account keeps every message of its maildrop: a
            // conversation is as complete here as it can be.
            Request::Thread { .. } => Ok(Reply::Done),
        }
    }
}

/// Ends a transaction whose maildrop, named by `prefix`, is no longer the
/// account's. New settings can be saved while a message comes in: what was
/// stored under the old name has been renamed by then, and a record that
/// followed under the old name would be lost to the next sync.
fn check_maildrop(storage: &Locked<'_>, account: AccountId, prefix: &str) -> Result<(), Error> {
    let settings = storage.account(account)?.and_then(|row| row.settings);
    match settings {
        Some(ServerSettings::Pop3(settings)) if maildrop_prefix(&settings) == prefix => Ok(()),
        _ => Err(Error::SyncStopped),
    }
}

fn protocol(message: impl Into<String>) -> Error {
    RemoteError::new(RemoteErrorKind::Protocol, message).into()
}

fn unsupported(message: impl Into<String>) -> Error {
    RemoteError::new(RemoteErrorKind::Unsupported, message).into()
}

fn is_refusal(error: &Error) -> bool {
    matches!(error, Error::Remote(remote) if remote.is_refusal())
}
