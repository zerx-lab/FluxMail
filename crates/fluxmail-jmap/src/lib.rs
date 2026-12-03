//! JMAP (RFC 8620, 8621, 8887, 9007, 9425) for FluxMail's mail engine: a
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
//! - **Folders**: the first listing is a `Mailbox/get`; later ones ask
//!   `Mailbox/changes` with the mailbox state and fetch only the created and
//!   updated mailboxes. `cannotCalculateChanges` lists everything again.
//! - **Deltas**: the opaque state holds an email state and a query state.
//!   `Email/queryChanges` finds what entered or left the folder,
//!   `Email/changes` finds keyword and mailbox changes, and a server that
//!   cannot calculate query changes is served by `Email/changes` alone.
//!   `cannotCalculateChanges` starts over with a `reset` delta.
//! - **Push**: a WebSocket (RFC 8887) when the session advertises
//!   `urn:ietf:params:jmap:websocket` with `supportsPush`, else an
//!   EventSource stream (RFC 8620 §7.3); one reader thread per session.
//!   Waits honor their timeout and the session's
//!   [`Interrupt`](fluxmail_engine::Interrupt).
//! - **Search**: `Email/query` with the filter; `SearchSnippet/get`
//!   (RFC 8621 §5.1) adds the excerpts, marked with `<mark>`.
//! - **Sending**: the message is uploaded, imported as a draft, and
//!   submitted under the identity that matches the sender (or the one the
//!   envelope names), with the envelope given explicitly; the server then
//!   files it as the sent copy.
//! - **Identities**: `Identity/get`, kept current with `Identity/changes`,
//!   become the engine's server identities.
//! - **Read receipts**: `MDN/send` (RFC 9007) where the account has
//!   `urn:ietf:params:jmap:mdn`.
//! - **Automatic reply**: `VacationResponse/get` and `/set` (RFC 8621 §8)
//!   where the account has `urn:ietf:params:jmap:vacationresponse`. JMAP has
//!   no reply interval or reply identity, so a reply that asks for either is
//!   refused.
//! - **Filter rules**: a Sieve script (RFC 9661, where the account has
//!   `urn:ietf:params:jmap:sieve`) written with the engine's rule codec;
//!   folders are named by mailbox id (`fileinto :mailboxid`, RFC 9042). The
//!   script is uploaded as a blob and activated by the same
//!   `SieveScript/set`.
//! - **Sending identities**: `Identity/set` makes, edits and deletes them;
//!   the server's refusal (`forbiddenFrom`, `forbidden`) fails the change.
//! - **Accounts**: the session resource's mail accounts, with their names
//!   and whether each is the person's own or read-only.
//! - **Sharing**: with `urn:ietf:params:jmap:principals` (RFC 9670),
//!   `Principal/get` lists who a mailbox can be shared with and a mailbox's
//!   `shareWith` is its access list, in RFC 4314 letters.
//! - **Contacts**: with `urn:ietf:params:jmap:contacts` (RFC 9610) the
//!   account's address books and `ContactCard`s sync as the engine's address
//!   book session: JSContact (RFC 9553) cards are read as vCards, and an
//!   upload becomes a PatchObject of the properties the address book models,
//!   so the rest of the server's card stays. A server without the
//!   capability has no books and nothing syncs.

mod api;
mod client;
mod connector;
mod contacts;
mod email;
mod filter;
mod folders;
mod gate;
mod http;
mod identities;
mod jscontact;
mod mdn;
mod push;
mod read;
mod scripts;
mod session;
mod sharing;
mod sieve;
mod snippets;
mod state;
mod store;
#[cfg(test)]
mod tests;
mod vacation;
mod web_socket;
mod write;

pub use connector::JmapConnector;
