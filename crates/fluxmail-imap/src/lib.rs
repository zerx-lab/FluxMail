//! IMAP for FluxMail's mail engine.
//!
//! [`ImapConnector`] implements [`fluxmail_engine::Connector`]: it connects
//! over TLS from the first byte or upgrades with STARTTLS, logs in with the
//! account's password (`AUTHENTICATE PLAIN` when offered, else `LOGIN`;
//! never OAuth) and returns a [`fluxmail_engine::MailSession`].
//!
//! TLS is rustls on the `ring` provider, so the crate builds for macOS,
//! Windows, Linux, iOS and Android without a C toolchain beyond `ring`'s.
//! Certificates are checked against the roots in `webpki-roots` and the
//! server's host name; there is no way to switch that off.
//!
//! Beyond IMAP4rev1 a session uses what the server offers: LIST-STATUS
//! (statuses inside the mailbox list), CONDSTORE (`HIGHESTMODSEQ`,
//! `CHANGEDSINCE`) and IDLE.
//!
//! Sessions block on the network;
//! [`MailSession::interrupter`](fluxmail_engine::MailSession::interrupter)
//! ends one from another thread. A call that fails with
//! [`RemoteErrorKind::Unreachable`](fluxmail_engine::RemoteErrorKind::Unreachable)
//! leaves its session unusable; connect again.

mod connector;
mod error;
mod login;
mod mailbox;
mod message;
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
