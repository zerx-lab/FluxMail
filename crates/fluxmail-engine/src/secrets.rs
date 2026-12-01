use std::error::Error as StdError;

use fluxmail_proto::AccountId;

/// Where the engine keeps account passwords, apart from [`Storage`](crate::Storage):
/// the system keychain in the native app, the server's own vault later.
///
/// Calls may block (a keychain can prompt or talk to a daemon); the engine
/// makes them off UI threads.
pub trait Secrets: Send + Sync {
    /// The account's password, if one is kept.
    fn password(&self, account: AccountId) -> Result<Option<String>, SecretsError>;

    /// Keeps `password` for the account, replacing any earlier one.
    fn set_password(&self, account: AccountId, password: &str) -> Result<(), SecretsError>;

    /// Forgets the account's password; forgetting none is not an error.
    fn delete_password(&self, account: AccountId) -> Result<(), SecretsError>;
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
