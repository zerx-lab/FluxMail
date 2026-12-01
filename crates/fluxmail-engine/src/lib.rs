//! FluxMail's mail engine.
//!
//! It owns mail state and answers the [`fluxmail_proto`] protocol: [`Engine::query`]
//! for reads, [`Engine::execute`] for changes, [`Engine::subscribe`] for the
//! [`Event`](fluxmail_proto::Event)s those changes produce. Persistence sits
//! behind [`Storage`]; the host chooses the implementation.
//!
//! The engine knows accounts, never users. The native app hosts one engine
//! for its one user; a server hosting engines for many users keeps
//! authentication and tenant isolation in its own layer.

mod engine;
mod error;
mod storage;

pub use engine::Engine;
pub use error::Error;
pub use storage::{Storage, StorageError};
