//! Looking through mail older than what is stored for the files it holds. The
//! messages are not stored: only the names and sizes of their files are (see
//! [`Storage::archive_attachments`](crate::Storage::archive_attachments)).
//!
//! One call examines one batch and records how far it came, so a look can end
//! after any of them and go on later. No body is read.

use std::collections::HashMap;

use fluxmail_proto::{MailboxId, MessageId};

use super::structure;
use crate::driver::Archived;
use crate::shared::Ctx;
use crate::{
    ArchiveCoverage, ArchivedFiles, BodyPart, Error, MailSession, NewMessage, RemoteMessage, Uid,
    parse,
};

/// Examines up to `count` messages of the mailbox, going back from where the
/// last batch ended, or else from the oldest message synced.
pub(super) fn batch(
    session: &mut dyn MailSession,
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
    let Some(synced_from) = stored.history_from else {
        return Ok(Archived::Waiting);
    };
    let uid_validity = session.enter(&stored.remote)?;
    if stored.uid_validity != Some(uid_validity) {
        // Renumbered: the next sync starts the mailbox over.
        return Ok(Archived::Waiting);
    }
    let epoch = uid_validity.to_string();
    let mut coverage = known
        .filter(|known| known.epoch == epoch)
        .unwrap_or_else(|| ArchiveCoverage {
            epoch,
            ..ArchiveCoverage::default()
        });
    if coverage.complete {
        return Ok(Archived::Complete);
    }
    let before = coverage
        .position
        .as_deref()
        .and_then(|position| position.parse::<Uid>().ok())
        .unwrap_or(synced_from);
    if coverage.total.is_none() {
        let waiting = match before.checked_sub(1).filter(|&last| last > 0) {
            Some(last) => session.search_uids(1..=last)?.len(),
            None => 0,
        };
        coverage.total = Some(u32::try_from(waiting).unwrap_or(u32::MAX));
    }
    let (page, from) = page(session, before, count.max(1))?;
    let messages = if page.is_empty() {
        Vec::new()
    } else {
        session.fetch_uids(&page)?
    };
    let with_files: Vec<Uid> = messages
        .iter()
        .filter(|message| message.has_attachments)
        .map(|message| message.uid)
        .collect();
    let structures = structures(session, &with_files)?;
    // One that is listed and yet not answered for may hold files.
    let unanswered = page.len().saturating_sub(messages.len());
    coverage.missed = coverage
        .missed
        .saturating_add(u32::try_from(unanswered).unwrap_or(u32::MAX));
    let mut found = Vec::new();
    for message in &messages {
        let envelope = parse::envelope(message);
        coverage.oldest = Some(
            coverage
                .oldest
                .map_or(envelope.date, |date| date.min(envelope.date)),
        );
        if !message.has_attachments {
            continue;
        }
        match files(message, envelope, structures.get(&message.uid)) {
            Some(files) => found.push(files),
            None => coverage.missed = coverage.missed.saturating_add(1),
        }
    }
    coverage.examined = coverage
        .examined
        .saturating_add(u32::try_from(page.len()).unwrap_or(u32::MAX));
    coverage.position = Some(from.to_string());
    coverage.complete = from <= 1;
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

/// The newest `count` uids below `before`, ascending, and the uid down to
/// which there are no others. Asks for a window that widens over gaps rather
/// than for every uid of the mailbox.
fn page(session: &mut dyn MailSession, before: Uid, count: u32) -> Result<(Vec<Uid>, Uid), Error> {
    let mut width = count.saturating_mul(4);
    loop {
        let Some(last) = before.checked_sub(1).filter(|&last| last > 0) else {
            return Ok((Vec::new(), 1));
        };
        let low = last.saturating_sub(width.saturating_sub(1)).max(1);
        let mut uids = session.search_uids(low..=last)?;
        let excess = uids
            .len()
            .saturating_sub(usize::try_from(count).unwrap_or(usize::MAX));
        if excess > 0 {
            let page = uids.split_off(excess);
            let from = page.first().copied().unwrap_or(low);
            return Ok((page, from));
        }
        if !uids.is_empty() || low <= 1 {
            return Ok((uids, low));
        }
        width = width.saturating_mul(4);
    }
}

/// The structures of the messages. When the server refuses them together,
/// each is asked for alone, and one refused again is left out.
fn structures(
    session: &mut dyn MailSession,
    uids: &[Uid],
) -> Result<HashMap<Uid, BodyPart>, Error> {
    if uids.is_empty() {
        return Ok(HashMap::new());
    }
    match session.fetch_structures(uids) {
        Ok(found) => return Ok(found.into_iter().collect()),
        Err(error) if error.is_refusal() && uids.len() > 1 => {}
        Err(error) if error.is_refusal() => return Ok(HashMap::new()),
        Err(error) => return Err(error.into()),
    }
    let mut found = HashMap::new();
    for uid in uids {
        match session.fetch_structures(std::slice::from_ref(uid)) {
            Ok(one) => found.extend(one),
            Err(error) if error.is_refusal() => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(found)
}

/// What to keep of a message with files; `None` when they cannot be told.
fn files(
    message: &RemoteMessage,
    envelope: NewMessage,
    root: Option<&BodyPart>,
) -> Option<ArchivedFiles> {
    let structure = structure::structure(root?, &|_| false);
    let listing = parse::listing_from_structure(MessageId::new(0), &structure, true);
    if listing.files.is_empty() {
        return None;
    }
    Some(ArchivedFiles {
        remote: message.uid.to_string(),
        date: envelope.date,
        subject: envelope.subject,
        from: envelope.from,
        to: envelope.to,
        files: listing.files,
    })
}
