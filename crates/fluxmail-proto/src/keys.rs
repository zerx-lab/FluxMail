use serde::{Deserialize, Serialize};

use crate::{AccountId, Bytes, CryptoScheme, IdentityId};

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
    /// The secret part is stored protected by a passphrase: the engine
    /// cannot sign or decrypt with it until [`Command::UnlockKey`] opens it.
    ///
    /// [`Command::UnlockKey`]: crate::Command::UnlockKey
    #[serde(default)]
    pub protected: bool,
    /// An S/MIME key pair generated here that awaits its certificate:
    /// importing the certificate the authority issued for the request
    /// ([`Query::CertificateRequest`]) completes it.
    ///
    /// [`Query::CertificateRequest`]: crate::Query::CertificateRequest
    #[serde(default)]
    pub pending: bool,
    /// Whether the person confirmed that the key belongs to the owner its
    /// addresses name ([`Command::SetKeyVerified`]). Keys learned by
    /// themselves (Autocrypt, WKD, a keyserver) start unverified.
    ///
    /// [`Command::SetKeyVerified`]: crate::Command::SetKeyVerified
    #[serde(default)]
    pub verification: KeyVerification,
}

/// Whether the person verified a key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum KeyVerification {
    /// Nobody confirmed the key: a signature it made is not vouched for.
    #[default]
    Unverified,
    /// The person compared the fingerprint with its owner.
    Verified {
        /// Seconds since the Unix epoch.
        at: i64,
    },
}

impl KeyVerification {
    pub const fn is_verified(self) -> bool {
        matches!(self, Self::Verified { .. })
    }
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
    /// Found in an LDAP directory.
    Directory,
    /// Found by Web Key Directory lookup for the address
    /// ([`Query::DiscoverKeys`]).
    ///
    /// [`Query::DiscoverKeys`]: crate::Query::DiscoverKeys
    Wkd,
    /// Found on a keyserver (keys.openpgp.org) for the address
    /// ([`Query::DiscoverKeys`]).
    ///
    /// [`Query::DiscoverKeys`]: crate::Query::DiscoverKeys
    Keyserver,
}

impl KeyOrigin {
    /// The engine learned the key by itself, from a source the person did
    /// not choose: the key stays unverified until the person confirms it.
    pub const fn is_discovered(self) -> bool {
        matches!(self, Self::Autocrypt | Self::Wkd | Self::Keyserver)
    }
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

/// The asymmetric algorithm of a generated key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyAlgorithm {
    /// OpenPGP: Ed25519 to certify and sign, X25519 to encrypt.
    Curve25519,
    Rsa3072,
    Rsa4096,
    /// S/MIME only.
    P256,
    /// S/MIME only.
    P384,
    /// S/MIME only.
    P521,
}

/// What to generate with [`Command::GenerateKey`](crate::Command::GenerateKey).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyGeneration {
    /// The identity the key is for; `None` is the account's default one.
    #[serde(default)]
    pub identity: Option<IdentityId>,
    /// OpenPGP makes a key; S/MIME makes a key pair that awaits the
    /// certificate a CA issues for its request.
    pub scheme: CryptoScheme,
    /// `None`: Curve25519 for OpenPGP, RSA-3072 for S/MIME. OpenPGP also
    /// offers RSA-3072 and RSA-4096; S/MIME RSA and P-256, P-384 and P-521.
    #[serde(default)]
    pub algorithm: Option<KeyAlgorithm>,
    /// OpenPGP only: the key expires after this many days. `None`: never.
    #[serde(default)]
    pub expires_in_days: Option<u32>,
    /// Keep the secret part protected by this passphrase: the engine
    /// needs [`Command::UnlockKey`](crate::Command::UnlockKey) to use the key.
    #[serde(default)]
    pub passphrase: Option<String>,
}

impl Default for KeyGeneration {
    /// An OpenPGP key for the default identity: Curve25519, no expiry, no
    /// passphrase.
    fn default() -> Self {
        Self {
            identity: None,
            scheme: CryptoScheme::OpenPgp,
            algorithm: None,
            expires_in_days: None,
            passphrase: None,
        }
    }
}

/// The format of an exported secret key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretKeyFormat {
    /// An ASCII-armored OpenPGP secret key protected by the passphrase.
    OpenPgpArmor,
    /// A PKCS #12 file (`.p12`) of the key and its certificate chain.
    Pkcs12,
}

/// A secret key exported as a backup, protected by the person's passphrase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretKeyExport {
    pub format: SecretKeyFormat,
    /// A file name to offer when saving it.
    pub filename: String,
    pub data: Bytes,
}
