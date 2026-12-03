use fluxmail_proto::{
    AccountId, EmailAddress, Failure, FailureKind, IdentityId, KeyId, MailboxId, MailboxRole,
    MessageId, OutboxId,
};

use crate::{
    AuthError, AuthErrorKind, CryptoError, DiscoveryError, Engine, RemoteError, RemoteErrorKind,
    SecretsError, StorageError,
};

/// Why the engine refused or failed a query or command, or a sync round.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("an account for {0} already exists")]
    AccountExists(EmailAddress),
    #[error("no account has id {0}")]
    AccountNotFound(AccountId),
    #[error(
        "Switching to or from the Gmail API requires a new account. Remove this account before adding it again with the same address."
    )]
    GmailProtocolChange,
    #[error("the JMAP account has a submission awaiting a server outcome")]
    PendingSubmission,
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
    #[error("the access token is empty")]
    EmptyToken,
    #[error("no key has id {0}")]
    KeyNotFound(KeyId),
    #[error("no identity has id {0}")]
    IdentityNotFound(IdentityId),
    #[error("no outbox entry has id {0}")]
    OutboxNotFound(OutboxId),
    #[error("{0}")]
    OutgoingInvalid(String),
    #[error(transparent)]
    Auth(#[from] AuthError),
    #[error(transparent)]
    Crypto(#[from] CryptoError),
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
        "Microsoft Graph may have copied message {0}. Check the destination folder before copying it again."
    )]
    CopyOutcomeUnknown(MessageId),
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
}

fn describe(error: &RemoteError) -> String {
    match error.kind {
        RemoteErrorKind::Rejected => format!("the mail server refused the login: {error}"),
        RemoteErrorKind::Unreachable => format!("the mail server cannot be reached: {error}"),
        RemoteErrorKind::Protocol => format!("the mail server failed a request: {error}"),
        RemoteErrorKind::Unsupported => format!("the mail server cannot do this: {error}"),
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        let kind = match &error {
            Error::CopyOutcomeUnknown(_)
            | Error::AccountExists(_)
            | Error::GmailProtocolChange
            | Error::PendingSubmission
            | Error::MailboxExists(_) => FailureKind::Conflict,
            Error::AccountNotFound(_)
            | Error::KeyNotFound(_)
            | Error::IdentityNotFound(_)
            | Error::OutboxNotFound(_)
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
            | Error::EmptyToken
            | Error::OutgoingInvalid(_)
            | Error::MailboxUnusable(_)
            | Error::CrossAccount
            | Error::InvalidMailboxName
            | Error::InvalidKeyword(_)
            | Error::AccountNotConfigured(_) => FailureKind::InvalidInput,
            Error::PasswordMissing(_) => FailureKind::Unauthenticated,
            Error::Auth(error) => match error.kind {
                AuthErrorKind::Denied | AuthErrorKind::TimedOut => FailureKind::Unauthenticated,
                AuthErrorKind::Invalid => FailureKind::InvalidInput,
                AuthErrorKind::Unreachable | AuthErrorKind::NotConfigured => {
                    FailureKind::Unavailable
                }
            },
            Error::Crypto(error) => match error {
                CryptoError::PassphraseRequired
                | CryptoError::WrongPassphrase
                | CryptoError::Malformed(_)
                | CryptoError::Unusable(_) => FailureKind::InvalidInput,
                CryptoError::Unsupported(_) => FailureKind::Unsupported,
                CryptoError::Lookup(_) => FailureKind::Unavailable,
                CryptoError::Failed(_) => FailureKind::Internal,
            },
            Error::Remote(remote) => match remote.kind {
                RemoteErrorKind::Rejected => FailureKind::Unauthenticated,
                RemoteErrorKind::Unsupported => FailureKind::Unsupported,
                RemoteErrorKind::Unreachable | RemoteErrorKind::Protocol => {
                    FailureKind::Unavailable
                }
            },
            Error::Secrets(_)
            | Error::Discovery(_)
            | Error::SyncUnavailable(_)
            | Error::FetchTimedOut
            | Error::SyncStopped
            | Error::Storage(_) => FailureKind::Unavailable,
            Error::Poisoned => FailureKind::Internal,
        };
        Failure::new(kind, error.to_string())
    }
}
