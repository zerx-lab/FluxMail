//! ManageSieve (RFC 5804) for FluxMail's mail engine.
//!
//! [`ManageSieveConnector`] implements [`fluxmail_engine::SieveConnector`]:
//! it connects over TLS from the first byte or upgrades with `STARTTLS`
//! (port 4190), signs in with `AUTHENTICATE` and returns a
//! [`fluxmail_engine::SieveSession`] that lists, reads, checks, stores,
//! deletes, renames and activates the account's Sieve scripts.
//!
//! Sign-in uses SASL with the first response sent along (SASL-IR): `PLAIN`
//! for a password, `OAUTHBEARER` (else `XOAUTH2`) for an OAuth token. It
//! never happens over an unencrypted connection: a server that does not
//! offer `STARTTLS` is refused.
//!
//! A script the server refuses (`NO`) fails with
//! [`RemoteErrorKind::Protocol`](fluxmail_engine::RemoteErrorKind::Protocol)
//! carrying the server's message, which names the offending lines. Storing a
//! script asks the server first (`HAVESPACE`) so that a full quota does not
//! cost an upload.
//!
//! Servers that predate RFC 5804 (no `VERSION` capability) lack
//! `RENAMESCRIPT`; a rename there is emulated as the RFC describes: download
//! the script, upload it under the new name, move the active mark, delete
//! the old script. They lack `CHECKSCRIPT` too, and the check fails with a
//! `Protocol` error saying so.
//!
//! TLS is rustls on the `ring` provider, so the crate builds for macOS,
//! Windows, Linux, iOS and Android without a C toolchain beyond `ring`'s.
//! Certificates are checked against the roots in `webpki-roots` and the
//! server's host name; there is no way to switch that off.
//!
//! Sessions block on the network;
//! [`SieveSession::interrupter`](fluxmail_engine::SieveSession::interrupter)
//! ends one from another thread. A call that fails with
//! [`RemoteErrorKind::Unreachable`](fluxmail_engine::RemoteErrorKind::Unreachable)
//! leaves its session unusable; connect again.

mod capabilities;
mod connector;
mod error;
mod login;
mod session;
mod tls;
mod transport;
mod wire;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

pub use connector::ManageSieveConnector;
