//! Local conversations and commands that operate on a selected set of messages.

use fluxmail_proto::{Command, Query, Response, ThreadId, ThreadNode};

use super::{Message, Store};

impl Store {
    /// Stored conversation members in reading order, breaking date ties by id.
    pub(crate) async fn conversation(self, id: ThreadId) -> Result<Vec<ThreadNode>, Message> {
        match self
            .request(Query::Thread { id })
            .await
            .map_err(mail_error)?
        {
            Response::Thread(mut nodes) => {
                nodes.sort_unstable_by_key(|node| (node.message.date, node.message.id));
                Ok(nodes)
            }
            _ => Err(Message::MailOperation),
        }
    }

    /// Explicitly asks the account's server for missing conversation members.
    pub(crate) async fn fetch_conversation(self, thread: ThreadId) -> Result<(), Message> {
        self.send(Command::FetchThread { thread })
            .await
            .map_err(mail_error)
    }

    pub(crate) async fn run_mail_batch(self, commands: Vec<Command>) -> Result<(), Message> {
        for command in commands {
            self.send(command).await.map_err(mail_error)?;
        }
        Ok(())
    }
}

fn mail_error(error: Message) -> Message {
    match error {
        Message::Conflict | Message::NotFound => Message::MailOperation,
        other => other,
    }
}
