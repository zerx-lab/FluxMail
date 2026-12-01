//! Sending: composing, the outbox, identities, receipts and unsubscribing.
//!
//! Not implemented yet. Each method below answers one proto command or
//! query and is filled in by the sending slice, with the [`Submitter`]
//! (SMTP), a store session's `submit` (JMAP, Graph) and the outbox in
//! [`Storage`](crate::Storage); the dispatch in `engine.rs` needs no change.
//!
//! [`Submitter`]: crate::Submitter

use fluxmail_proto::{
    AccountId, Draft, Identity, IdentityFields, IdentityId, MessageId, OutboxId, OutboxItem,
};

use super::Engine;
use crate::Error;

impl Engine {
    /// [`Query::Identities`](fluxmail_proto::Query::Identities).
    pub(super) fn identities(&self) -> Result<Vec<Identity>, Error> {
        Err(Error::Pending("Identities"))
    }

    /// [`Query::Outbox`](fluxmail_proto::Query::Outbox).
    pub(super) fn outbox(&self) -> Result<Vec<OutboxItem>, Error> {
        Err(Error::Pending("Outbox"))
    }

    /// [`Command::AddIdentity`](fluxmail_proto::Command::AddIdentity).
    pub(super) fn add_identity(
        &self,
        _account: AccountId,
        _fields: IdentityFields,
    ) -> Result<(), Error> {
        Err(Error::Pending("AddIdentity"))
    }

    /// [`Command::UpdateIdentity`](fluxmail_proto::Command::UpdateIdentity).
    pub(super) fn update_identity(
        &self,
        _id: IdentityId,
        _fields: IdentityFields,
    ) -> Result<(), Error> {
        Err(Error::Pending("UpdateIdentity"))
    }

    /// [`Command::RemoveIdentity`](fluxmail_proto::Command::RemoveIdentity).
    pub(super) fn remove_identity(&self, _id: IdentityId) -> Result<(), Error> {
        Err(Error::Pending("RemoveIdentity"))
    }

    /// [`Command::SendMessage`](fluxmail_proto::Command::SendMessage).
    pub(super) fn send_message(
        &self,
        _draft: Draft,
        _replaces: Option<MessageId>,
    ) -> Result<(), Error> {
        Err(Error::Pending("SendMessage"))
    }

    /// [`Command::SaveDraft`](fluxmail_proto::Command::SaveDraft).
    pub(super) fn save_draft(
        &self,
        _draft: Draft,
        _replaces: Option<MessageId>,
    ) -> Result<(), Error> {
        Err(Error::Pending("SaveDraft"))
    }

    /// [`Command::CancelOutgoing`](fluxmail_proto::Command::CancelOutgoing).
    pub(super) fn cancel_outgoing(&self, _id: OutboxId) -> Result<(), Error> {
        Err(Error::Pending("CancelOutgoing"))
    }

    /// [`Command::RetryOutgoing`](fluxmail_proto::Command::RetryOutgoing).
    pub(super) fn retry_outgoing(&self, _id: OutboxId) -> Result<(), Error> {
        Err(Error::Pending("RetryOutgoing"))
    }

    /// [`Command::SendReceipt`](fluxmail_proto::Command::SendReceipt).
    pub(super) fn send_receipt(&self, _message: MessageId) -> Result<(), Error> {
        Err(Error::Pending("SendReceipt"))
    }

    /// [`Command::Unsubscribe`](fluxmail_proto::Command::Unsubscribe).
    pub(super) fn unsubscribe(&self, _message: MessageId) -> Result<(), Error> {
        Err(Error::Pending("Unsubscribe"))
    }
}
