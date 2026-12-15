//! Reader actions that verify or send only after a user acts on a message.

use fluxmail_proto::{Command, InvitationResponse, MessageId, Query, Response, UnsubscribeMethod};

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

    pub(crate) async fn unsubscribe_mail(
        self,
        id: MessageId,
    ) -> Result<UnsubscribeMethod, Message> {
        match self.request(Query::UnsubscribeMail { message: id }).await? {
            Response::UnsubscribeMail(method) => Ok(method),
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

    pub(crate) async fn respond_to_invitation(
        self,
        id: MessageId,
        response: InvitationResponse,
    ) -> Result<(), Message> {
        let account = self.message_summary(id).await?.account;
        self.send(Command::RespondToInvitation {
            account,
            message: id,
            response,
            comment: None,
        })
        .await
    }
}
