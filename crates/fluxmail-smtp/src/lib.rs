//! SMTP submission for FluxMail's mail engine.
//!
//! [`SmtpSubmitter`] implements [`fluxmail_engine::Submitter`]: it connects
//! over TLS from the first byte (port 465) or upgrades with STARTTLS (port
//! 587), signs in and returns a [`fluxmail_engine::Submission`] that sends
//! messages. A server that does not offer STARTTLS is refused before any
//! credential is sent; there is no plain-text mode.
//!
//! TLS is rustls on the `ring` provider, so the crate builds for macOS,
//! Windows, Linux, iOS and Android without a C toolchain beyond `ring`'s.
//! Certificates are checked against the roots in `webpki-roots` and the
//! server's host name; there is no way to switch that off.
//!
//! Sign-in picks the mechanism from the credential and the server's offer:
//! a password goes by PLAIN, else LOGIN; an OAuth access token by XOAUTH2,
//! else OAUTHBEARER (RFC 7628). The initial response rides on the `AUTH`
//! line. When a server refuses a token it explains why in a challenge
//! (RFC 7628 section 3.2.2); the session answers as the RFCs ask so that the
//! final error arrives, and quotes the explanation.
//!
//! Beyond RFC 5321 a session uses what the server offers: PIPELINING (the
//! sender, recipients and `DATA` in one round trip), CHUNKING (`BDAT`, the
//! message as it is, with no dot-stuffing), SIZE (a message over the limit
//! is refused before it is sent), 8BITMIME, SMTPUTF8 and DSN. Without
//! CHUNKING the message is dot-stuffed as it is written, never copied.
//! Line ends are made CRLF first; text that is already CRLF is not copied.
//!
//! A message is delivered to all of its recipients or to none: if the
//! server refuses one, the transaction is reset and the error names every
//! refused recipient. The session stays usable for the next message after
//! such a refusal. The session names itself to the server by the local
//! address literal, not by the host's name.
//!
//! Sessions block on the network;
//! [`Submission::interrupter`](fluxmail_engine::Submission::interrupter) ends
//! one from another thread. A call that fails with
//! [`RemoteErrorKind::Unreachable`](fluxmail_engine::RemoteErrorKind::Unreachable)
//! or [`Rejected`](fluxmail_engine::RemoteErrorKind::Rejected) leaves its
//! session unusable; connect again.

mod auth;
mod body;
mod capabilities;
mod error;
mod plan;
mod reply;
mod session;
mod submitter;
mod tls;
mod transport;
mod wire;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

pub use submitter::SmtpSubmitter;
