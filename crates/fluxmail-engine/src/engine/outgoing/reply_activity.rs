//! Local duplicate-reply evidence for shared inboxes. Never go online and
//! never infer an answer from a subject, an Answered flag or a thread alone.
use std::collections::HashSet;

use fluxmail_proto::{
    Draft, MailboxRole, MessageId, OutboxKind, ReplyActivity, ReplyTiming, SentReply,
};

use super::{DraftContext, Engine, Hold, Schedule, announce_queued, invalid};
use crate::{Error, Storage};

pub(super) fn read(storage: &dyn Storage, original: MessageId) -> Result<ReplyActivity, Error> {
    let account = storage
        .message_location(original)?
        .ok_or(Error::MessageNotFound(original))?
        .account;
    let header = storage
        .message_links(original)?
        .and_then(|links| links.message_id)
        .filter(|id| !id.trim().is_empty());
    let folders: HashSet<_> = storage
        .mailboxes(Some(account))?
        .into_iter()
        .filter(|folder| folder.mailbox.role == MailboxRole::Sent)
        .map(|folder| folder.mailbox.id)
        .collect();
    let mut sent = Vec::new();
    if let Some(key) = header.as_deref() {
        let replies = storage.direct_replies(account, key)?;
        for message in storage.summaries(&replies)? {
            if message.id != original
                && message.account == account
                && !message.flags.draft
                && folders.contains(&message.mailbox)
            {
                sent.push(SentReply {
                    id: message.id,
                    mailbox: message.mailbox,
                    date: message.date,
                });
            }
        }
    }
    sent.sort_by_key(|row| (row.date, row.id));
    let mut queued = Vec::new();
    for entry in storage.outbox(Some(account))? {
        if entry.item.kind != OutboxKind::Send
            || entry.receipt_for.is_some()
            || entry.dispatch.is_some()
        {
            continue;
        }
        let Some(parent) = entry.reply_of else {
            continue;
        };
        if parent == original
            || (header.is_some()
                && storage
                    .message_location(parent)?
                    .is_some_and(|source| source.account == account)
                && storage
                    .message_links(parent)?
                    .and_then(|links| links.message_id)
                    == header)
        {
            queued.push(entry.item.id);
        }
    }
    queued.sort_unstable();
    Ok(ReplyActivity {
        original,
        account,
        sent,
        queued,
        comparable: header.is_some() && !folders.is_empty(),
    })
}

impl Engine {
    pub(in crate::engine) fn reply_activity(
        &self,
        original: MessageId,
    ) -> Result<ReplyActivity, Error> {
        read(&*self.shared.lock()?, original)
    }

    pub(in crate::engine) fn send_reviewed_reply(
        &self,
        draft: Draft,
        replaces: Option<MessageId>,
        timing: ReplyTiming,
        reviewed: &ReplyActivity,
    ) -> Result<(), Error> {
        if draft.reply_of != Some(reviewed.original) {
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
            DraftContext {
                header: None,
                activity: Some(reviewed),
            },
            None,
        )?;
        announce_queued(&self.shared, account)
    }
}
