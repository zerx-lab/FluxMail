//! LDAPv3 (RFC 4511) directory search for FluxMail's mail engine.
//!
//! [`LdapConnector`] implements [`fluxmail_engine::DirectoryConnector`]: it
//! connects over TLS from the first byte (LDAPS, port 636), upgrades with the
//! StartTLS operation (port 389) or, only when the person configured it by
//! hand, stays unencrypted; binds with a simple bind (anonymously when the
//! directory has no bind DN); runs one search below the directory's base DN
//! and unbinds.
//!
//! A search for an address is `(mail=address)`; a search for text is
//! `(|(cn=*text*)(displayName=*text*)(mail=*text*))`. Each entry comes back
//! as its name (`displayName`, else `cn`), its `mail` addresses and the
//! certificates it holds (`userCertificate`, RFC 4523, and
//! `userSMIMECertificate`, with or without the `;binary` option). Search
//! values travel as the octets they are, so nothing a person types needs
//! filter escaping. A bind password is never sent over an unencrypted
//! connection, and a directory that refuses StartTLS is left before any
//! credential goes out. Referrals and continuation references are not
//! followed.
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
mod message;
mod record;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

pub use connector::LdapConnector;
