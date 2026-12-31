//! Local mail review and private records. Pages are invalidated by mail events.

pub(crate) mod templates;
pub(crate) mod views;

use super::{Message, Store};
use fluxmail_proto::{
    AccountId, AttachmentCache, Command, LocalMailCoverage, MailTask, MessageId, MessageRecord,
    OrganizerItem, OrganizerPage, OrganizerQuery, Query, Response, SearchScope, TaskLabelField,
    TaskStepChange, TaskStepSelection,
};

impl Store {
    pub(crate) async fn review_register(
        self,
        message: MessageId,
    ) -> Result<fluxmail_proto::ReviewRegister, Message> {
        match self.request(Query::ReviewRegister(message)).await? {
            Response::ReviewRegister(view) if view.message == message => Ok(view),
            _ => Err(Message::MailOperation),
        }
    }

    pub(crate) async fn save_mail_review(
        self,
        expected: fluxmail_proto::ReviewRegister,
        change: fluxmail_proto::ReviewEdit,
    ) -> Result<(), Message> {
        self.send(Command::SaveMailReview {
            expected: Box::new(expected),
            change,
        })
        .await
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

    /// A batch confirmation does not authorize a retry or a different issue.
    pub(crate) async fn unsubscribe_list_once(
        self,
        row: &fluxmail_proto::MessageSummary,
    ) -> Result<bool, Message> {
        match self
            .send(Command::UnsubscribeListOnce {
                message: row.id,
                expected: fluxmail_proto::SubscriptionKey::of(row),
            })
            .await
        {
            Ok(()) => Ok(true),
            Err(
                Message::Unsubscribe(fluxmail_proto::UnsubscribeError::Changed) | Message::NotFound,
            ) => Ok(false),
            Err(other) => Err(other),
        }
    }

    pub(crate) async fn organizer_page(
        self,
        query: OrganizerQuery,
    ) -> Result<OrganizerPage, Message> {
        match self.request(Query::Organizer(query)).await? {
            Response::Organizer(page) => Ok(page),
            _ => Err(Message::MailOperation),
        }
    }

    pub(crate) async fn task_labels(
        self,
        account: AccountId,
        field: TaskLabelField,
        text: String,
    ) -> Result<Vec<String>, Message> {
        match self
            .request(Query::TaskLabels {
                account,
                field,
                text,
            })
            .await?
        {
            Response::TaskLabels(labels) => Ok(labels),
            _ => Err(Message::MailOperation),
        }
    }

    pub(crate) async fn message_record(self, message: MessageId) -> Result<MessageRecord, Message> {
        match self.request(Query::MessageRecord(message)).await? {
            Response::MessageRecord(record) => Ok(record),
            _ => Err(Message::MailOperation),
        }
    }

    pub(crate) async fn save_record(
        self,
        message: MessageId,
        expected: MessageRecord,
        record: MessageRecord,
    ) -> Result<(), Message> {
        self.send(Command::SetMessageRecord {
            message,
            expected: Box::new(expected),
            record: Box::new(record),
        })
        .await
    }

    pub(crate) async fn save_task_versions(
        self,
        message: MessageId,
        expected: MessageRecord,
        record: MessageRecord,
        origins: Vec<usize>,
    ) -> Result<(), Message> {
        let origins = origins
            .into_iter()
            .map(u32::try_from)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| Message::Conflict)?;
        self.send(Command::SaveTaskVersions {
            message,
            expected: Box::new(expected),
            record: Box::new(record),
            origins,
        })
        .await
    }

    pub(crate) async fn set_selected_task(
        self,
        expected: OrganizerItem,
        task: Option<MailTask>,
    ) -> Result<(), Message> {
        self.set_task_source(expected, task, None).await
    }

    pub(crate) async fn set_task_source(
        self,
        expected: OrganizerItem,
        task: Option<MailTask>,
        hidden_folder: Option<fluxmail_proto::MailboxRole>,
    ) -> Result<(), Message> {
        self.send(Command::SetSelectedTask {
            expected: Box::new(expected),
            task,
            hidden_folder,
        })
        .await
    }

    pub(crate) async fn change_task_steps(
        self,
        account: AccountId,
        selections: Vec<TaskStepSelection>,
        change: TaskStepChange,
    ) -> Result<(), Message> {
        self.send(Command::ChangeTaskSteps {
            account,
            selections,
            change,
        })
        .await
    }

    pub(crate) async fn attachment_cache(
        self,
        account: Option<AccountId>,
    ) -> Result<AttachmentCache, Message> {
        let query = account.map_or(Query::AttachmentCache, Query::AccountAttachmentCache);
        match (account, self.request(query).await?) {
            (None, Response::AttachmentCache(state))
            | (Some(_), Response::AccountAttachmentCache(state)) => Ok(state),
            _ => Err(Message::MailOperation),
        }
    }

    pub(crate) async fn clear_attachment_cache(
        self,
        account: Option<AccountId>,
        expected: AttachmentCache,
    ) -> Result<(), Message> {
        self.send(Command::ClearAttachmentCacheChecked { account, expected })
            .await
            .map_err(|error| match error {
                Message::Conflict => Message::Label("organizer.cache.scope.changed"),
                other => other,
            })
    }
}
