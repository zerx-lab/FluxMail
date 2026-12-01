//! FluxMail's mail engine.
//!
//! It owns mail state and answers the [`fluxmail_proto`] protocol: [`Engine::query`]
//! for reads, [`Engine::execute`] for changes, [`Engine::subscribe`] for the
//! [`Event`](fluxmail_proto::Event)s those changes produce. Each configured
//! account has a sync worker thread that keeps its mailboxes and messages
//! in step with its IMAP server.
//!
//! Everything outside the engine sits behind a trait the host implements:
//! [`Storage`] for persistence, [`Secrets`] for passwords, [`Connector`] for
//! IMAP and [`Discovery`] for server settings.
//!
//! The engine knows accounts, never users. The native app hosts one engine
//! for its one user; a server hosting engines for many users keeps
//! authentication and tenant isolation in its own layer.

mod clock;
pub mod compose;
mod crypto;
mod discovery;
mod driver;
mod engine;
mod error;
mod idle;
mod login;
mod oauth;
mod ops;
pub mod parse;
mod pop;
mod remote;
mod roles;
pub mod sasl;
mod secrets;
mod services;
mod shared;
mod sieve;
mod storage;
mod store_remote;
mod submit;
#[cfg(test)]
mod testing;
mod worker;

pub use clock::{Clock, SystemClock};
pub use crypto::{
    AutocryptHeader, Crypto, CryptoError, KeyLookup, KeyMaterial, KeyQuery, Protect, StoredKey,
    Unprotected,
};
pub use discovery::{Discovery, DiscoveryError};
pub use engine::Engine;
pub use error::Error;
pub use login::{Credential, Login};
pub use oauth::{
    AuthError, AuthErrorKind, Authorizer, Grant, PendingGrant, Refreshed, Token, TokenPurpose,
};
pub use pop::{PopConnector, PopEntry, PopFeatures, PopSession};
pub use remote::{
    BodyPart, Connector, Disposition, FlagState, FlagUpdate, IdleOutcome, Interrupt, MailSession,
    MailboxStatus, Namespace, Namespaces, PartEncoding, QresyncSelect, QresyncState, RemoteError,
    RemoteErrorKind, RemoteMailbox, RemoteMessage, SelectedMailbox, SessionFeatures, Uid,
};
pub use secrets::{SecretSlot, Secrets, SecretsError};
pub use services::{EngineOptions, Services};
pub use sieve::{SieveConnector, SieveSession};
pub use storage::{
    AutocryptPeer, BodyState, DirtyMessage, HeldKey, Inserted, MailboxRecord, MailboxUpdate,
    MailboxesReplaced, MessageLocation, MessageRef, MessageText, NewKey, NewMessage, NewOutbox,
    OpId, OpKind, OutboxEntry, QueuedOp, Relocated, Relocation, Storage, StorageError,
    StoredMailbox, ThreadLinks,
};
pub use store_remote::{
    Delta, RemoteFolder, RemoteItem, StoreConnector, StoreFeatures, StoreSession,
};
pub use submit::{
    DsnNotify, DsnRequest, DsnReturn, Envelope, Submission, SubmissionFeatures, Submitter,
};
