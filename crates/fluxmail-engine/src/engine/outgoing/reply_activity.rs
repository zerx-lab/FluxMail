//! Local duplicate-reply evidence for shared inboxes. Never go online and
//! never infer an answer from a subject, an Answered flag or a thread alone.
use std::collections::HashSet;

use fluxmail_proto::{
    Draft, MailboxRole, MessageId, OutboxKind, OutboxState, ReplyActivity, ReplyHistoryGap,
    ReplySource, ReplyTiming, SentReply,
};

use super::{DraftCheck, Engine, Hold, Schedule, announce_queued, invalid};
use crate::{Error, Storage};

fn message(source: ReplySource) -> MessageId {
    match source {
        ReplySource::Original(id) | ReplySource::SavedDraft(id) => id,
    }
}

fn parent(storage: &dyn Storage, source: ReplySource) -> Result<Option<String>, Error> {
    Ok(storage
        .message_links(message(source))?
        .and_then(|links| match source {
            ReplySource::Original(_) => links.message_id,
            ReplySource::SavedDraft(_) => links.in_reply_to.into_iter().next(),
        })
        .filter(|id| !id.trim().is_empty()))
}

pub(super) fn read(storage: &dyn Storage, source: ReplySource) -> Result<ReplyActivity, Error> {
    let id = message(source);
    let account = storage
        .message_location(id)?
        .ok_or(Error::MessageNotFound(id))?
        .account;
    let mut review = ReplyActivity {
        source,
        parent: parent(storage, source)?,
        account,
        sent: Vec::new(),
        queued: Vec::new(),
        comparable: false,
        history_gap: None,
    };
    if !review.is_reply() {
        return Ok(review);
    }
    if let Some(key) = review.parent.as_deref() {
        let mut folders = HashSet::new();
        for stored in storage.mailboxes(Some(account))? {
            let folder = stored.mailbox;
            if folder.role != MailboxRole::Sent {
                continue;
            }
            if !folder.selectable || folder.rights.is_some_and(|rights| !rights.read) {
                review.history_gap = Some(ReplyHistoryGap::Unreadable);
                continue;
            }
            folders.insert(folder.id);
            // The history boundary is a server checkpoint, not a date.
            // An old reply cannot be excluded by comparing Date headers.
            if folder.has_older {
                review
                    .history_gap
                    .get_or_insert(ReplyHistoryGap::OlderMessages);
            } else if !stored.local && stored.status.is_none() && stored.sync_state.is_none() {
                // IMAP records a status and delta stores a checkpoint even
                // for an empty folder. POP3's local Sent never needs either.
                review.history_gap.get_or_insert(ReplyHistoryGap::NotSynced);
            }
        }
        if folders.is_empty() {
            review.history_gap.get_or_insert(ReplyHistoryGap::NoSent);
        }
        review.comparable = review.history_gap.is_none()
            && (matches!(source, ReplySource::Original(_))
                || crate::engine::editable::with_message_id(storage, account, key)?
                    .is_some_and(|held| held != id));
        let replies = storage.direct_replies(account, key)?;
        for summary in storage.summaries(&replies)? {
            if summary.id != id
                && summary.account == account
                && !summary.flags.draft
                && folders.contains(&summary.mailbox)
            {
                review.sent.push(SentReply {
                    id: summary.id,
                    mailbox: summary.mailbox,
                    date: summary.date,
                });
            }
        }
    }
    review.sent.sort_by_key(|row| (row.date, row.id));
    // An explicit reply can use another account's sending identity.
    // A replacement draft, in contrast, belongs to its own account.
    let scope = matches!(source, ReplySource::SavedDraft(_)).then_some(account);
    for entry in storage.outbox(scope)? {
        if entry.item.kind != OutboxKind::Send
            || entry.item.state == OutboxState::Returned
            || entry.receipt_for.is_some()
            || entry.dispatch.is_some()
        {
            continue;
        }
        if entry.item.account != account {
            // Only a direct link to this local row crosses accounts.
            // Message-IDs and their copies are never compared across them.
            if source == ReplySource::Original(id) && entry.reply_of == Some(id) {
                review.queued.push(entry.item.id);
            }
            continue;
        }
        // Mirror store_draft: a restored answer can have no local reply_of
        // and still carry the first In-Reply-To from its saved draft.
        let Some(other) = entry
            .reply_of
            .map(ReplySource::Original)
            .or_else(|| entry.replaces.map(ReplySource::SavedDraft))
        else {
            continue;
        };
        if source == other
            || (review.parent.is_some()
                && storage
                    .message_location(message(other))?
                    .is_some_and(|location| location.account == account)
                && parent(storage, other)? == review.parent)
        {
            review.queued.push(entry.item.id);
        }
    }
    review.queued.sort_unstable();
    Ok(review)
}

impl Engine {
    pub(in crate::engine) fn reply_activity(
        &self,
        source: ReplySource,
    ) -> Result<ReplyActivity, Error> {
        read(&*self.shared.lock()?, source)
    }

    pub(in crate::engine) fn send_reviewed_reply(
        &self,
        draft: Draft,
        replaces: Option<MessageId>,
        timing: ReplyTiming,
        reviewed: &ReplyActivity,
    ) -> Result<(), Error> {
        let matches_source = match reviewed.source {
            ReplySource::Original(id) => draft.reply_of == Some(id),
            ReplySource::SavedDraft(id) => {
                draft.reply_of.is_none()
                    && replaces == Some(id)
                    && draft.account == reviewed.account
            }
        };
        if !matches_source || !reviewed.is_reply() {
            return Err(Error::ReplyActivityChanged);
        }
        let hold = match timing {
            ReplyTiming::Now => None,
            ReplyTiming::WithUndo { seconds } if (1..=86_400).contains(&seconds) => {
                Some(Hold::Undo(seconds))
            }
            ReplyTiming::WithUndo { .. } => {
                return Err(invalid(
                    "the undo window must be between 1 and 86400 seconds",
                ));
            }
            ReplyTiming::Later { at, server_hold } => {
                (at > self.shared.clock.now()).then_some(Hold::Until(Schedule { at, server_hold }))
            }
        };
        let account = draft.account;
        self.store_draft(
            draft,
            replaces,
            OutboxKind::Send,
            hold,
            None,
            Some(DraftCheck::Reply(reviewed)),
        )?;
        announce_queued(&self.shared, account)
    }
}
