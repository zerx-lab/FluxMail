//! Reply reminders: "if nobody answers this sent message by then, tell me".
//!
//! The reminder lives in storage next to the message and never reaches a
//! server. Until it comes due the message's follow-up date is the reminder's
//! time (the same field a Graph flag fills, which sync leaves alone while
//! the reminder holds it). When the time comes the snooze timer (see
//! [`super::snooze`]) looks at the message's conversation: an answer from
//! anyone but the account ends the reminder, silence fires it. An answer
//! that arrives first ends it at the end of the sync round that stores it.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use fluxmail_proto::{
    AccountId, Event, FollowUp, MailboxRole, MessageId, MessageSummary, ReplyReminder,
};

use super::Engine;
use crate::shared::{Ctx, Locked, Shared};
use crate::{Error, Storage};

mod audience;
pub(super) use audience::with_evidence;
pub(super) use audience::{audience, confirmed, restored_recipients, valid_required};

impl Engine {
    pub(super) fn reply_reminders(&self) -> Result<Vec<ReplyReminder>, Error> {
        Ok(self.shared.lock()?.reply_reminders()?)
    }

    pub(super) fn set_reply_reminder(&self, message: MessageId, due: i64) -> Result<(), Error> {
        self.set_reply_audience(message, due, None)
    }

    pub(super) fn reply_audience(
        &self,
        message: MessageId,
    ) -> Result<fluxmail_proto::ReplyAudience, Error> {
        audience(&*self.shared.lock()?, message)
    }

    pub(super) fn set_reply_audience(
        &self,
        message: MessageId,
        due: i64,
        selection: Option<(&fluxmail_proto::ReplyAudience, &[String])>,
    ) -> Result<(), Error> {
        {
            let mut storage = self.shared.lock()?;
            if due <= self.shared.clock.now() {
                return Err(Error::InvalidReminder(
                    "the time of a reply reminder must be in the future".to_owned(),
                ));
            }
            let summary = storage
                .summaries(&[message])?
                .into_iter()
                .next()
                .ok_or(Error::MessageNotFound(message))?;
            let sent = storage
                .mailbox(summary.mailbox)?
                .is_some_and(|stored| stored.mailbox.role == MailboxRole::Sent);
            if !sent {
                return Err(Error::InvalidReminder(
                    "only a sent message can have a reply reminder".to_owned(),
                ));
            }
            if let Some((expected, required)) = selection {
                let now = audience(&*storage, message)?;
                if &now != expected {
                    return Err(Error::RecordChanged);
                }
                if !valid_required(required)
                    || !audience::visible(&now, required)
                    || confirmed(&now, required)
                {
                    return Err(Error::InvalidReminder(
                        "check the people still expected to reply".to_owned(),
                    ));
                }
            }
            crate::ops::ensure_durable(&*storage, &[message])?;
            storage.put_reply_reminder_for(
                &ReplyReminder {
                    message,
                    account: summary.account,
                    due,
                    fired: false,
                },
                selection.map(|(_, required)| required),
            )?;
            let waiting = FollowUp {
                due: Some(due),
                completed: None,
            };
            let changed = storage.set_follow_ups(&[(message, Some(waiting))])?;
            storage.publish(Event::MessagesUpserted(changed));
            announce(&storage)?;
        }
        self.shared.wake_snooze_timer();
        Ok(())
    }

    pub(super) fn cancel_reply_reminder(&self, message: MessageId) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        if !storage
            .reply_reminders()?
            .iter()
            .any(|held| held.message == message)
        {
            return Err(Error::ReminderNotFound(message));
        }
        end(&mut storage, &[message])?;
        announce(&storage)
    }
}

