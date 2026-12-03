//! The POP3 maildrop feeds an inbox on this device. Each operation uses a
//! fresh transaction so polling sees new mail and the maildrop lock is released.

use std::collections::HashSet;
use std::ops::ControlFlow;

use fluxmail_proto::{AccountId, Pop3Settings};

use super::credentials::{self, check_endpoint, check_transport, check_username};
use super::{Between, Driver, Listen, Reply, Request, Scope, Serve, stored_reply};
use crate::shared::{Ctx, Shared, Signals};
use crate::{Error, Login, PopEntry, PopSession, RemoteError, RemoteErrorKind};

mod download;
mod search;
#[cfg(test)]
mod tests;

struct PopDriver {
    settings: Pop3Settings,
}

/// Prepares the worker's driver. A POP3 connection locks a snapshot of the
/// maildrop, so it is opened for the next operation rather than kept idle.
pub(super) fn connect(_ctx: &Ctx<'_>, settings: &Pop3Settings) -> Result<Box<dyn Driver>, Error> {
    Ok(Box::new(PopDriver {
        settings: settings.clone(),
    }))
}

/// See [`super::validate`].
pub(super) fn validate<'a>(
    settings: &'a Pop3Settings,
    secret: Option<&'a str>,
) -> Result<Option<&'a str>, Error> {
    for endpoint in [&settings.incoming, &settings.outgoing] {
        check_endpoint(endpoint)?;
        check_transport(settings.auth, endpoint)?;
    }
    check_username(&settings.username)?;
    credentials::kept(settings.auth, secret)
}

/// See [`super::verify`].
pub(super) fn verify(
    shared: &Shared,
    account: AccountId,
    settings: &Pop3Settings,
    supplied: Option<&str>,
) -> Result<(), Error> {
    open(shared, account, settings, supplied)?.quit()?;
    Ok(())
}

fn open(
    shared: &Shared,
    account: AccountId,
    settings: &Pop3Settings,
    supplied: Option<&str>,
) -> Result<Box<dyn PopSession>, Error> {
    let secret = credentials::resolve(shared, account, settings.auth, supplied)?;
    Ok(shared.pop3.connect(
        &settings.incoming,
        &Login {
            username: &settings.username,
            credential: secret.credential(),
        },
    )?)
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
        let mut tx = Transaction::open(ctx, &self.settings)?;
        if between(&mut tx).is_break() || ctx.signals.is_stopped() {
            return Ok(());
        }
        let ControlFlow::Continue(refusal) = tx.download(ctx, inbox, between)? else {
            return Ok(());
        };
        // A queued stop or reconfiguration must be seen before DELE.
        if between(&mut tx).is_break() || ctx.signals.is_stopped() {
            return Ok(());
        }
        tx.finish(ctx, between)?;
        refusal.map_or(Ok(()), Err)
    }

    fn listener(&self) -> Option<Listen> {
        None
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
        let reply = tx.answer(ctx, request)?;
        tx.finish(ctx, &mut |_| ControlFlow::Continue(()))?;
        Ok(reply)
    }
}

/// One snapshot. A dropped transaction rolls back any successful DELEs.
struct Transaction<'a> {
    session: Box<dyn PopSession>,
    signals: &'a Signals,
    leave_on_server: bool,
    prefix: String,
    entries: Option<Vec<PopEntry>>,
    downloaded: HashSet<String>,
}

impl<'a> Transaction<'a> {
    fn open(ctx: &Ctx<'a>, settings: &Pop3Settings) -> Result<Self, Error> {
        let prefix = maildrop_prefix(settings);
        let downloaded = ctx
            .lock()?
            .downloaded_uidls(ctx.account)?
            .into_iter()
            .filter_map(|key| key.strip_prefix(prefix.as_str()).map(str::to_owned))
            .collect();
        let session = open(ctx.shared, ctx.account, settings, None)?;
        ctx.signals.set_session_interrupt(session.interrupter());
        Ok(Self {
            session,
            signals: ctx.signals,
            leave_on_server: settings.leave_on_server,
            prefix,
            entries: None,
            downloaded,
        })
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
            if self.leave_on_server {
                let present: HashSet<&str> =
                    entries.iter().map(|entry| entry.uid.as_str()).collect();
                self.downloaded
                    .iter()
                    .filter(|uid| !present.contains(uid.as_str()))
                    .map(|uid| self.key(uid))
                    .collect::<Vec<_>>()
            } else {
                let numbers: Vec<_> = entries
                    .iter()
                    .filter(|entry| self.downloaded.contains(&entry.uid))
                    .map(|entry| entry.number)
                    .collect();
                // Take the ledger snapshot before servicing any requests
                // between DELE and QUIT. New downloads were not marked.
                let forget = self.downloaded.iter().map(|uid| self.key(uid)).collect();
                if !numbers.is_empty() {
                    self.session.delete(&numbers)?;
                    if between(&mut self).is_break() || self.signals.is_stopped() {
                        return Ok(());
                    }
                }
                forget
            }
        } else {
            Vec::new()
        };
        self.session.quit()?;
        if !forget.is_empty() {
            ctx.lock()?.forget_downloaded(ctx.account, &forget)?;
        }
        Ok(())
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
            Request::Part { id, location, part } => {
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
        }
    }
}

/// UIDLs belong to one maildrop. A new server or username can assign the
/// same UIDL to unrelated bytes, so neither deduplication nor DELE can use it.
fn maildrop_prefix(settings: &Pop3Settings) -> String {
    let host = settings.incoming.host.to_ascii_lowercase();
    let username = &settings.username;
    format!(
        "{}:{host}:{}:{}:{username}:",
        host.len(),
        settings.incoming.port,
        username.len(),
    )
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
