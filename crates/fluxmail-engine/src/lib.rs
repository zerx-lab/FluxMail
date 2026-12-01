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

mod discovery;
mod engine;
mod error;
mod idle;
mod parse;
mod remote;
mod roles;
mod secrets;
mod services;
mod shared;
mod storage;
mod sync;
#[cfg(test)]
mod testing;
mod worker;

pub use discovery::{Discovery, DiscoveryError};
pub use engine::Engine;
pub use error::Error;
pub use remote::{
    Connector, IdleOutcome, Interrupt, MailSession, MailboxStatus, RemoteError, RemoteErrorKind,
    RemoteMailbox, RemoteMessage, SelectedMailbox, SessionFeatures, Uid,
};
pub use secrets::{Secrets, SecretsError};
pub use services::{EngineOptions, Services};
pub use storage::{
    DirtyMessage, MailboxRecord, MailboxesReplaced, MessageLocation, MessageRef, NewMessage,
    Storage, StorageError, StoredMailbox,
};
