//! Microsoft Graph mail for FluxMail's mail engine.
//!
//! [`GraphConnector`] implements [`fluxmail_engine::StoreConnector`] over the
//! Microsoft Graph v1.0 mail API of the signed-in user
//! (`https://graph.microsoft.com/v1.0/me`), or of a shared mailbox that user
//! may open (`/users/{address}`, named by the login's username). A session
//! signs in with an OAuth 2.0 access token only; a password is refused as
//! [`RemoteErrorKind::Rejected`](fluxmail_engine::RemoteErrorKind::Rejected).
//! A shared mailbox the person was not given is refused when connecting.
//!
//! What a session does, and how:
//!
//! - **Folders** come from `mailFolders/delta`: the first read pages through
//!   the whole tree, and the delta link that ends it is kept with the tree,
//!   so later reads ask only what changed (renamed, moved, deleted folders,
//!   and counts as Graph reports them). A link Graph no longer knows (HTTP
//!   410) starts the tree over. Hidden folders, and what lies below them, are
//!   left out. The inbox, drafts, sent, deleted, junk and archive folders get
//!   their roles from Graph's well-known names, resolved once per session
//!   (at connect) in one batch. Graph has no folder subscriptions, so every
//!   folder reports as subscribed and subscribing is refused.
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
//!   copy. **Appending** uploads MIME, which Graph files as a draft. Graph
//!   takes at most 4 MB of base64 MIME per request, so a larger message (sent
//!   or appended) is made as a draft without its attachments, which then go
//!   onto it: under 3 MB as a plain request, larger ones through an upload
//!   session, in ranges that pick up where the server holds the upload after
//!   a failed one (see `large.rs`). A large message is sent as that draft.
//! - **Focused Inbox**: `inferenceClassification` is read into the item's
//!   `focused` flag, and a change of it is a change of the message.
//! - **Rules and automatic replies** are the Inbox's `messageRules` and
//!   `mailboxSettings.automaticRepliesSetting` (the `MailboxSettings.ReadWrite`
//!   scope); `rules.rs` and `vacation.rs` say what of FluxMail's model each
//!   can hold and refuse the rest as unsupported.
//! - **Contacts** are Outlook's contact folders as address books (the
//!   `Contacts.ReadWrite` scope, `StoreConnector::address_book`), read with
//!   `contacts/delta`; `contacts.rs` says how a contact maps to a card and
//!   what Graph cannot hold. Outlook has no contact groups.
//!
//! Throttling (429, 503) and server failures (5xx) are
//! [`RemoteErrorKind::Unreachable`](fluxmail_engine::RemoteErrorKind::Unreachable),
//! naming the wait Graph asked for; a refused token (401) is `Rejected`.
//! Sessions block on the network; [`StoreSession::interrupter`](fluxmail_engine::StoreSession::interrupter)
//! ends one from another thread. TLS is rustls on `ring`; the proxy, the
//! trusted certificate authorities and the pins are those of the
//! [`fluxmail_net::Network`] the connector is given.

mod batch;
mod categories;
mod connector;
mod contacts;
mod folders;
mod http;
mod identities;
mod large;
mod outbox;
mod rules;
mod search;
mod session;
mod stamp;
mod sync;
mod vacation;
mod wire;
mod write;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

pub use connector::GraphConnector;
