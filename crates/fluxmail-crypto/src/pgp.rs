//! OpenPGP (RFC 9580) through rPGP: PGP/MIME (RFC 3156), inline PGP and
//! Autocrypt.

pub(crate) mod autocrypt;
pub(crate) mod keys;
pub(crate) mod lifecycle;
pub(crate) mod protect;
pub(crate) mod secret;
pub(crate) mod setup;
pub(crate) mod unprotect;
