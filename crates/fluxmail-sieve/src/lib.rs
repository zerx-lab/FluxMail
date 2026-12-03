//! ManageSieve (RFC 5804) for FluxMail's mail engine.
//!
//! [`ManageSieveConnector`] implements [`fluxmail_engine::SieveConnector`]:
//! it connects over TLS from the first byte or upgrades with `STARTTLS`
//! (port 4190) or, only when the person configured it by hand, stays
//! unencrypted; it signs in with `AUTHENTICATE` and returns a
//! [`fluxmail_engine::SieveSession`] that lists, reads, checks, stores,
//! deletes, renames and activates the account's Sieve scripts, probes the
//! connection with `NOOP` and reports what the server announced (`SIEVE`
//! extensions, `MAXREDIRECTS`, `NOTIFY`, `OWNER`, `IMPLEMENTATION`,
//! `LANGUAGE`, `VERSION`), read again after sign-in.
//!
//! Sign-in uses SASL with the first response sent along (SASL-IR) where the
//! mechanism has one. A password goes by the best mechanism the server
//! offers (SCRAM, bound to the TLS channel when it can be, then `PLAIN` and
//! `LOGIN`; on a connection nothing protects, SCRAM and `CRAM-MD5` before
//! them); an OAuth token by `OAUTHBEARER` (else `XOAUTH2`); a TLS client
//! certificate by `EXTERNAL`. A SCRAM server that cannot prove it knows the
//! password is refused. Nothing but a password goes over an unencrypted
//! connection, and a server that does not offer `STARTTLS` is refused
//! before any credential is sent.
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
//! the old script. They lack `CHECKSCRIPT` and `NOOP` too: those fail with
//! [`RemoteErrorKind::Unsupported`](fluxmail_engine::RemoteErrorKind::Unsupported).
//!
//! TLS is rustls on the `ring` provider, so the crate builds for macOS,
//! Windows, Linux, iOS and Android without a C toolchain beyond `ring`'s.
//! The proxy, the trusted certificate authorities (the system's, the ones
//! the person added) and the certificate pins are those of the
//! [`fluxmail_net::Network`] the connector is given; there is no way to
//! switch certificate checks off.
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
mod transport;
mod wire;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

pub use connector::ManageSieveConnector;
