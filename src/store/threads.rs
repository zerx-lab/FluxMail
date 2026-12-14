//! Local conversations and commands that operate on a selected set of messages.

use fluxmail_proto::Command;

use super::{Message, Store};

impl Store {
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
