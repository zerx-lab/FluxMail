//! SMTP submission for FluxMail's mail engine.
//!
//! [`SmtpSubmitter`] implements [`fluxmail_engine::Submitter`]: it connects
//! over TLS from the first byte (port 465), upgrades with STARTTLS (port
//! 587) or, only when the person configured it by hand, stays unencrypted;
//! it signs in and returns a [`fluxmail_engine::Submission`] that sends
//! messages. A server that does not offer STARTTLS is refused before any
//! credential is sent; a connection is unencrypted only when the settings
//! say [`Security::Plain`](fluxmail_proto::Security::Plain).
//!
//! TLS is rustls on the `ring` provider, so the crate builds for macOS,
//! Windows, Linux, iOS and Android without a C toolchain beyond `ring`'s.
//! Whom it trusts (the web's roots, the system's, the authorities and pins
//! the person added) and the proxy are the [`fluxmail_net::Network`]'s; there
//! is no way to switch certificate verification off. A certificate that is
//! not trusted fails with
//! [`RemoteErrorKind::UntrustedCertificate`](fluxmail_engine::RemoteErrorKind::UntrustedCertificate),
//! whose message carries the fingerprint to pin.
//!
//! Sign-in picks the mechanism from the credential and the server's offer.
//! A password goes by the best SASL mechanism the server lists: SCRAM-SHA-256
//! or SCRAM-SHA-1 (bound to the TLS channel when the server offers `-PLUS`),
//! then `PLAIN`, `LOGIN` and `CRAM-MD5`; on an unencrypted connection the
//! mechanisms that keep the password off the wire go first. An OAuth access
//! token goes by XOAUTH2, else OAUTHBEARER (RFC 7628), and never over an
//! unencrypted connection. A TLS client certificate goes by `EXTERNAL`. The
//! initial response rides on the `AUTH` line. When a server refuses a token
//! it explains why in a challenge (RFC 7628 section 3.2.2); the session
//! answers as the RFCs ask so that the final error arrives, and quotes the
//! explanation. A SCRAM server that cannot prove it knows the password is
//! refused.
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
mod transport;
mod wire;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

pub use submitter::SmtpSubmitter;
