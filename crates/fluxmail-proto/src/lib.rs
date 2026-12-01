//! The protocol between FluxMail's UI and a mail engine.
//!
//! The UI never calls the engine directly: it sends [`Query`] and [`Command`]
//! values and applies the [`Event`]s that follow. A local client carries them
//! over an in-process channel; a remote client serializes the same values
//! (serde, adjacently tagged JSON) over the network. Everything here compiles
//! for every target, the web included.

mod account;
mod address;
mod failure;
mod mail;
mod protocol;
mod settings;

pub use account::{Account, AccountId, NewAccount};
pub use address::{AddressError, EmailAddress};
pub use failure::{Failure, FailureKind};
pub use mail::{
    AccountSync, Attachment, Correspondent, FlagChange, Mailbox, MailboxId, MailboxRole,
    MessageBody, MessageFlags, MessageId, MessageScope, MessageSummary, SyncState,
};
pub use protocol::{Command, Event, Query, Response};
pub use settings::{Endpoint, Security, ServerSettings};
