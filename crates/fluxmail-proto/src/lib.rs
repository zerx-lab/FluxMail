//! The protocol between FluxMail's UI and a mail engine.
//!
//! The UI never calls the engine directly: it sends [`Query`] and [`Command`]
//! values and applies the [`Event`]s that follow. A local client carries them
//! over an in-process channel; a remote client serializes the same values
//! (serde, adjacently tagged JSON) over the network. Everything here compiles
//! for every target, the web included.

/// Declares an engine-assigned integer id: opaque to clients, transparent
/// on the wire.
macro_rules! id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord,
            serde::Serialize, serde::Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(i64);

        impl $name {
            pub const fn new(raw: i64) -> Self {
                Self(raw)
            }

            pub const fn get(self) -> i64 {
                self.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

mod account;
mod address;
mod bytes;
mod compose;
mod failure;
mod keys;
mod mail;
mod protocol;
mod search;
mod server;
mod settings;

pub use account::{Account, AccountId, NewAccount};
pub use address::{AddressError, EmailAddress};
pub use bytes::Bytes;
pub use compose::{
    AttachmentContent, ComposeId, Draft, Identity, IdentityFields, IdentityId, NewAttachment,
    OutboxId, OutboxItem, OutboxKind, OutboxState, Protection, SendUndo,
};
pub use failure::{Failure, FailureKind};
pub use keys::{KeyId, KeyImport, KeyInfo, KeyOrigin};
pub use mail::{
    AccountSync, Attachment, Correspondent, CryptoScheme, FlagChange, Mailbox, MailboxId,
    MailboxRole, MessageBody, MessageFlags, MessageId, MessageScope, MessageSecurity,
    MessageSource, MessageSummary, PartId, Signature, SignatureStatus, SyncState, ThreadId,
    Unsubscribe,
};
pub use protocol::{Command, Event, Query, Response};
pub use search::{Search, SearchCriteria, SearchScope, ThreadSummary};
pub use server::{Quota, QuotaResource, SieveScript};
pub use settings::{
    Auth, Endpoint, ImapSettings, JmapSettings, OAuthProvider, Pop3Settings, Security,
    ServerSettings,
};
