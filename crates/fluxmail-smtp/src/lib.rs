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
//! message as it is, in chunks with no dot-stuffing), SIZE (a message over
//! the limit is refused before it is sent), 8BITMIME, SMTPUTF8, DSN
//! (RFC 3461: `RET`, `ENVID`, `NOTIFY` and `ORCPT`), REQUIRETLS
//! (RFC 8689, only on an encrypted connection) and FUTURERELEASE (RFC 4865:
//! `HOLDUNTIL`, only within the interval and date the server advertises, with
//! no way to take the message back). Without CHUNKING the
//! message is dot-stuffed as it is written, never copied. Line ends are
//! made CRLF first; text that is already CRLF is not copied.
//!
//! What the server does not offer is refused before any command goes out,
//! as [`RemoteErrorKind::Unsupported`](fluxmail_engine::RemoteErrorKind::Unsupported):
//! a message never goes without the DSN or REQUIRETLS it asked for. A server
//! without SMTPUTF8 gets the domain of an address as punycode; an address with
//! non-ASCII characters before the `@` is refused as
//! [`InvalidInput`](fluxmail_engine::RemoteErrorKind::InvalidInput), naming it.
//!
//! A refusal is classified by the enhanced status code of RFC 3463 when the
//! reply has one: an address the server finds wrong (`5.1.x`) is
//! `InvalidInput`, a policy refusal of the login (`5.7.x`) is `Rejected`, and
//! any 4xx reply is [`Deferred`](fluxmail_engine::RemoteErrorKind::Deferred).
//! So is a connection lost before the server had the whole message: only
//! without a reply to the end of it may the server have taken it, which is
//! [`Unreachable`](fluxmail_engine::RemoteErrorKind::Unreachable).
//!
//! A message is delivered to all of its recipients or to none: if the
//! server refuses one, the transaction is reset and the error names every
//! refused recipient. The session stays usable for the next message after
//! a refusal that is `Protocol`, `Unsupported` or `InvalidInput`. The session
//! names itself to the server by the local address literal, not by the
//! host's name.
//!
//! Sessions block on the network;
//! [`Submission::interrupter`](fluxmail_engine::Submission::interrupter) ends
//! one from another thread. A call that fails with
//! [`RemoteErrorKind::Unreachable`](fluxmail_engine::RemoteErrorKind::Unreachable),
//! [`Rejected`](fluxmail_engine::RemoteErrorKind::Rejected) or `Deferred`
//! leaves its session unusable; connect again.

mod auth;
mod body;
mod capabilities;
mod error;
mod plan;
mod reply;
mod session;
mod stamp;
mod submitter;
mod transport;
mod wire;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

pub use submitter::SmtpSubmitter;
