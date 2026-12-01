use std::error::Error as StdError;

use fluxmail_proto::{Account, AccountId, NewAccount};

/// Where an [`Engine`](crate::Engine) keeps its state.
///
/// Calls block on I/O and run on the caller's thread: hosts call the engine
/// off UI and async-executor threads.
pub trait Storage: Send {
    /// Every account, oldest first.
    fn accounts(&self) -> Result<Vec<Account>, StorageError>;

    /// Stores `account` as given and returns it with its new id.
    /// [`StorageError::Duplicate`] when its address is taken, compared
    /// case-insensitively.
    fn insert_account(&mut self, account: &NewAccount) -> Result<Account, StorageError>;

    /// Deletes the account; `Ok(false)` when no account has `id`.
    fn delete_account(&mut self, id: AccountId) -> Result<bool, StorageError>;
}

/// Why a [`Storage`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    /// A uniqueness rule refused the write.
    #[error("the record already exists")]
    Duplicate,
    /// The backing store failed or holds data the engine cannot read.
    #[error(transparent)]
    Backend(Box<dyn StdError + Send + Sync>),
}

impl StorageError {
    pub fn backend(error: impl StdError + Send + Sync + 'static) -> Self {
        Self::Backend(Box::new(error))
    }
}
