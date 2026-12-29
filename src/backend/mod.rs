//! What the UI talks to: a mail engine, wherever it runs.
//!
//! A [`Backend`] speaks the protocol in `fluxmail-proto` and nothing else, so
//! the UI cannot tell an engine in this process from one behind a socket.
//! This build carries the in-process engine ([`local`]); a web or cloud build
//! swaps in a remote backend that serializes the same messages.

use std::{future::Future, pin::Pin, rc::Rc};

use async_channel::Receiver;
use fluxmail_proto::{Command, Event, Failure, Query, Response};

#[cfg(not(target_arch = "wasm32"))]
mod local;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use fluxmail_host::{read_certificates, read_smime_authorities};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use local::{KEYCHAIN_SERVICE, open_default, open_ephemeral};

#[cfg(target_arch = "wasm32")]
compile_error!(
    "FluxMail's web build needs a remote Backend (the protocol over a WebSocket): \
     the in-process engine does not compile for wasm32"
);

/// A future that need not be `Send`: NSH tasks and wasm futures stay on one
/// thread.
pub(crate) type BoxFuture<T> = Pin<Box<dyn Future<Output = T>>>;

/// The backend the store holds, shared by the store's tasks.
pub(crate) type SharedBackend = Rc<dyn Backend>;

/// A mail engine as the UI sees it.
///
/// The futures own what they need (they do not borrow the backend), so a task
/// may outlive the call that made it.
pub(crate) trait Backend {
    /// Supports the incremental attachment protocol, including notifications
    /// for cache mutations. Older backends require store-side observation.
    fn attachment_updates(&self) -> bool {
        false
    }

    /// Reads state. Exactly one [`Response`] variant answers each [`Query`].
    fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>>;

    /// Asks for a change. `Ok` means the engine accepted it; its effect
    /// arrives as [`Event`]s, to the sender as to every subscriber.
    fn send(&self, command: Command) -> BoxFuture<Result<(), Failure>>;

    /// The events after this call, in the order the engine applied them.
    fn subscribe(&self) -> Receiver<Event>;
}
