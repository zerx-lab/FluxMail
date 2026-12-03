use serde::{Deserialize, Serialize};

use crate::{AccountId, MailboxId, MessageId};

id! {
    /// A queued server operation's identity, assigned by the engine. Opaque
    /// to clients.
    OperationId
}

/// What a [`PendingOperation`] does on the account's server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationKind {
    MoveMessages,
    CopyMessages,
    DeleteMessages,
    EmptyMailbox,
    CreateMailbox,
    RenameMailbox,
    DeleteMailbox,
    /// Appends messages imported from a file to a folder.
    ImportMessages,
    SetSubscribed,
    /// Marks every message of a folder read.
    MarkMailboxRead,
    /// Sets a folder's color.
    SetMailboxColor,
}

/// A change made here that its account's server has not accepted yet. The
/// engine applied it locally at once and sends it when it can; one that
/// keeps failing shows its attempts and the last failure, and
/// [`Command::DiscardOperation`](crate::Command::DiscardOperation) gives it
/// up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingOperation {
    pub id: OperationId,
    pub account: AccountId,
    pub kind: OperationKind,
    /// The messages it moves, copies or deletes; empty for a change to the
    /// folder tree.
    pub messages: Vec<MessageId>,
    /// The folder it acts on, or sends messages to; `None` once that folder
    /// is gone from here (a deleted folder) or for a change that names none.
    pub mailbox: Option<MailboxId>,
    /// How many times sending it failed.
    pub attempts: u32,
    /// Why the last attempt failed.
    pub failure: Option<String>,
}
