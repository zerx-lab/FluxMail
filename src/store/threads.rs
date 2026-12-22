//! Local conversations and commands that operate on a selected set of messages.

use fluxmail_proto::{
    AccountId, Command, CorrespondenceCursor, CorrespondencePage, MessageId, Query, RemoteSearch,
    Response, Search, SearchCriteria, SearchCursor, SearchScope, ThreadId,
};

use super::{Message, Store};

const PAGE_SIZE: u32 = 20;

impl Store {
    /// One page of the other stored messages, newest first.
    pub(crate) async fn conversation(
        self,
        id: ThreadId,
        exclude: MessageId,
        after: Option<CorrespondenceCursor>,
    ) -> Result<CorrespondencePage, Message> {
        match self
            .request(Query::ThreadPage {
                id,
                exclude,
                after,
                limit: PAGE_SIZE,
            })
            .await
            .map_err(mail_error)?
        {
            Response::ThreadPage(page) => Ok(page),
            _ => Err(Message::MailOperation),
        }
    }

    /// Explicitly asks the account's server for missing conversation members.
    pub(crate) async fn fetch_conversation(self, thread: ThreadId) -> Result<(), Message> {
        self.send(Command::FetchThread { thread })
            .await
            .map_err(mail_error)
    }

    /// Server From searches can also match display names and partial addresses.
    /// The reader shows only exact matches from the resulting stored envelopes.
    pub(crate) async fn fetch_sender_history(
        self,
        account: AccountId,
        address: String,
        cursor: Option<SearchCursor>,
    ) -> Result<Option<SearchCursor>, Message> {
        let request = Search {
            scope: SearchScope::Account(account),
            criteria: SearchCriteria {
                from: Some(address),
                ..SearchCriteria::default()
            },
            remote: true,
            limit: PAGE_SIZE,
            cursor,
        };
        let Response::Search(result) = self
            .request(Query::Search(request))
            .await
            .map_err(mail_error)?
        else {
            return Err(Message::MailOperation);
        };
        match result.remote {
            RemoteSearch::Complete => Ok(result.next),
            RemoteSearch::Failed(error) => Err(mail_error(super::describe(&error))),
            RemoteSearch::NotRequested => Err(Message::MailOperation),
        }
    }

    /// Runs `commands` in order up to the first that fails; also returns how
    /// many went through.
    pub(crate) async fn run_mail_batch(self, commands: &[Command]) -> (usize, Result<(), Message>) {
        for (done, command) in commands.iter().enumerate() {
            if let Err(error) = self.send_mail(command.clone()).await {
                return (done, Err(error));
            }
        }
        (commands.len(), Ok(()))
    }
}

fn mail_error(error: Message) -> Message {
    match error {
        Message::Conflict | Message::NotFound => Message::MailOperation,
        other => other,
    }
}
