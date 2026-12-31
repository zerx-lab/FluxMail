use std::fmt;

use serde::{Deserialize, Serialize};

/// A request the engine refused or could not complete, in a form every
/// transport can carry and the UI can show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{kind}: {message}")]
pub struct Failure {
    pub kind: FailureKind,
    /// Human-readable detail for logs and error states.
    pub message: String,
    /// The enhanced status code (RFC 3463, such as `5.1.1`) a mail server
    /// answered with, when it gave one: it tells a wrong address from a
    /// policy refusal and a temporary condition from a final one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

impl Failure {
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            status: None,
        }
    }

    /// The same failure, carrying the server's enhanced status code.
    #[must_use]
    pub fn with_status(mut self, status: impl Into<String>) -> Self {
        self.status = Some(status.into());
        self
    }
}

/// List failures are not account or mail server failures. Never carry the
/// endpoint URL here: it can contain a private subscriber token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum UnsubscribeError {
    #[error("the unsubscribe destination was blocked by network policy")]
    Blocked,
    #[error("could not resolve a public unsubscribe destination")]
    Resolution,
    #[error("could not reach the unsubscribe endpoint")]
    Unreachable,
    #[error("the unsubscribe endpoint did not accept the request")]
    Rejected,
    #[error("could not verify the unsubscribe signature")]
    Verification,
    #[error("the unsubscribe method changed; review it again")]
    Changed,
}

/// What the UI can do about a [`Failure`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// The request itself is wrong; correct the input.
    InvalidInput,
    /// It names something that does not exist (any more).
    NotFound,
    /// It collides with existing state, such as a duplicate account.
    Conflict,
    /// Moving to another account would discard private work associated
    /// with an original. An explicit copy leaves that work in place.
    TransferProtected,
    /// The pending copy can still be refused by the server. Keep the
    /// draft of the requested annotation and retry once it is stored.
    CopyPending,
    /// A message was handed to a server whose answer was lost: it may have
    /// been sent. It cannot be taken back, and sending it again may deliver
    /// it twice.
    Unconfirmed,
    /// The account's credentials are refused by its mail server, or none
    /// are kept for it; ask for them again.
    Unauthenticated,
    /// The engine, its storage, the secret store or a mail server cannot be
    /// reached now; retrying may help.
    Unavailable,
    /// The mail server's request rate limit was reached; retry later.
    RateLimited,
    /// The account's server or protocol cannot do this at all; offer
    /// something else rather than a retry.
    Unsupported,
    /// The account lacks the rights this needs on the server's object (a
    /// shared folder it may not change, an ACL); the account's login is fine.
    PermissionDenied,
    /// The server's storage or sending limit is reached; free space or wait
    /// before trying again.
    QuotaExceeded,
    /// A server's certificate is not trusted. The message ends with the
    /// certificate's SHA-256; `Command::PinCertificate` or
    /// `Command::AddTrustedCertificate` is how a person decides to trust it.
    UntrustedCertificate,
    Unsubscribe(UnsubscribeError),
    /// The passphrase does not open the secret keys of a backup. Nothing of
    /// the backup was restored; ask for the passphrase again.
    WrongPassphrase,
    /// A defect in the engine; retrying will not help.
    Internal,
    /// The code of a device sign-in expired before anyone approved it; ask
    /// for another with `Command::AuthorizeWithDeviceCode`.
    CodeExpired,
    /// The person signed in at the provider with another address than the
    /// account's; sign in again with the right one.
    WrongAddress,
    /// The mailbox a JMAP account opens (`JmapSettings::account_id`) is no
    /// longer among those of its login; `Query::JmapAccounts` names the ones
    /// to choose from.
    MailboxUnavailable,
    /// The account cannot open another mailbox while `waiting` unsent
    /// messages and queued changes are for the one it opens; send them or
    /// give them up first.
    MailboxInUse {
        waiting: u32,
    },
    /// Nothing is downloaded into the account while its removal is being
    /// confirmed (`Command::HoldDownloads`); try again afterwards.
    DownloadsHeld,
}

impl fmt::Display for FailureKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidInput => "invalid input",
            Self::NotFound => "not found",
            Self::Conflict => "conflict",
            Self::TransferProtected => "original has linked work",
            Self::CopyPending => "copy is pending",
            Self::Unconfirmed => "unconfirmed",
            Self::Unauthenticated => "unauthenticated",
            Self::Unavailable => "unavailable",
            Self::RateLimited => "rate limited",
            Self::Unsupported => "unsupported",
            Self::PermissionDenied => "permission denied",
            Self::QuotaExceeded => "quota exceeded",
            Self::UntrustedCertificate => "untrusted certificate",
            Self::Unsubscribe(_) => "unsubscribe failed",
            Self::WrongPassphrase => "wrong passphrase",
            Self::Internal => "internal error",
            Self::CodeExpired => "code expired",
            Self::WrongAddress => "wrong address",
            Self::MailboxUnavailable => "mailbox unavailable",
            Self::MailboxInUse { .. } => "mailbox in use",
            Self::DownloadsHeld => "downloads are paused",
        })
    }
}
