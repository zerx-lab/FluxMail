use fluxmail_proto::{
    AccountId, EmailAddress, Failure, FailureKind, MailboxId, MailboxRole, MessageId,
};

use crate::{DiscoveryError, Engine, RemoteError, RemoteErrorKind, SecretsError, StorageError};

/// Why the engine refused or failed a query or command, or a sync round.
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
    #[error("a server host is empty or contains whitespace or control characters")]
    InvalidHost,
    #[error("a server port is 0")]
    InvalidPort,
    #[error("the username is empty or contains control characters")]
    InvalidUsername,
    #[error("the password is empty")]
    EmptyPassword,
    #[error("no message has id {0}")]
    MessageNotFound(MessageId),
    #[error("message {0} is no longer on its server")]
    MessageGone(MessageId),
    #[error("no mailbox has id {0}")]
    MailboxNotFound(MailboxId),
    #[error("mailbox {0} cannot be used for that: it holds no messages or is the inbox")]
    MailboxUnusable(MailboxId),
    #[error("messages and mailboxes of different accounts cannot be mixed")]
    CrossAccount,
    #[error("account {account} has no mailbox for {role:?}")]
    NoRoleMailbox {
        account: AccountId,
        role: MailboxRole,
    },
    #[error("the account already has a mailbox at {0}")]
    MailboxExists(String),
    #[error("mailbox {0} is still waiting for its server to create it")]
    MailboxBusy(MailboxId),
    #[error("message {0} is still waiting for its server to finish an earlier change")]
    MessageBusy(MessageId),
    #[error(
        "a mailbox name is empty, too long, or contains control characters or a path separator"
    )]
    InvalidMailboxName,
    #[error("{0:?} is not a valid keyword")]
    InvalidKeyword(String),
    #[error("account {0} has no server settings yet")]
    AccountNotConfigured(AccountId),
    #[error("no password is kept for account {0}")]
    PasswordMissing(AccountId),
    /// A mail server refused the login, could not be reached or failed a
    /// request; the failure kind follows the [`RemoteErrorKind`].
    #[error("{}", describe(.0))]
    Remote(#[from] RemoteError),
    #[error("the secret store failed: {0}")]
    Secrets(#[from] SecretsError),
    #[error("looking up server settings failed: {0}")]
    Discovery(#[from] DiscoveryError),
    #[error("account {0} is not syncing, so its messages cannot be fetched now")]
    SyncUnavailable(AccountId),
    #[error("the account's sync worker did not answer in time")]
    FetchTimedOut,
    #[error("the account stopped syncing")]
    SyncStopped,
    #[error("storage failed: {0}")]
    Storage(#[from] StorageError),
    #[error("the engine's storage lock was poisoned by an earlier panic")]
    Poisoned,
    /// Temporary W0 scaffolding: a protocol command or query the engine does
    /// not implement yet. Removed once every one is.
    #[error("{0} is not implemented yet")]
    Pending(&'static str),
}

fn describe(error: &RemoteError) -> String {
    match error.kind {
        RemoteErrorKind::Rejected => format!("the mail server refused the login: {error}"),
        RemoteErrorKind::Unreachable => format!("the mail server cannot be reached: {error}"),
        RemoteErrorKind::Protocol => format!("the mail server failed a request: {error}"),
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        let kind = match &error {
            Error::AccountExists(_) | Error::MailboxExists(_) => FailureKind::Conflict,
            Error::AccountNotFound(_)
            | Error::MessageNotFound(_)
            | Error::MessageGone(_)
            | Error::MailboxNotFound(_)
            | Error::NoRoleMailbox { .. } => FailureKind::NotFound,
            Error::MessageBusy(_) | Error::MailboxBusy(_) => FailureKind::Conflict,
            Error::DisplayNameTooLong
            | Error::DisplayNameControlCharacters
            | Error::InvalidHost
            | Error::InvalidPort
            | Error::InvalidUsername
            | Error::EmptyPassword
            | Error::MailboxUnusable(_)
            | Error::CrossAccount
            | Error::InvalidMailboxName
            | Error::InvalidKeyword(_)
            | Error::AccountNotConfigured(_) => FailureKind::InvalidInput,
            Error::PasswordMissing(_) => FailureKind::Unauthenticated,
            Error::Remote(remote) => match remote.kind {
                RemoteErrorKind::Rejected => FailureKind::Unauthenticated,
                RemoteErrorKind::Unreachable | RemoteErrorKind::Protocol => {
                    FailureKind::Unavailable
                }
            },
            Error::Secrets(_)
            | Error::Discovery(_)
            | Error::SyncUnavailable(_)
            | Error::FetchTimedOut
            | Error::SyncStopped
            | Error::Pending(_)
            | Error::Storage(_) => FailureKind::Unavailable,
            Error::Poisoned => FailureKind::Internal,
        };
        Failure::new(kind, error.to_string())
    }
}
