//! CardDAV (RFC 6352) for FluxMail's address book: an
//! [`AddressBookConnector`](fluxmail_engine::AddressBookConnector) whose
//! sessions keep contacts in step with a CardDAV server over HTTPS, blocking,
//! on `ureq`.
//!
//! What the engine's [`AddressBookSession`](fluxmail_engine::AddressBookSession)
//! calls become:
//!
//! - **Discovery**: from the URL the account was set up with, `PROPFIND`
//!   finds the address books: the URL may be an address book itself, a
//!   principal or the address book home (`addressbook-home-set`, RFC 6352
//!   §7.1.1) or a server address, in which case `current-user-principal`
//!   (RFC 5397) leads to the home. When the URL gives nothing the server's
//!   `/.well-known/carddav` (RFC 6764) is tried.
//! - **Changes**: a `sync-collection` report (RFC 6578) with the token the
//!   engine kept, restarted without it when the server no longer knows the
//!   token or has not got one. A server without `sync-collection` is served
//!   by the change tag (`getctag`) and a `PROPFIND` of the entity tags.
//! - **Reading**: `addressbook-multiget` (RFC 6352 §8.7) in batches, `GET`
//!   for what a multiget leaves out or a server without it.
//! - **Writing**: `PUT` with `If-None-Match: *` for a new card and
//!   `If-Match` for an edit, `DELETE` with `If-Match`; `412 Precondition
//!   Failed` is a conflict the engine settles.
//!
//! Every URL the server names (a redirect, a principal, an `href`) must be on
//! the host of the URL the account was set up with: the credential is sent
//! there and nowhere else. Connections go through the
//! [`Network`](fluxmail_net::Network) it is given: its proxy, trusted
//! certificate authorities and pins.

mod auth;
mod connector;
mod http;
mod session;
#[cfg(test)]
mod tests;
mod url;
mod xml;

pub use connector::CardDavConnector;
