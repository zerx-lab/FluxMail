use serde::{Deserialize, Serialize};

use crate::{AccountId, Bytes, CryptoScheme, EmailAddress, IdentityId};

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
    /// The key carries a revocation signature ([`Command::RevokeKey`], or
    /// one the key arrived with): it signs and encrypts no more.
    ///
    /// [`Command::RevokeKey`]: crate::Command::RevokeKey
    #[serde(default)]
    pub revoked: bool,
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
    /// Found on a keyserver of the configured list
    /// ([`Query::Keyservers`]) for the address ([`Query::DiscoverKeys`]).
    ///
    /// [`Query::Keyservers`]: crate::Query::Keyservers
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
#[derive(derive_more::Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyImport {
    /// The account its secret part serves; ignored for public material.
    pub account: Option<AccountId>,
    pub data: Bytes,
    /// For PKCS #12 files and passphrase-protected OpenPGP secret keys. The
    /// engine keeps the secret part unprotected in its secret store.
    #[debug(skip)]
    pub passphrase: Option<String>,
}

/// The asymmetric algorithm of a generated key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyAlgorithm {
    /// OpenPGP: Ed25519 to certify and sign, X25519 to encrypt (a version 4
    /// key uses their legacy EdDSA and ECDH encodings, which GnuPG and
    /// Autocrypt read).
    Curve25519,
    Rsa3072,
    Rsa4096,
    /// NIST P-256: ECDSA to certify and sign and ECDH to encrypt for
    /// OpenPGP; the key pair of an S/MIME certificate request.
    P256,
    /// NIST P-384, as [`KeyAlgorithm::P256`].
    P384,
    /// NIST P-521, as [`KeyAlgorithm::P256`].
    P521,
}

/// The OpenPGP key format of a generated key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenPgpVersion {
    /// Version 4 (RFC 4880): read by every OpenPGP program.
    #[default]
    V4,
    /// Version 6 (RFC 9580): SHA-256 fingerprints, native Ed25519 and X25519
    /// keys, AEAD encryption. Mail to it needs a correspondent whose
    /// software reads RFC 9580.
    V6,
}

/// What to generate with [`Command::GenerateKey`](crate::Command::GenerateKey).
#[derive(derive_more::Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyGeneration {
    /// The identity the key is for; `None` is the account's default one.
    #[serde(default)]
    pub identity: Option<IdentityId>,
    /// OpenPGP makes a key; S/MIME makes a key pair that awaits the
    /// certificate a CA issues for its request.
    pub scheme: CryptoScheme,
    /// `None`: Curve25519 for OpenPGP, RSA-3072 for S/MIME. OpenPGP also
    /// offers RSA-3072, RSA-4096, P-256, P-384 and P-521; S/MIME RSA and the
    /// P curves.
    #[serde(default)]
    pub algorithm: Option<KeyAlgorithm>,
    /// OpenPGP only: the key expires after this many days. `None`: never.
    #[serde(default)]
    pub expires_in_days: Option<u32>,
    /// Keep the secret part protected by this passphrase: the engine
    /// needs [`Command::UnlockKey`](crate::Command::UnlockKey) to use the key.
    #[serde(default)]
    #[debug(skip)]
    pub passphrase: Option<String>,
    /// OpenPGP only: the key format. S/MIME refuses version 6.
    #[serde(default)]
    pub version: OpenPgpVersion,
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
            version: OpenPgpVersion::V4,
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

/// Why a key is revoked (RFC 9580 section 5.2.3.31): what readers of the
/// revocation are told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyRevocationReason {
    /// No reason given.
    Unspecified,
    /// A newer key replaces this one.
    Superseded,
    /// The secret key may be known to others: signatures made with it can
    /// no longer be trusted.
    Compromised,
    /// The key is no longer used; it was not compromised.
    Retired,
}

/// How a keyserver is spoken to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyserverProtocol {
    /// The Verifying Keyserver interface (`/vks/v1`, keys.openpgp.org's):
    /// it lists an address only after its owner followed the link in a mail
    /// the server sent.
    Vks,
    /// HKP over TLS (`hkps`, `/pks/lookup` and `/pks/add`): the server lists
    /// whatever is uploaded, whoever uploads it.
    Hkp,
}

/// A keyserver the engine looks OpenPGP keys up on
/// ([`Query::DiscoverKeys`](crate::Query::DiscoverKeys)) and publishes the
/// person's own keys to ([`Command::PublishKey`](crate::Command::PublishKey)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keyserver {
    /// `https://host` or `https://host:port`: only TLS is spoken, and the
    /// URL has no path, query or userinfo.
    pub url: String,
    pub protocol: KeyserverProtocol,
}

/// Where [`Command::PublishKey`](crate::Command::PublishKey) puts a key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum KeyPublishTarget {
    /// A keyserver of the configured list, by its URL
    /// ([`Query::Keyservers`](crate::Query::Keyservers)). Every address of
    /// the key that belongs to one of the person's accounts is published.
    Keyserver { url: String },
    /// The Web Key Directory of the address's domain, by the mail protocol
    /// of draft-koch-openpgp-webkey-service: the key goes to the provider's
    /// submission address, which asks for a confirmation the engine answers.
    WebKeyDirectory { address: EmailAddress },
}

/// What a keyserver says of an address of an uploaded key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStatus {
    /// The server holds the key but does not list the address.
    Unpublished,
    /// The server sent the owner a mail and waits for the link in it to be
    /// followed.
    Pending,
    /// The address is listed.
    Published,
    /// The key is revoked.
    Revoked,
}

/// One address of a key uploaded to a verifying keyserver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressVerification {
    /// Lowercase.
    pub address: String,
    pub status: VerificationStatus,
}

/// How far publishing a key has come.
#[derive(derive_more::Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum KeyPublicationState {
    /// An HKP server took the key; nothing more is expected (HKP has no way
    /// to ask whether the server lists it).
    Submitted,
    /// A verifying keyserver holds the key. `token` names the upload; each
    /// address is listed once its owner follows the link in the server's mail
    /// (the `Pending` ones were mailed).
    Uploaded {
        #[debug(skip)]
        token: String,
        addresses: Vec<AddressVerification>,
    },
    /// The key went to the provider's `submission` address, and its
    /// confirmation request has not been answered yet. The engine answers
    /// it when the person opens the message.
    AwaitingConfirmation { submission: EmailAddress },
    /// The engine answered the provider's confirmation request: the
    /// provider publishes the key once it has checked the answer.
    Confirmed,
}

/// A key the person published, where, and how far it came.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyPublication {
    pub key: KeyId,
    pub target: KeyPublishTarget,
    pub state: KeyPublicationState,
    /// When the state last changed, in seconds since the Unix epoch.
    pub updated: i64,
}