/// Fires the reminders that came due without an answer and ends those whose
/// conversation has one; when the next reminder comes due, `None` when none
/// waits.
pub(crate) fn check(shared: &Shared, storage: &mut Locked<'_>) -> Result<Option<i64>, Error> {
    let now = shared.clock.now();
    // The initial timer pass runs before the app can subscribe. Keep an
    // unanswered reminder pending until someone can receive FollowUpNeeded.
    // A reply found during downtime still ends the reminder immediately.
    let heard = shared.subscriber_count() > 0;
    let mut next: Option<i64> = None;
    let mut answered = Vec::new();
    let mut fired = Vec::new();
    let mut own = BTreeMap::new();
    for reminder in storage.reply_reminders()? {
        if reminder.fired {
            continue;
        }
        if reminder.due > now {
            next = Some(next.map_or(reminder.due, |soonest| soonest.min(reminder.due)));
            continue;
        }
        if replied(&**storage, &reminder, &mut own)? {
            answered.push(reminder.message);
        } else if heard {
            fired.push(reminder);
        }
    }
    if answered.is_empty() && fired.is_empty() {
        return Ok(next);
    }
    for reminder in &fired {
        storage.put_reply_reminder(&ReplyReminder {
            fired: true,
            ..*reminder
        })?;
    }
    end(storage, &answered)?;
    announce(storage)?;
    if !fired.is_empty() {
        storage.publish(Event::FollowUpNeeded {
            messages: fired.iter().map(|reminder| reminder.message).collect(),
        });
    }
    Ok(next)
}

/// Ends the reminders of the account whose conversation holds an answer
/// now: the worker calls it after each round, so that an answer ends the
/// reminder whichever folder or driver brought it.
pub(crate) fn cancel_answered(ctx: &Ctx<'_>) -> Result<(), Error> {
    let mut storage = ctx.lock()?;
    let mut own = BTreeMap::new();
    let mut answered = Vec::new();
    for reminder in storage.reply_reminders()? {
        if reminder.account == ctx.account && replied(&*storage, &reminder, &mut own)? {
            answered.push(reminder.message);
        }
    }
    if answered.is_empty() {
        return Ok(());
    }
    end(&mut storage, &answered)?;
    announce(&storage)
}

/// Whether the conversation of the reminder's message holds an answer.
pub(super) fn replied(
    storage: &dyn Storage,
    reminder: &ReplyReminder,
    own: &mut BTreeMap<AccountId, Vec<String>>,
) -> Result<bool, Error> {
    let Some(sent) = storage.summaries(&[reminder.message])?.into_iter().next() else {
        return Ok(false);
    };
    let required = storage.required_replies(reminder.message)?;
    if !required.is_empty() {
        let replies = audience::for_reminder(storage, &sent, reminder)?;
        return Ok(confirmed(&replies, &required));
    }
    let addresses = own_addresses(storage, sent.account, own)?;
    Ok(storage
        .thread(sent.thread)?
        .iter()
        .any(|message| answers(&sent, message, addresses)))
}

/// Whether `message` answers `sent`: somebody else wrote it, after `sent`.
fn answers(sent: &MessageSummary, message: &MessageSummary, own: &[String]) -> bool {
    message.id != sent.id
        && message.date >= sent.date
        && message.from.as_ref().is_some_and(|from| {
            !own.iter()
                .any(|address| address.eq_ignore_ascii_case(from.address.trim()))
        })
}

/// The addresses the account writes as, lowercase.
fn own_addresses<'a>(
    storage: &dyn Storage,
    account: AccountId,
    cache: &'a mut BTreeMap<AccountId, Vec<String>>,
) -> Result<&'a [String], Error> {
    let addresses = match cache.entry(account) {
        Entry::Occupied(known) => known.into_mut(),
        Entry::Vacant(slot) => {
            let mut addresses: Vec<String> = storage
                .identities(Some(account))?
                .into_iter()
                .map(|identity| identity.address.as_str().to_lowercase())
                .collect();
            if let Some(account) = storage.account(account)? {
                addresses.push(account.address.as_str().to_lowercase());
            }
            slot.insert(addresses)
        }
    };
    Ok(addresses.as_slice())
}

/// Deletes the reminders of `messages` and the follow-up dates they set.
fn end(storage: &mut Locked<'_>, messages: &[MessageId]) -> Result<(), Error> {
    if messages.is_empty() {
        return Ok(());
    }
    for message in messages {
        storage.delete_reply_reminder(*message)?;
    }
    let cleared: Vec<(MessageId, Option<FollowUp>)> =
        messages.iter().map(|message| (*message, None)).collect();
    let changed = storage.set_follow_ups(&cleared)?;
    storage.publish(Event::MessagesUpserted(changed));
    Ok(())
}

/// Tells the subscribers the reminders as they are now.
pub(super) fn announce(storage: &Locked<'_>) -> Result<(), Error> {
    storage.publish(Event::ReplyRemindersChanged(storage.reply_reminders()?));
    Ok(())
}

#[cfg(test)]
mod tests;
