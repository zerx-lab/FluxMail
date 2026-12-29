//! Local mail review and private records. Pages are invalidated by mail events.

use super::{Message, Store};
use fluxmail_proto::{LocalMailCoverage, MessageId, Query, Response, SearchScope};
use nsh_core::{
    notifications::{Notification, NotificationPermission},
    prelude::*,
};

impl Store {
    /// Mail content is only shown inside the app, never on the lock screen.
    pub(super) fn task_reminder(self, message: MessageId, subject: String, at: i64) {
        self.notifications.task(message, subject);
        let title = nsh_core::t!("organizer.task.alarm");
        let body = nsh_core::t!("organizer.task.due_now");
        let id = format!("task:{}:{at}", message.get());
        spawn(async move {
            if notification_permission().await == NotificationPermission::Granted {
                let _ = show_notification(Notification::new(id, title, body)).await;
            }
        });
    }

    pub(crate) async fn local_mail_coverage(
        self,
        scope: SearchScope,
    ) -> Result<LocalMailCoverage, Message> {
        match self.request(Query::LocalMailCoverage(scope)).await? {
            Response::LocalMailCoverage(coverage) => Ok(coverage),
            _ => Err(Message::MailOperation),
        }
    }
}
