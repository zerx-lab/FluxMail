//! IMAP for FluxMail's mail engine.
//!
//! [`ImapConnector`] implements [`fluxmail_engine::Connector`]: it connects
//! over TLS from the first byte, upgrades with STARTTLS, or (only when the
//! person configured it by hand) stays unencrypted, and logs in. A password
//! goes by the best SASL mechanism the server offers (SCRAM-SHA-256 and
//! SCRAM-SHA-1, bound to the TLS channel when the server offers `-PLUS`;
//! then `PLAIN`, `LOGIN`, `CRAM-MD5`; on an unencrypted connection the
//! challenge-response ones first), else the `LOGIN` command. An OAuth 2.0
//! access token goes by `AUTHENTICATE OAUTHBEARER` (RFC 7628) when offered,
//! else `XOAUTH2`, and never over an unencrypted connection. A TLS client
//! certificate goes by `EXTERNAL`. It returns a
//! [`fluxmail_engine::MailSession`].
//!
//! TLS is rustls on the `ring` provider, so the crate builds for macOS,
//! Windows, Linux, iOS and Android without a C toolchain beyond `ring`'s.
//! Whom it trusts, and the proxy, are the [`fluxmail_net::Network`]'s; there
//! is no way to switch certificate verification off. The protocol layer is
//! this crate's own, not a library's: it pipelines commands, sends literals
//! without waiting (LITERAL+), parses the extensions below and compresses
//! the connection (COMPRESS=DEFLATE, RFC 4978).
//!
//! Beyond IMAP4rev1 a session uses what the server offers: LIST-EXTENDED,
//! LIST-STATUS, SPECIAL-USE, NAMESPACE and ACL (shared folders and what the
//! account may do in them), CONDSTORE and QRESYNC, MOVE, UIDPLUS, ESEARCH
//! with PARTIAL (the newest hits of a search), SORT and SEARCHRES, OBJECTID
//! (a message's id across folders), BINARY (also for byte ranges of a part),
//! UTF8=ACCEPT, QUOTA, NOTIFY, IDLE and Gmail's `X-GM-EXT-1`. With UIDONLY
//! (RFC 9586) the session enables it and never sends a message number: the
//! newest messages are found by a search of uids, and `UIDFETCH` and
//! `VANISHED` answers stand for `FETCH` and `EXPUNGE`.
//!
//! Sessions block on the network;
//! [`MailSession::interrupter`](fluxmail_engine::MailSession::interrupter)
//! ends one from another thread. A call that fails with
//! [`RemoteErrorKind::Unreachable`](fluxmail_engine::RemoteErrorKind::Unreachable)
//! leaves its session unusable; connect again.

mod client;
mod command;
mod connector;
mod datetime;
mod decode;
mod deflate;
mod error;
mod login;
mod mailbox;
mod message;
mod response;
mod search;
mod session;
mod starttls;
mod store;
mod transport;
mod url;
mod utf7;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

pub use connector::ImapConnector;
