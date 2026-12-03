//! LDAPv3 (RFC 4511) directory search for FluxMail's mail engine.
//!
//! [`LdapConnector`] implements [`fluxmail_engine::DirectoryConnector`]: it
//! connects over TLS from the first byte (LDAPS, port 636), upgrades with the
//! StartTLS operation (port 389) or, only when the person configured it by
//! hand, stays unencrypted; binds anonymously, with a simple bind (the
//! directory's bind DN and password) or with SASL `EXTERNAL`, which takes the
//! identity from the TLS client certificate the handshake presented; runs a
//! search below the directory's base DN and unbinds.
//!
//! By default a search for an address is `(mail=address)` and a search for
//! text is `(|(cn=*text*)(displayName=*text*)(mail=*text*))`, for 20 and 50
//! entries at most. A directory's settings replace the limit and the filter
//! (a template with `%s`) and add attributes to ask for. A value is escaped
//! as RFC 4515 asks before it goes into a template, then the filter is
//! parsed, so nothing a person types changes its shape. Each entry comes
//! back as its name (`displayName`, else `cn`), its `mail` addresses and the
//! certificates it holds (`userCertificate`, RFC 4523, and
//! `userSMIMECertificate`, with or without the `;binary` option).
//!
//! Results are asked for a page at a time with the Simple Paged Results
//! control (RFC 2696) until the server hands out no more cookie or the limit
//! is reached; the control is not critical, so a server that does not know it
//! answers in one go.
//!
//! Referrals and continuation references are followed at most three hops
//! deep and never twice to the same search. A reference to the directory's
//! own host (at the configured port with the configured protection, or over
//! `ldaps`) is followed with the same bind: on the open connection when it
//! names that very server. A reference to another host goes without any
//! credential, so it is followed only when the directory is searched
//! anonymously, and one that would lower the protection of a TLS directory
//! is not followed at all. A password or a client certificate is never sent
//! over an unencrypted connection, and a directory that refuses StartTLS is
//! left before any credential goes out.
//!
//! The BER codec is the part of X.690 that LDAP uses, written here: no C
//! library, no ASN.1 dependency. TLS is rustls on the `ring` provider, so
//! the crate builds for macOS, Windows, Linux, iOS and Android without a C
//! toolchain beyond `ring`'s. The proxy, the trusted certificate authorities
//! and the certificate pins are those of the [`fluxmail_net::Network`] the
//! connector is given; there is no way to switch certificate checks off.

mod ber;
mod connector;
mod error;
mod filter;
mod message;
mod record;
mod reference;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

pub use connector::LdapConnector;
