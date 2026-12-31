//! Reply reminders for sent messages, and snoozing a message until a time.

use fluxmail_proto::{Command, MessageId, Query, ReplyAudience, ReplyReminder, Response};

use super::{Message, Store};

impl Store {
    pub(crate) async fn reply_audience(self, message: MessageId) -> Result<ReplyAudience, Message> {
        match self.request(Query::ReplyAudience(message)).await? {
            Response::ReplyAudience(data) if data.message == message => Ok(data),
            _ => Err(Message::MailOperation),
        }
    }

    pub(crate) async fn require_replies(
        self,
        expected: ReplyAudience,
        due: i64,
        required: Vec<String>,
    ) -> Result<(), Message> {
        self.send(Command::SetReplyAudience {
            expected: Box::new(expected),
            due,
            required,
        })
        .await
    }

    /// How many reminders have fired and wait for follow-up (tracked).
    pub(crate) fn fired_reminders(self) -> u32 {
        self.reply_reminders.with(|reminders| {
            u32::try_from(reminders.iter().filter(|reminder| reminder.fired).count())
                .unwrap_or(u32::MAX)
        })
    }

    /// The reminder on a message, if one is set (tracked where read).
    pub(crate) fn reply_reminder(self, message: MessageId) -> Option<ReplyReminder> {
        self.reply_reminders.with(|reminders| {
            reminders
                .iter()
                .find(|reminder| reminder.message == message)
                .copied()
        })
    }

    /// Sets a reminder to follow up on a sent message at `due` (Unix seconds).
    pub(crate) async fn set_reply_reminder(
        self,
        message: MessageId,
        due: i64,
    ) -> Result<(), Message> {
        self.send(Command::SetReplyReminder { message, due }).await
    }

    /// Takes back a reply reminder.
    pub(crate) async fn cancel_reply_reminder(self, message: MessageId) -> Result<(), Message> {
        self.send(Command::CancelReplyReminder { message }).await
    }

    /// Hides messages until `until`; `None` brings them back now.
    pub(crate) async fn snooze(
        self,
        messages: Vec<MessageId>,
        until: Option<i64>,
    ) -> Result<(), Message> {
        self.send(Command::Snooze { messages, until }).await
    }
}
