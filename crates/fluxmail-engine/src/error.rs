use fluxmail_proto::{AccountId, EmailAddress, Failure, FailureKind};

use crate::{Engine, StorageError};

/// Why the engine refused or failed a query or command.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("an account for {0} already exists")]
    AccountExists(EmailAddress),
    #[error("no account has id {0}")]
    AccountNotFound(AccountId),
    #[error("the display name is longer than {max} characters", max = Engine::MAX_DISPLAY_NAME_CHARS)]
    DisplayNameTooLong,
    #[error("the display name contains control characters")]
    DisplayNameControlCharacters,
    #[error("storage failed: {0}")]
    Storage(#[source] StorageError),
    #[error("the engine's storage lock was poisoned by an earlier panic")]
    Poisoned,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        let kind = match &error {
            Error::AccountExists(_) => FailureKind::Conflict,
            Error::AccountNotFound(_) => FailureKind::NotFound,
            Error::DisplayNameTooLong | Error::DisplayNameControlCharacters => {
                FailureKind::InvalidInput
            }
            Error::Storage(_) => FailureKind::Unavailable,
            Error::Poisoned => FailureKind::Internal,
        };
        Failure::new(kind, error.to_string())
    }
}
