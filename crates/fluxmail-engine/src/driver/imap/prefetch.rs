//! Downloading bodies ahead of being asked. A server that gives no preview
//! with its listing (IMAP without PREVIEW, RFC 8970) leaves a message's
//! preview empty until its body is read. This reads the light ones in the
//! background, newest first, so that a list shows the start of each recent
//! message without anyone opening it.
//!
//! A pass is a plain function over a session, like a sync round. `between`
//! runs before each download, so the worker answers what a person asked for
//! first, and can end the pass when a round is due. What a pass did not get
//! to is found again by the next one.

use fluxmail_proto::{MailboxId, MailboxRole, MessageId};

use super::serve::prefetch_body;
use super::sync::Between;
use crate::shared::Ctx;
use crate::{BodyState, Error, MailSession, RemoteErrorKind};

/// How many messages one look at storage lists.
pub(super) const BATCH: u32 = 25;

/// How many downloads one pass makes at most: a window of mail, not the
/// whole account's history. The next pass takes up the rest.
pub(super) const PASS: u32 = 200;

/// Downloads, mailbox after mailbox (the inbox first) and newest first, the
/// bodies of the stored messages that have neither a preview nor a body and
/// are lighter than [`prefetch_bytes`](crate::EngineOptions::prefetch_bytes),
/// until none is left, [`PASS`] were tried or `between` breaks. Each
/// download is kept and announced like a body somebody asked for, and
/// nothing is marked seen.
///
/// A message that is gone, or that the server refuses, is passed over: the
/// next sync deletes the first, and a later pass tries the second again.
/// Any other error ends the pass.
///
/// Does nothing when the server gives previews itself.
pub(super) fn run(
    ctx: &Ctx<'_>,
    session: &mut dyn MailSession,
    between: &mut Between<'_>,
) -> Result<(), Error> {
    let options = &ctx.shared.options;
    let below = options.prefetch_bytes.min(options.whole_message_bytes);
    if below == 0 || session.features().preview {
        return Ok(());
    }
    let mut budget = PASS;
    for mailbox in mailboxes(ctx)? {
        let mut before = None;
        loop {
            let limit = BATCH.min(budget);
            let found = ctx.lock()?.unpreviewed(mailbox, before, u32::MAX, limit)?;
            for &id in &found {
                if between(&mut *session).is_break() {
                    return Ok(());
                }
                budget = budget.saturating_sub(1);
                match download(session, ctx, id, below) {
                    Ok(()) | Err(Error::MessageGone(_)) => {}
                    Err(Error::Remote(refused))
                        if refused.is_refusal() || refused.kind == RemoteErrorKind::Deferred =>
                    {
                        log::warn!(
                            "account {}: the server refused the body of message {id}: {refused}",
                            ctx.account
                        );
                    }
                    Err(error) => return Err(error),
                }
            }
            if budget == 0 {
                return Ok(());
            }
            match found.last() {
                Some(&last) if u32::try_from(found.len()).is_ok_and(|read| read >= limit) => {
                    before = Some(last);
                }
                _ => break,
            }
        }
    }
    Ok(())
}

/// The account's mailboxes that hold mail on its server, the inbox first.
/// Trash and Junk are left out: nobody reads through them.
fn mailboxes(ctx: &Ctx<'_>) -> Result<Vec<MailboxId>, Error> {
    let mut stored = ctx.lock()?.mailboxes(Some(ctx.account))?;
    stored.retain(|stored| {
        !stored.local
            && stored.mailbox.selectable
            && !matches!(stored.mailbox.role, MailboxRole::Trash | MailboxRole::Junk)
    });
    stored.sort_by_key(|stored| stored.mailbox.role != MailboxRole::Inbox);
    Ok(stored.into_iter().map(|stored| stored.mailbox.id).collect())
}

/// Downloads the message's body, unless it was kept or deleted since it was
/// listed.
fn download(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    max_bytes: u32,
) -> Result<(), Error> {
    let location = {
        let storage = ctx.lock()?;
        if storage.body_state(id)? != Some(BodyState::Missing) {
            return Ok(());
        }
        storage.message_location(id)?
    };
    let Some(location) = location else {
        return Ok(());
    };
    prefetch_body(session, ctx, id, &location, max_bytes)
}
