use serde::{Deserialize, Serialize};

use crate::{AccountId, Bytes, CryptoScheme};

id! {
    /// A stored key's or certificate's id, assigned by the engine.
    KeyId
}

/// An OpenPGP key or an S/MIME certificate the engine holds: one of the
/// person's own (with its secret part, kept in the secret store) or a
/// correspondent's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyInfo {
    pub id: KeyId,
    pub scheme: CryptoScheme,
    /// The OpenPGP fingerprint, or the certificate's SHA-256 fingerprint;
    /// uppercase hex.
    pub fingerprint: String,
    /// The addresses the key or certificate is for, lowercase.
    pub addresses: Vec<String>,
    /// The user ids or the certificate subject, for display.
    pub names: Vec<String>,
    /// Its secret part is held, so it can sign and decrypt.
    pub secret: bool,
    /// The account whose messages it signs and decrypts; secret keys only.
    pub account: Option<AccountId>,
    /// Seconds since the Unix epoch.
    pub created: i64,
    pub expires: Option<i64>,
    /// How it came here.
    pub origin: KeyOrigin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyOrigin {
    /// Imported by the person.
    Imported,
    /// Generated here.
    Generated,
    /// Learned from a received message's `Autocrypt` header.
    Autocrypt,
    /// Taken from a received S/MIME signature.
    Signature,
}

/// A key or certificate to import: armored or binary OpenPGP, PEM or DER
/// X.509, or PKCS #12 with its passphrase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyImport {
    /// The account its secret part serves; ignored for public material.
    pub account: Option<AccountId>,
    pub data: Bytes,
    /// For PKCS #12 files and passphrase-protected OpenPGP secret keys. The
    /// engine keeps the secret part unprotected in its secret store.
    pub passphrase: Option<String>,
}
