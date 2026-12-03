//! Microsoft Graph mail for FluxMail's mail engine.
//!
//! [`GraphConnector`] implements [`fluxmail_engine::StoreConnector`] over the
//! Microsoft Graph v1.0 mail API of the signed-in user
//! (`https://graph.microsoft.com/v1.0/me`). A session signs in with an OAuth
//! 2.0 access token only; a password is refused as
//! [`RemoteErrorKind::Rejected`](fluxmail_engine::RemoteErrorKind::Rejected).
//!
//! What a session does, and how:
//!
//! - **Folders** come from `mailFolders` and `childFolders`, a batch per
//!   level of the tree; hidden folders are left out. The inbox, drafts, sent,
//!   deleted, junk and archive folders get their roles from Graph's
//!   well-known names, resolved once per session (at connect) in one batch.
//!   Graph has no folder subscriptions, so every folder reports as
//!   subscribed and subscribing is refused.
//! - **Changes** use `messages/delta`. The first round asks for the newest
//!   `limit` messages (see `sync.rs` for how a delta is limited to them); the
//!   state the engine keeps is Graph's own next or delta link without its
//!   origin. A link Graph no longer knows (HTTP 410, `syncStateNotFound`)
//!   restarts the folder with `reset`.
//! - **Flags** are `isRead`, `flag.flagStatus` and `categories` (the
//!   keywords). A message is answered or forwarded by its
//!   `PidTagLastVerbExecuted` (0x1081: 102 and 103 answered, 104 forwarded),
//!   read together with its size (`PidTagMessageSize`, 0x0E08) and the
//!   threading headers (`PidTagInReplyToId`, 0x1042, and
//!   `PidTagInternetReferences`, 0x1039) as `singleValueExtendedProperties`
//!   in the same `$expand`, so a listing needs no second request. The size is
//!   what Exchange stores, near but not equal to the RFC 5322 size; it is 0
//!   when Exchange omits it.
//! - **Writes** (flags, moves, copies, deletions) go in `$batch` requests of
//!   20, one HTTP round trip each. Every request opts in to immutable ids
//!   (`Prefer: IdType="ImmutableId"`), so a move keeps a message's id.
//! - **Sending** posts the MIME message to `sendMail`; Graph keeps the sent
//!   copy. **Appending** uploads MIME, which Graph files as a draft.
//!
//! Throttling (429, 503) and server failures (5xx) are
//! [`RemoteErrorKind::Unreachable`](fluxmail_engine::RemoteErrorKind::Unreachable),
//! naming the wait Graph asked for; a refused token (401) is `Rejected`.
//! Sessions block on the network; [`StoreSession::interrupter`](fluxmail_engine::StoreSession::interrupter)
//! ends one from another thread. TLS is rustls on `ring`; the proxy, the
//! trusted certificate authorities and the pins are those of the
//! [`fluxmail_net::Network`] the connector is given.

mod batch;
mod connector;
mod folders;
mod http;
mod search;
mod session;
mod stamp;
mod sync;
mod wire;
mod write;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

pub use connector::GraphConnector;
