use std::error::Error as StdError;

use fluxmail_proto::{AccountId, DirectoryId, IdentityId, KeyId};

/// One secret the engine keeps in a [`Secrets`] store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecretSlot {
    /// The password or API token of an account, as the person typed it.
    Password(AccountId),
    /// The OAuth 2.0 refresh token of an account.
    OAuthRefresh(AccountId),
    /// The secret part of a key or certificate the engine holds.
    PrivateKey(KeyId),
    /// The DKIM signing key of an identity, as a PKCS #8 PEM.
    DkimKey(IdentityId),
    /// The password of the proxy connections go through.
    ProxyPassword,
    /// The password of the proxy one account's connections go through, in
    /// place of the global one.
    AccountProxyPassword(AccountId),
    /// The bind password of an LDAP directory.
    DirectoryPassword(DirectoryId),
    /// The password of an account's CardDAV server, when it is not the one
    /// of the account's mail login.
    CardDavPassword(AccountId),
    /// The client a custom OAuth provider registered for an account (RFC
    /// 7591): its id and secret, kept to sign in again without registering
    /// anew.
    OAuthClient(AccountId),
}

/// Where the engine keeps secrets, apart from [`Storage`](crate::Storage):
/// the system keychain in the native app, the server's own vault later.
///
/// Calls may block (a keychain can prompt or talk to a daemon); the engine
/// makes them off UI threads.
pub trait Secrets: Send + Sync {
    /// The secret in `slot`, if one is kept.
    fn get(&self, slot: SecretSlot) -> Result<Option<String>, SecretsError>;

    /// Keeps `value` in `slot`, replacing any earlier one.
    fn set(&self, slot: SecretSlot, value: &str) -> Result<(), SecretsError>;

    /// Forgets the secret in `slot`; forgetting none is not an error.
    fn delete(&self, slot: SecretSlot) -> Result<(), SecretsError>;
}

/// Why a [`Secrets`] call failed: the store is locked, missing or broken.
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct SecretsError(Box<dyn StdError + Send + Sync>);

impl SecretsError {
    pub fn new(error: impl Into<Box<dyn StdError + Send + Sync>>) -> Self {
        Self(error.into())
    }
}
