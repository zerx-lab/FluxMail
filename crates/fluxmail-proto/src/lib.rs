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
mod protocol;

pub use account::{Account, AccountId, NewAccount};
pub use address::{AddressError, EmailAddress};
pub use failure::{Failure, FailureKind};
pub use protocol::{Command, Event, Query, Response};
