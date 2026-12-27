//! Reading mail of an object store for an export without storing any of it,
//! as `driver/imap/export.rs` does over IMAP.

use fluxmail_proto::{MailboxId, SearchCriteria};

use super::usable;
use crate::driver::{Head, RemoteHead};
use crate::shared::Ctx;
use crate::{Error, StoreSession};

fn folder(ctx: &Ctx<'_>, mailbox: MailboxId) -> Result<String, Error> {
    let stored = ctx
        .lock()?
        .mailbox(mailbox)?
        .ok_or(Error::MailboxNotFound(mailbox))?;
    if !usable(&stored) {
        return Err(Error::MailboxUnusable(mailbox));
    }
    Ok(stored.remote)
}

/// A page of the ids of the messages that match, and the next page's token.
pub(super) fn list(
    session: &mut dyn StoreSession,
    ctx: &Ctx<'_>,
    mailbox: MailboxId,
    criteria: &SearchCriteria,
    page: Option<&str>,
) -> Result<(Vec<String>, Option<String>), Error> {
    let folder = folder(ctx, mailbox)?;
    Ok(session.list_ids(&folder, criteria, page)?)
}

/// What the server says of each of the messages, in their order.
pub(super) fn heads(
    session: &mut dyn StoreSession,
    ctx: &Ctx<'_>,
    mailbox: MailboxId,
    ids: &[String],
) -> Result<Vec<Head>, Error> {
    let folder = folder(ctx, mailbox)?;
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    Ok(session
        .items(&folder, &ids)?
        .into_iter()
        .map(|answer| match answer {
            Ok(Some(item)) => Head::Found(RemoteHead {
                date: item.date,
                from: item.from,
                flags: item.flags,
                has_attachments: item.has_attachments,
            }),
            Ok(None) => Head::Gone,
            Err(error) => {
                log::warn!("the server did not describe a message: {error}");
                Head::Unreadable
            }
        })
        .collect())
}
