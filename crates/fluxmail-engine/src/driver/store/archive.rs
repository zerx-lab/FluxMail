//! Looking through the mail of an object store for files, as
//! `driver/imap/archive.rs` does over IMAP. The server names the messages
//! with files itself, so only those are examined.
//!
//! The position is a date and how many messages of that second were
//! examined: a server's own page token can expire, and a look may go on days
//! later.

use fluxmail_proto::{MailboxId, MessageId};

use super::{
    Protected, announce_upserts,
    sync::{Reset, store_items},
    unsupported, usable,
};
use crate::driver::{Archived, Reply};
use crate::shared::Ctx;
use crate::{ARCHIVED_BY_DATE, ArchiveCoverage, Error, StoreSession};

/// The most messages a batch reads. Each costs a request or a part of one,
/// and what fails is read again as a whole.
const BATCH: u32 = 25;

/// Beyond so many messages of one second the rest of them are passed over.
const SAME_SECOND: u32 = 400;

fn decode(position: &str) -> Option<(i64, u32)> {
    let (until, skip) = position.split_once(':')?;
    Some((until.parse().ok()?, skip.parse().ok()?))
}

pub(super) fn batch(
    session: &mut dyn StoreSession,
    ctx: &Ctx<'_>,
    mailbox: MailboxId,
    count: u32,
) -> Result<Archived, Error> {
    let (stored, known) = {
        let storage = ctx.lock()?;
        let Some(stored) = storage.mailbox(mailbox)? else {
            return Err(Error::MailboxNotFound(mailbox));
        };
        (stored, storage.archive_coverage(mailbox)?)
    };
    if !usable(&stored) || stored.sync_state.is_none() {
        return Ok(Archived::Waiting);
    }
    let mut coverage = known
        .filter(|known| known.epoch == ARCHIVED_BY_DATE)
        .unwrap_or_else(|| ArchiveCoverage {
            epoch: ARCHIVED_BY_DATE.to_owned(),
            ..ArchiveCoverage::default()
        });
    if coverage.complete {
        return Ok(Archived::Complete);
    }
    if coverage.examined == 0 && coverage.total.is_none() {
        coverage.total = session.archive_total(&stored.remote)?;
    }
    let (until, skip) = coverage
        .position
        .as_deref()
        .and_then(decode)
        .map_or((None, 0), |(until, skip)| (Some(until), skip));
    let page = session.archive_page(&stored.remote, until, skip, count.clamp(1, BATCH))?;
    let read = u32::try_from(page.messages.len()).unwrap_or(u32::MAX);
    let oldest = page.messages.iter().flatten().map(|found| found.date).min();
    let mut found = Vec::with_capacity(page.messages.len());
    let mut last_second = 0_u32;
    for message in page.messages {
        let Some(message) = message else {
            coverage.missed = coverage.missed.saturating_add(1);
            last_second = last_second.saturating_add(1);
            continue;
        };
        if Some(message.date) == oldest {
            last_second = last_second.saturating_add(1);
        }
        // Gmail counts links to files elsewhere as attachments.
        if !message.files.is_empty() {
            found.push(message);
        }
    }
    let next = match oldest {
        Some(oldest) if Some(oldest) != until => (oldest, last_second),
        // None of the page could be read, or all of it is of one second.
        _ => (until.unwrap_or(i64::MAX), skip.saturating_add(read)),
    };
    let next = if next.1 > SAME_SECOND {
        (next.0.saturating_sub(1), 0)
    } else {
        next
    };
    coverage.examined = coverage.examined.saturating_add(read);
    coverage.oldest = coverage.oldest.into_iter().chain(oldest).min();
    coverage.position = Some(format!("{}:{}", next.0, next.1));
    coverage.complete = !page.more;
    let complete = coverage.complete;
    if !ctx.lock()?.archive_attachments(mailbox, &coverage, found)? {
        return Ok(Archived::Full);
    }
    Ok(if complete {
        Archived::Complete
    } else {
        Archived::Advanced
    })
}

/// Stores the one message, as a search would that found it.
pub(super) fn open(
    session: &mut dyn StoreSession,
    ctx: &Ctx<'_>,
    mailbox: MailboxId,
    remote: &str,
) -> Result<Reply, Error> {
    let stored = ctx
        .lock()?
        .mailbox(mailbox)?
        .filter(usable)
        .ok_or(Error::MailboxNotFound(mailbox))?;
    let looked_up = session.items(&stored.remote, &[remote])?.into_iter().next();
    let item = match looked_up {
        Some(answer) => answer?,
        None => return Err(unsupported("the server did not answer for the message")),
    };
    let mut found: Vec<MessageId> = Vec::new();
    let mut storage = ctx.lock()?;
    if let Some(item) = item {
        let protected = Protected::of(&*storage, &stored)?;
        let stored_items = store_items(&mut storage, &stored, &protected, vec![item])?;
        announce_upserts(&storage, stored_items.changed);
        Reset::follow(&mut storage, &*session, mailbox, stored_items.added)?;
        found = stored_items.hits;
    }
    Ok(Reply::Hits {
        found: storage.summaries(&found)?,
        snippets: Vec::new(),
    })
}
