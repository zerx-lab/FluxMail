//! Reading mail of a folder for an export without storing any of it.
//!
//! A message is named by the mailbox's UIDVALIDITY and its uid: an export
//! can take hours, and a uid read under another numbering would name another
//! message.

use std::collections::{HashMap, HashSet};

use fluxmail_proto::{MailboxId, SearchCriteria};

use crate::driver::{Head, RemoteHead};
use crate::shared::Ctx;
use crate::{Error, MailSession, RemoteMessage, Uid, parse};

pub(in crate::driver) fn name(uid_validity: u32, uid: Uid) -> String {
    format!("{uid_validity}/{uid}")
}

fn uid(name: &str, uid_validity: u32) -> Option<Uid> {
    let (epoch, uid) = name.split_once('/')?;
    (epoch.parse() == Ok(uid_validity)).then(|| uid.parse().ok())?
}

/// Selects the mailbox and returns its UIDVALIDITY.
fn enter(session: &mut dyn MailSession, ctx: &Ctx<'_>, mailbox: MailboxId) -> Result<u32, Error> {
    let stored = ctx
        .lock()?
        .mailbox(mailbox)?
        .ok_or(Error::MailboxNotFound(mailbox))?;
    let uid_validity = session.enter(&stored.remote)?;
    // Renumbered: what is stored cannot be told from the rest until the next
    // sync starts the mailbox over.
    if stored
        .uid_validity
        .is_some_and(|known| known != uid_validity)
    {
        return Err(Error::MailboxUnusable(mailbox));
    }
    Ok(uid_validity)
}

/// The names of the messages that match, newest first.
pub(super) fn list(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    mailbox: MailboxId,
    criteria: &SearchCriteria,
) -> Result<Vec<String>, Error> {
    let uid_validity = enter(session, ctx, mailbox)?;
    let uids = if *criteria == SearchCriteria::default() {
        session.search_uids(1..=Uid::MAX)?
    } else {
        match session.search(criteria) {
            // Not every server searches for text outside ASCII. The envelopes
            // tell the sender too, only with more of them to read.
            Err(error) if error.is_refusal() && criteria.from.is_some() => {
                session.search(&SearchCriteria {
                    from: None,
                    ..criteria.clone()
                })?
            }
            found => found?,
        }
    };
    Ok(uids
        .into_iter()
        .rev()
        .map(|uid| name(uid_validity, uid))
        .collect())
}

/// What the server says of each of the messages, in their order.
pub(super) fn heads(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    mailbox: MailboxId,
    ids: &[String],
) -> Result<Vec<Head>, Error> {
    let uid_validity = enter(session, ctx, mailbox)?;
    let uids: Vec<Option<Uid>> = ids.iter().map(|id| uid(id, uid_validity)).collect();
    let mut asked: Vec<Uid> = uids.iter().flatten().copied().collect();
    asked.sort_unstable();
    let (Some(&lowest), Some(&highest)) = (asked.first(), asked.last()) else {
        return Err(Error::MailboxUnusable(mailbox));
    };
    let mut found: HashMap<Uid, RemoteMessage> = session
        .fetch_uids(&asked)?
        .into_iter()
        .map(|message| (message.uid, message))
        .collect();
    // An answer can be missing for a message that is still there.
    let there: HashSet<Uid> = if found.len() < asked.len() {
        session.search_uids(lowest..=highest)?.into_iter().collect()
    } else {
        HashSet::new()
    };
    Ok(uids
        .into_iter()
        .map(|uid| {
            let Some(uid) = uid else {
                return Head::Unreadable;
            };
            match found.remove(&uid) {
                Some(message) => {
                    let envelope = parse::envelope(&message);
                    Head::Found(RemoteHead {
                        date: envelope.date,
                        from: envelope.from,
                        flags: envelope.flags,
                        has_attachments: envelope.has_attachments,
                    })
                }
                None if there.contains(&uid) => Head::Unreadable,
                None => Head::Gone,
            }
        })
        .collect())
}

/// A message's bytes; `None` when it is gone.
pub(super) fn raw(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    mailbox: MailboxId,
    id: &str,
) -> Result<Option<Vec<u8>>, Error> {
    let uid_validity = enter(session, ctx, mailbox)?;
    let uid = uid(id, uid_validity).ok_or(Error::MailboxUnusable(mailbox))?;
    Ok(session.fetch_raw(uid)?)
}
