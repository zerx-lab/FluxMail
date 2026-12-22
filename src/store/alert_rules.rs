//! Which new mail alerts the person, when it keeps quiet, and what a system
//! notification says about it.
//!
//! These are preferences of this device. Which folders announce their mail
//! and who is an important contact are the engine's settings
//! ([`fluxmail_proto::NewMailSettings`]), and mail of muted conversations or
//! held senders is never announced by the engine in the first place.

use fluxmail_proto::{Command, EmailAddress, MailboxId, MessageId};
use nsh_core::notifications::Notification;
use serde::{Deserialize, Serialize};

use super::{IncomingMailAlert, Message, Store};
use crate::ui;

/// How many messages one notification names; the rest are counted.
pub(super) const LISTED: usize = 3;

const DAY_MINUTES: u16 = 24 * 60;

/// What a notification's id starts with, before the message's id.
const NOTICE: &str = "mail:";

/// Which new mail alerts the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum AlertScope {
    #[default]
    All,
    /// Mail from an important contact or written by a person.
    Important,
    Off,
}

impl AlertScope {
    pub(super) fn picks(self, vip: bool, personal: bool) -> bool {
        match self {
            Self::All => true,
            Self::Important => vip || personal,
            Self::Off => false,
        }
    }
}

/// What a system notification shows, on the lock screen too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum AlertContent {
    /// The sender, the subject and the beginning of the text.
    #[default]
    Full,
    Sender,
}

/// The hours without alerts, in minutes of the local day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct QuietHours {
    pub(crate) enabled: bool,
    pub(crate) start: u16,
    /// The first minute with alerts again. At or before `start` it is the
    /// next day's, so the same time twice is the whole day.
    pub(crate) end: u16,
}

impl Default for QuietHours {
    fn default() -> Self {
        Self {
            enabled: false,
            start: 22 * 60,
            end: 7 * 60,
        }
    }
}

impl QuietHours {
    /// Whether the quiet hours end on the day after they start.
    pub(crate) fn overnight(self) -> bool {
        self.end <= self.start
    }

    fn covers(self, minute: u16) -> bool {
        self.enabled
            && if self.overnight() {
                minute >= self.start || minute < self.end
            } else {
                (self.start..self.end).contains(&minute)
            }
    }

    pub(super) fn now(self) -> bool {
        self.enabled && ui::minute_of_day().is_some_and(|minute| self.covers(minute))
    }
}

/// The person's choices on this device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct AlertRules {
    pub(crate) scope: AlertScope,
    pub(crate) content: AlertContent,
    pub(crate) quiet: QuietHours,
}

impl AlertRules {
    /// The rules with times of day only, whatever was saved.
    pub(super) fn checked(mut self) -> Self {
        self.quiet.start %= DAY_MINUTES;
        self.quiet.end %= DAY_MINUTES;
        self
    }
}

/// Whether the lines a notification shows of `alert` could hold a sign-in
/// code: each has a digit.
pub(super) fn may_show_code(alert: &IncomingMailAlert) -> bool {
    let digit = |line: &str| line.chars().any(char::is_numeric);
    digit(&alert.subject) || alert.preview.as_deref().is_some_and(digit)
}

/// Says `key` in place of what `alert` quotes from the message: the lock
/// screen shows notifications to anyone.
pub(super) fn withhold(alert: &mut IncomingMailAlert, key: &'static str) {
    alert.subject = nsh_core::t!(key).into();
    alert.preview = None;
}

