//! Reply reminders and local tasks are independent. Only an alert for
//! the same message at the same instant can satisfy both of them.

use std::collections::{HashMap, HashSet};

use fluxmail_proto::{AccountId, MailboxRole, MessageId, ReplyReminder};
use nsh_core::{
    notifications::{Notification, NotificationPermission},
    prelude::*,
};

use super::MailAlerts;
use crate::store::{
    AlertScope, Message,
    notifications::{FollowUpNotice, FollowUpSource},
};

struct Due {
    reminder: ReplyReminder,
    shown: bool,
}

/// Track only the currently fired reply reminders. The engine sends their
/// new snapshot immediately before FollowUpNeeded. A snapshot on its own
/// (including the startup snapshot) must never reannounce an old reminder.
#[derive(Default)]
pub(super) struct FollowUps {
    replies: HashMap<MessageId, Due>,
}

impl MailAlerts {
    pub(super) fn update_replies(self, reminders: &[ReplyReminder]) {
        self.follow_ups.with(|state| {
            let prior = std::mem::take(&mut state.replies);
            for &reminder in reminders.iter().filter(|r| r.fired) {
                let shown = prior
                    .get(&reminder.message)
                    .is_some_and(|old| old.reminder == reminder && old.shown);
                state
                    .replies
                    .insert(reminder.message, Due { reminder, shown });
            }
        });
        self.close_prior_replies(|reminder| {
            self.follow_ups.with(|state| {
                state
                    .replies
                    .get(&reminder.message)
                    .is_none_or(|due| due.reminder != *reminder)
            })
        });
        self.clear_answered();
    }

    /// The system may still be showing a notification from a previous
    /// launch. Before the store applies this event, its old snapshot tells
    /// us which reply deadlines just expired. Never close a task by id.
    fn close_prior_replies(self, gone: impl Fn(&ReplyReminder) -> bool) {
        let prior: Vec<_> = self.store.reply_reminders.with_untracked(|known| {
            known
                .iter()
                .filter(|r| r.fired && gone(r))
                .map(|r| FollowUpNotice {
                    message: r.message,
                    at: r.due,
                    source: FollowUpSource::Reply,
                })
                .collect()
        });
        for item in prior {
            // Current notices are handled by clear_answered. A combined
            // notice remains active for the task, even after a reply.
            if !self.store.notifications.has_follow_up(item) {
                close_notification(item.system_id());
            }
        }
    }

    fn clear_answered(self) {
        self.store.notifications.clear_follow_ups(|item| {
            item.source == FollowUpSource::Reply
                && self.follow_ups.with(|state| {
                    state
                        .replies
                        .get(&item.message)
                        .is_none_or(|due| due.reminder.due != item.at)
                })
        });
    }

    pub(super) fn forget_reply_account(self, account: AccountId) {
        let mut removed: Vec<_> = self.store.reply_reminders.with_untracked(|reminders| {
            reminders
                .iter()
                .filter(|r| r.account == account)
                .map(|r| r.message)
                .collect()
        });
        // A late press must look up the current message rather than use a
        // summary cached before this account was removed.
        self.summaries.with(|cache| {
            cache.by_id.retain(|id, mail| {
                if mail.account == account {
                    removed.push(*id);
                    return false;
                }
                true
            });
            cache.order.retain(|id| cache.by_id.contains_key(id));
        });
        self.forget_follow_ups(&removed);
    }

    pub(super) fn forget_follow_ups(self, ids: &[MessageId]) {
        self.follow_ups.with(|state| {
            for id in ids {
                state.replies.remove(id);
            }
        });
        let ids: HashSet<_> = ids.iter().copied().collect();
        self.close_prior_replies(|r| ids.contains(&r.message));
        self.store
            .notifications
            .clear_follow_ups(|item| ids.contains(&item.message));
    }

    pub(super) fn unanswered(self, messages: &[MessageId]) {
        let waiting: Vec<_> = self.follow_ups.with(|state| {
            messages
                .iter()
                .filter_map(|id| {
                    let pending = state.replies.get(id)?;
                    (!pending.shown).then_some(pending.reminder)
                })
                .collect()
        });
        self.spawn_task(async move {
            for reminder in waiting {
                let message = reminder.message;
                let summary = self.store.message_summary(message).await;
                // A reply, cancellation or reschedule can arrive while
                // looking up the subject. A task may have rung meanwhile.
                let subject = match &summary {
                    Ok(mail)
                        if mail.account != reminder.account
                            || mail.flags.draft
                            || untracked(|| self.store.managed_folder(mail.mailbox))
                                .is_some_and(|folder| {
                                    matches!(
                                        folder.role,
                                        MailboxRole::Trash
                                            | MailboxRole::Junk
                                            | MailboxRole::Drafts
                                    )
                                }) =>
                    {
                        continue;
                    }
                    Ok(mail) => Some(mail.subject.as_str()),
                    Err(Message::NotFound) => continue,
                    Err(_) => None,
                };
                let show = self.follow_ups.with(|state| {
                    let Some(due) = state.replies.get_mut(&message) else {
                        return false;
                    };
                    due.reminder == reminder && !std::mem::replace(&mut due.shown, true)
                });
                if show {
                    self.present_follow_up(
                        FollowUpNotice {
                            message,
                            at: reminder.due,
                            source: FollowUpSource::Reply,
                        },
                        subject,
                    );
                }
            }
        });
    }

    pub(super) fn task_due(self, message: MessageId, at: i64, subject: &str) {
        let shown = self.follow_ups.with(|state| {
            state.replies.get_mut(&message).is_some_and(|due| {
                due.reminder.due == at && std::mem::replace(&mut due.shown, true)
            })
        });
        if shown {
            self.store.notifications.keep_task(message, at);
        } else {
            self.present_follow_up(
                FollowUpNotice {
                    message,
                    at,
                    source: FollowUpSource::Task,
                },
                Some(subject),
            );
        }
    }

    fn permits_system_reminders(self) -> bool {
        untracked(|| {
            let rules = self.prefs.alert_rules();
            rules.scope != AlertScope::Off
                && !rules.quiet.now()
                && self.prefs.mail_notification().uses_system()
        })
    }

    fn present_follow_up(self, item: FollowUpNotice, subject: Option<&str>) {
        let notices = self.store.notifications;
        if notices.has_follow_up(item) {
            return;
        }
        notices.task(item, subject);
        if !self.permits_system_reminders() {
            return;
        }
        self.spawn_task(async move {
            // Never prompt for permission or send mail content to the lock
            // screen. The actionable in-app notice remains available.
            if notification_permission().await == NotificationPermission::Granted
                && self.permits_system_reminders()
                && let Some(item) = notices.pending_follow_up(item)
            {
                let id = item.system_id();
                let (title, body) = item.labels();
                let _ = show_notification(Notification::new(
                    id,
                    nsh_core::t!(title),
                    nsh_core::t!(body),
                ))
                .await;
            }
        });
    }
}

pub(super) fn pressed(id: &str) -> Option<(MessageId, i64)> {
    let (message, at) = id
        .strip_prefix("task:")
        .or_else(|| id.strip_prefix("reply:"))?
        .split_once(':')?;
    let message = message.parse::<i64>().ok()?;
    let at = at.parse::<i64>().ok()?;
    (message > 0 && at > 0).then_some((MessageId::new(message), at))
}
