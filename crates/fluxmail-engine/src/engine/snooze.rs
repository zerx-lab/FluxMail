//! Snoozing messages: hiding them from the lists of their folders until a
//! time, and the timer that brings them back. The same timer fires reply
//! reminders (see [`super::reminders`]) and runs retention policies (see
//! [`super::retention`]).
//!
//! The snooze lives in storage next to the message, so it survives a restart,
//! follows the message to another folder and goes with it when it is deleted.
//! It never reaches a server. One thread, started with the engine, waits
//! until the earliest snooze ends; adding a snooze wakes it to look again.
//!
//! The thread reads the time from the engine's clock and never sleeps: it
//! waits on its channel, so the engine can end it at once. The wait is only
//! a guess at the time left; every wake-up reads the clock again, so a clock
//! that jumps (or a machine that was asleep, which stops the timer's own
//! count) is noticed within [`MAX_WAIT`].

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use fluxmail_proto::{AccountId, Event, FlagChange, MailboxRole, MessageId};

use super::Engine;
use super::flags::change_flags;
use super::place::place;
use super::{calendar, reminders, retention};
use crate::Error;
use crate::shared::{Locked, Shared};

/// The longest the timer waits in one go while a snooze is pending.
const MAX_WAIT: Duration = Duration::from_secs(60);

/// How long the timer waits before it tries again after a failure.
const RETRY: Duration = Duration::from_secs(30);

/// What the engine tells the snooze timer.
pub(crate) enum Tick {
    /// Look at the snoozes again: one was added, or the clock moved.
    Rescan,
    /// End the thread.
    Stop,
}

impl Engine {
    /// Hides the messages from the lists until `until`; `None` brings them
    /// back as they are. A time that has passed ends the snooze at once.
    pub(super) fn snooze(&self, messages: Vec<MessageId>, until: Option<i64>) -> Result<(), Error> {
        {
            let mut storage = self.shared.lock()?;
            // Find every message before changing any: one unknown id refuses
            // the whole command.
            let ids: Vec<MessageId> = place(&*storage, messages)?
                .into_iter()
                .map(|message| message.id)
                .collect();
            let changed = match until {
                Some(_) => {
                    crate::ops::ensure_durable(&*storage, &ids)?;
                    storage.set_snoozed(&ids, until)?
                }
                None => storage.end_snoozes(&ids, self.shared.clock.now())?,
            };
            if !changed.is_empty() {
                storage.publish(Event::MessagesUpserted(changed));
            }
            end_due(&self.shared, &mut storage)?;
        }
        self.shared.wake_snooze_timer();
        Ok(())
    }
}

/// Brings back every message whose snooze has ended: it is unread again,
/// which the server learns of like any flag change, and the subscribers hear
/// of it with [`Event::MessagesUpserted`], then [`Event::NewMail`] per
/// account. A message thrown away or marked as spam meanwhile only loses its
/// snooze: the person is done with it.
fn end_due(shared: &Arc<Shared>, storage: &mut Locked<'_>) -> Result<(), Error> {
    let now = shared.clock.now();
    let due = storage.snoozed_until(now)?;
    if due.is_empty() {
        return Ok(());
    }
    // Look every message up before changing any, so a failure leaves the
    // snoozes for the next round.
    let placed = place(&**storage, due)?;
    let mut done_with = Vec::new();
    let mut returning = Vec::with_capacity(placed.len());
    let mut arrived: BTreeMap<AccountId, Vec<MessageId>> = BTreeMap::new();
    for message in placed {
        let discarded = storage
            .mailbox(message.location.mailbox)?
            .is_some_and(|stored| {
                matches!(stored.mailbox.role, MailboxRole::Trash | MailboxRole::Junk)
            });
        if discarded {
            done_with.push(message.id);
        } else {
            arrived
                .entry(message.location.account)
                .or_default()
                .push(message.id);
            returning.push(message);
        }
    }
    let ids: Vec<MessageId> = returning.iter().map(|message| message.id).collect();
    let mut back = storage.set_snoozed(&done_with, None)?;
    back.extend(storage.end_snoozes(&ids, now)?);
    storage.publish(Event::MessagesUpserted(back));
    if returning.is_empty() {
        return Ok(());
    }
    let unread = FlagChange {
        seen: Some(false),
        ..FlagChange::default()
    };
    change_flags(shared, storage, returning, &unread)?;
    for (account, messages) in arrived {
        storage.publish_new_mail(account, messages);
    }
    Ok(())
}

/// Ends the snoozes due now, fires the reply reminders that came due and
/// runs the retention policies that are due; how long until the next of any
/// of them, `None` when nothing waits.
fn round(shared: &Arc<Shared>) -> Result<Option<Duration>, Error> {
    let mut storage = shared.lock()?;
    end_due(shared, &mut storage)?;
    let reminder = reminders::check(shared, &mut storage)?;
    let task = super::organizer::reminders(shared, &mut storage)?;
    let retention = retention::check(shared, &mut storage)?;
    let calendar = calendar::check_reminders(shared, &mut storage)?;
    let now = shared.clock.now();
    let next = [storage.next_snooze()?, reminder, task, retention, calendar]
        .into_iter()
        .flatten()
        .min();
    Ok(next.map(|at| {
        Duration::from_secs(u64::try_from(at.saturating_sub(now)).unwrap_or(0)).min(MAX_WAIT)
    }))
}

/// [`round`], with a failure logged and answered by a short wait.
pub(crate) fn pass(shared: &Arc<Shared>) -> Option<Duration> {
    round(shared).unwrap_or_else(|error| {
        log::warn!("cannot end the snoozes that are due: {error}");
        Some(RETRY)
    })
}

/// The timer thread: waits `first` (for ever when `None`) for the engine to
/// say anything, then ends the due snoozes and waits for the next one.
pub(crate) fn run(shared: &Arc<Shared>, inbox: &Receiver<Tick>, first: Option<Duration>) {
    let mut wait = first;
    loop {
        let tick = match wait {
            Some(wait) => inbox.recv_timeout(wait),
            None => inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match tick {
            Ok(Tick::Rescan) | Err(RecvTimeoutError::Timeout) => {}
            Ok(Tick::Stop) | Err(RecvTimeoutError::Disconnected) => return,
        }
        wait = pass(shared);
    }
}

#[cfg(test)]
mod tests;