/// The notification for `count` messages that arrived together, of which
/// `newest` are the first few, newest first. Pressing it opens the newest.
pub(super) fn notice(
    newest: &[IncomingMailAlert],
    count: usize,
    content: AlertContent,
) -> Option<Notification> {
    let first = newest.first()?;
    let id = format!("{NOTICE}{}", first.message_id?.get());
    if count == 1 {
        let body = match content {
            AlertContent::Sender => nsh_core::t!("notifications.notice.one"),
            AlertContent::Full => match &first.preview {
                Some(preview) if *preview != first.subject => {
                    format!("{}\n{preview}", first.subject)
                }
                _ => first.subject.to_string(),
            },
        };
        return Some(Notification::new(id, first.sender_name.to_string(), body));
    }
    let mut lines: Vec<String> = Vec::with_capacity(newest.len() + 1);
    for alert in newest {
        let line = match content {
            AlertContent::Full => nsh_core::t!(
                "notifications.notice.line",
                sender = alert.sender_name,
                subject = alert.subject
            ),
            AlertContent::Sender => alert.sender_name.to_string(),
        };
        // Two messages of one sender name them once.
        if content == AlertContent::Full || !lines.contains(&line) {
            lines.push(line);
        }
    }
    if count > newest.len() {
        lines.push(nsh_core::t!(
            "notifications.notice.more",
            count = count - newest.len()
        ));
    }
    Some(Notification::new(
        id,
        nsh_core::t!("notifications.notice.many", count = count),
        lines.join("\n"),
    ))
}

/// The message the notification called `id` opens.
pub(super) fn noticed_message(id: &str) -> Option<MessageId> {
    id.strip_prefix(NOTICE)?.parse().ok().map(MessageId::new)
}

impl Store {
    /// Says whether a folder announces its new mail; `None` leaves it to the
    /// default, where only an inbox does.
    pub(crate) async fn set_mailbox_notify(
        self,
        mailbox: MailboxId,
        notify: Option<bool>,
    ) -> Result<(), Message> {
        self.send(Command::SetMailboxNotify { mailbox, notify })
            .await
    }

    pub(crate) async fn set_vip_senders(self, addresses: Vec<EmailAddress>) -> Result<(), Message> {
        self.send(Command::SetVipSenders { addresses }).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quiet(start: u16, end: u16) -> QuietHours {
        QuietHours {
            enabled: true,
            start,
            end,
        }
    }

    #[test]
    fn quiet_hours_can_cross_midnight() {
        let night = quiet(22 * 60, 7 * 60);
        for minute in [22 * 60, 23 * 60 + 59, 0, 6 * 60 + 59] {
            assert!(night.covers(minute), "{minute}");
        }
        for minute in [7 * 60, 12 * 60, 21 * 60 + 59] {
            assert!(!night.covers(minute), "{minute}");
        }
        let lunch = quiet(12 * 60, 13 * 60);
        assert!(lunch.covers(12 * 60) && lunch.covers(12 * 60 + 59));
        assert!(!lunch.covers(13 * 60) && !lunch.covers(0));
        let until_midnight = quiet(22 * 60, 0);
        assert!(until_midnight.covers(DAY_MINUTES - 1) && !until_midnight.covers(0));
    }

    #[test]
    fn quiet_hours_with_one_time_last_the_day_and_off_covers_nothing() {
        let day = quiet(8 * 60, 8 * 60);
        assert!((0..DAY_MINUTES).all(|minute| day.covers(minute)));
        let off = QuietHours {
            enabled: false,
            ..day
        };
        assert!(!(0..DAY_MINUTES).any(|minute| off.covers(minute)));
    }

    #[test]
    fn the_important_scope_takes_either_mark() {
        use AlertScope::{All, Important, Off};
        assert!(Important.picks(true, false) && Important.picks(false, true));
        assert!(!Important.picks(false, false) && All.picks(false, false));
        assert!(!Off.picks(true, true));
    }

    #[test]
    fn saved_rules_keep_what_an_older_or_broken_file_lacks() {
        let rules: AlertRules =
            serde_json::from_str(r#"{"scope":"important","quiet":{"enabled":true,"start":1500}}"#)
                .unwrap();
        let rules = rules.checked();
        assert_eq!(rules.scope, AlertScope::Important);
        assert_eq!(rules.content, AlertContent::Full);
        assert_eq!(rules.quiet, quiet(60, 7 * 60));
    }
}
