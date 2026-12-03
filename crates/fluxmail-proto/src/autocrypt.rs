use serde::{Deserialize, Serialize};

use crate::KeyOrigin;

/// An OpenPGP key a lookup found for an address and the engine may import
/// ([`Query::DiscoverKeys`], [`Command::ImportDiscoveredKey`]). Only keys
/// with a user id for the address are found.
///
/// [`Query::DiscoverKeys`]: crate::Query::DiscoverKeys
/// [`Command::ImportDiscoveredKey`]: crate::Command::ImportDiscoveredKey
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredKey {
    /// The OpenPGP fingerprint, uppercase hex.
    pub fingerprint: String,
    /// The addresses the key's user ids name, lowercase.
    pub addresses: Vec<String>,
    /// The user ids, for display.
    pub names: Vec<String>,
    /// Seconds since the Unix epoch.
    pub created: i64,
    pub expires: Option<i64>,
    /// Where it was found: [`KeyOrigin::Wkd`] or [`KeyOrigin::Keyserver`].
    pub origin: KeyOrigin,
    /// The engine already holds this key.
    pub held: bool,
}

/// What an account tells correspondents about encrypting to it: the
/// `prefer-encrypt` attribute of the `Autocrypt` header it sends
/// ([`Command::SetAutocryptPreference`]).
///
/// [`Command::SetAutocryptPreference`]: crate::Command::SetAutocryptPreference
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutocryptPreference {
    /// No `prefer-encrypt` attribute: encrypt when the sender chooses to.
    #[default]
    NoPreference,
    /// `prefer-encrypt=mutual`: mail to this account may be encrypted by
    /// default when both sides agree.
    Mutual,
}

/// Whether a message to some recipients should be encrypted, by Autocrypt's
/// recommendation algorithm ([`Query::EncryptionRecommendation`]).
///
/// [`Query::EncryptionRecommendation`]: crate::Query::EncryptionRecommendation
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EncryptionRecommendation {
    /// Encryption is not possible: a recipient has no usable key, or the
    /// account has none.
    Disable,
    /// Possible, but the keys may be out of date: encrypt only when the
    /// person asks.
    Discourage,
    /// Possible: let the person choose.
    Available,
    /// Possible, and the person should have to opt out of it.
    Encrypt,
}
