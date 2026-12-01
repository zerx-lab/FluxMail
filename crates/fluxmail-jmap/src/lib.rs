//! JMAP (RFC 8620, 8621, 9425) for FluxMail's mail engine: a
//! [`StoreConnector`](fluxmail_engine::StoreConnector) whose sessions keep
//! mail in step with a JMAP server over HTTPS, blocking, on `ureq`.
//!
//! What the engine's [`StoreSession`](fluxmail_engine::StoreSession) calls
//! become:
//!
//! - **Sign-in**: the session resource gives the API, upload, download and
//!   event source URLs, the limits (`maxCallsInRequest`, `maxObjectsInGet`,
//!   `maxObjectsInSet`, `maxSizeUpload`) and the primary mail account. A
//!   changed `sessionState` makes the next call fetch it again.
//! - **Batching**: a call is one HTTP request wherever the limits allow.
//!   `Email/query` is followed by an `Email/get` that takes its ids by back
//!   reference (RFC 8620 §3.7); deltas ask `Email/changes`,
//!   `Email/queryChanges` and the gets in one go. Anything over a limit is
//!   split into several calls, and several calls into several requests.
//! - **Deltas**: the opaque state holds an email state and a query state.
//!   `Email/queryChanges` finds what entered or left the folder,
//!   `Email/changes` finds keyword and mailbox changes, and a server that
//!   cannot calculate query changes is served by `Email/changes` alone.
//!   `cannotCalculateChanges` starts over with a `reset` delta.
//! - **Push**: an EventSource stream (RFC 8620 §7.3) read by one thread
//!   per session; waits honor their timeout and the session's
//!   [`Interrupt`](fluxmail_engine::Interrupt).
//! - **Sending**: the message is uploaded, imported as a draft, and
//!   submitted under the identity that matches the sender, with the
//!   envelope given explicitly; the server then files it as the sent copy.

mod api;
mod client;
mod connector;
mod email;
mod filter;
mod http;
mod push;
mod read;
mod session;
mod state;
mod store;
#[cfg(test)]
mod tests;
mod write;

pub use connector::JmapConnector;
