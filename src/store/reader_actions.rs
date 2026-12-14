//! Reader actions that verify or send only after a user acts on a message.

use fluxmail_proto::{Command, MessageId, Query, Response, UnsubscribeMethod};

use super::{Message, Store};

impl Store {
    pub(crate) async fn unsubscribe_method(
        self,
        id: MessageId,
    ) -> Result<UnsubscribeMethod, Message> {
        match self
            .request(Query::UnsubscribeMethod { message: id })
            .await?
        {
            Response::UnsubscribeMethod(method) => Ok(method),
            _ => Err(Message::MailOperation),
        }
    }

    pub(crate) async fn confirm_unsubscribe(
        self,
        id: MessageId,
        method: UnsubscribeMethod,
    ) -> Result<(), Message> {
        self.send(Command::UnsubscribeConfirmed { id, method })
            .await
    }
}
