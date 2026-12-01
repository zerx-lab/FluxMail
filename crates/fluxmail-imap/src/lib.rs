//! IMAP for FluxMail's mail engine.
//!
//! [`ImapConnector`] implements [`fluxmail_engine::Connector`]: it connects
//! over TLS from the first byte or upgrades with STARTTLS and logs in: with
//! a password by `AUTHENTICATE PLAIN` when offered, else `LOGIN`; with an
//! OAuth 2.0 access token by `AUTHENTICATE OAUTHBEARER` (RFC 7628) when
//! offered, else `XOAUTH2`. It returns a [`fluxmail_engine::MailSession`].
//!
//! TLS is rustls on the `ring` provider, so the crate builds for macOS,
//! Windows, Linux, iOS and Android without a C toolchain beyond `ring`'s.
//! Certificates are checked against the roots in `webpki-roots` and the
//! server's host name; there is no way to switch that off. The protocol
//! layer is this crate's own, not a library's: it pipelines commands, sends
//! literals without waiting (LITERAL+), parses the extensions below and
//! compresses the connection (COMPRESS=DEFLATE, RFC 4978).
//!
//! Beyond IMAP4rev1 a session uses what the server offers: LIST-EXTENDED,
//! LIST-STATUS, SPECIAL-USE, NAMESPACE, CONDSTORE and QRESYNC, MOVE,
//! UIDPLUS, ESEARCH, BINARY, UTF8=ACCEPT, QUOTA, NOTIFY, IDLE and Gmail's
//! `X-GM-EXT-1`.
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
mod tls;
mod transport;
mod utf7;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

pub use connector::ImapConnector;
