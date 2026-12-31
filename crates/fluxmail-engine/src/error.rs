use fluxmail_proto::{
    AccountId, CalendarEventId, CalendarId, ContactId, DirectoryId, EmailAddress, Failure,
    FailureKind, IdentityId, KeyId, MailboxId, MailboxRole, MessageId, OperationId, OutboxId,
    SavedSearchId, TagId, TemplateId, ThreadId,
};

use crate::{
    AuthError, AuthErrorKind, CryptoError, DiscoveryError, Engine, MailAuthError, RemoteError,
    RemoteErrorKind, SecretsError, StorageError,
};

/// Why the engine refused or failed a query or command, or a sync round.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("an account for {0} already exists")]
    AccountExists(EmailAddress),
    #[error("no account has id {0}")]
    AccountNotFound(AccountId),
    #[error("the consequences of removing this account have changed")]
    AccountRemovalChanged,
    #[error("review the mail that could be sent or saved through the new server settings")]
    OutgoingServerChanged,
    #[error(
        "Switching to or from the Gmail API requires a new account. Remove this account before adding it again with the same address."
    )]
    GmailProtocolChange,
    #[error(
        "this account still holds mail or changes for another mailbox, so its Microsoft delegate cannot be changed in place"
    )]
    GraphMailboxInUse,
    #[error("the JMAP account has a submission awaiting a server outcome")]
    PendingSubmission,
    #[error("{waiting} unsent messages or changes still wait for the mailbox the account opens")]
    MailboxInUse { waiting: usize },
    #[error("the display name is longer than {max} characters", max = Engine::MAX_DISPLAY_NAME_CHARS)]
    DisplayNameTooLong,
    #[error("the display name contains control characters")]
    DisplayNameControlCharacters,
    #[error(
        "the sync interval must be between {min} and {max} seconds",
        min = fluxmail_proto::Account::MIN_SYNC_INTERVAL_SECS,
        max = fluxmail_proto::Account::MAX_SYNC_INTERVAL_SECS
    )]
    InvalidSyncInterval,
    #[error("a server host is empty or contains whitespace or control characters")]
    InvalidHost,
    #[error("a server port is 0")]
    InvalidPort,
    #[error("{0}")]
    InvalidPubSub(String),
    #[error("the username is empty or contains control characters")]
    InvalidUsername,
    #[error("the password is empty")]
    EmptyPassword,
    #[error("the access token is empty")]
    EmptyToken,
    #[error("no key has id {0}")]
    KeyNotFound(KeyId),
    #[error("the certificate cannot be used: {0}")]
    InvalidCertificate(String),
    #[error("a SHA-256 fingerprint is 64 hexadecimal digits")]
    InvalidFingerprint,
    #[error("no trusted certificate authority has SHA-256 {0}")]
    AuthorityNotFound(String),
    #[error("no certificate is pinned for {host}:{port}")]
    PinNotFound { host: String, port: u16 },
    #[error("{0}")]
    InvalidBypass(String),
    #[error("no identity has id {0}")]
    IdentityNotFound(IdentityId),
    #[error("the secret store has no DKIM key for identity {0}; set the key again")]
    DkimKeyMissing(IdentityId),
    #[error("{0}")]
    InvalidDkimSetup(String),
    #[error(transparent)]
    MailAuth(#[from] MailAuthError),
    #[error("no outbox entry has id {0}")]
    OutboxNotFound(OutboxId),
    #[error("no queued operation has id {0}")]
    OperationNotFound(OperationId),
    #[error(
        "queued operation {0} has not failed yet: it is still being sent, and only a failed one can be given up"
    )]
    OperationNotFailed(OperationId),
    #[error("{0}")]
    OutgoingInvalid(String),
    /// A draft cannot hold what the message is.
    #[error("{0}")]
    NotEditable(&'static str),
    #[error("the outbox entry {0} is being sent, so it cannot be edited")]
    OutboxBusy(OutboxId),
    #[error("another reply appeared or changed after review")]
    ReplyActivityChanged,
    #[error("the outbox entry {0} may already have been sent, so it cannot be taken back")]
    OutboxUnconfirmed(OutboxId),
    #[error("{0}")]
    InvalidTransfer(String),
    #[error("the file system refused: {0}")]
    File(#[from] crate::FileError),
    #[error("{0}")]
    InvalidBackup(String),
    #[error("{0}")]
    InvalidCalendar(String),
    #[error("no calendar has id {0}")]
    CalendarNotFound(CalendarId),
    #[error("no calendar event has id {0}")]
    CalendarEventNotFound(CalendarEventId),
    #[error(
        "the backup is of format version {found}, newer than the version {supported} this engine reads"
    )]
    BackupTooNew { found: u32, supported: u32 },
    #[error("the passphrase does not open the secret keys of the backup")]
    BackupPassphrase,
    #[error("the message is {size} bytes, more than the {limit} bytes the server accepts")]
    TooLarge { size: u64, limit: u64 },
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
    /// The access rights the server gave the account in a shared mailbox
    /// (RFC 4314) forbid the change.
    #[error("the server's access rights do not let this account {action} mailbox {mailbox}")]
    NotPermitted {
        mailbox: MailboxId,
        action: &'static str,
    },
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
    #[error("moving mail to another account would discard linked work. Copy it instead")]
    TransferProtected,
    #[error("the server has not yet saved this copy. Wait for sync or use the original message")]
    CopyPending,
    #[error("message {0} is no longer in the folder it moved to")]
    MessageMoved(MessageId),
    #[error("no conversation has id {0}")]
    ThreadNotFound(ThreadId),
    #[error(
        "Microsoft Graph may have copied message {0}. Check the destination folder before copying it again."
    )]
    CopyOutcomeUnknown(MessageId),
    #[error(
        "a mailbox name is empty, too long, or contains control characters or a path separator"
    )]
    InvalidMailboxName,
    #[error("the mailbox color is outside the server's supported palette")]
    InvalidMailboxColor,
    /// An access list entry that cannot be sent as given: an empty or
    /// control-character identifier, or rights that are not RFC 4314 letters.
    #[error("{0}")]
    InvalidAcl(String),
    /// A quota root that cannot be sent as given.
    #[error("{0}")]
    InvalidQuota(String),
    #[error("{0:?} is not a valid keyword")]
    InvalidKeyword(String),
    /// A filter rule or automatic reply that cannot be kept as given: a
    /// folder the account lacks, a value its host cannot write.
    #[error("{0}")]
    InvalidRule(String),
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
    #[error("downloads are paused while the removal of the account is confirmed")]
    DownloadsHeld,
    #[error("the account's sync worker did not answer in time")]
    FetchTimedOut,
    #[error("the account stopped syncing")]
    SyncStopped,
    #[error("the export was stopped")]
    ExportStopped,
    #[error("storage failed: {0}")]
    Storage(#[from] StorageError),
    #[error("the engine's storage lock was poisoned by an earlier panic")]
    Poisoned,
    #[error("no directory has id {0}")]
    DirectoryNotFound(DirectoryId),
    /// A directory or a directory lookup that cannot be done as given.
    #[error("{0}")]
    InvalidDirectory(String),
    #[error("no directory holds a certificate for {0} that can be used")]
    DirectoryCertificateNotFound(String),
    #[error("the certificate {fingerprint} is not trusted for {address}")]
    TrustNotFound {
        fingerprint: String,
        address: String,
    },
    #[error("no contact has id {0}")]
    ContactNotFound(ContactId),
    #[error("contact {0} changed or was removed")]
    ContactChanged(ContactId),
    #[error("the sender, template or reviewed contact list changed")]
    ContactMergeChanged,
    #[error("conflicting vCard IDs or the reviewed address book changed")]
    ContactImportConflict,
    #[error(
        "the server kept its contact changes; check the address book for local sync conflict copies or restored contacts"
    )]
    ContactSyncConflict,
    /// A contact, vCard or CardDAV setting that cannot be kept as given.
    #[error("{0}")]
    InvalidContact(String),
    #[error("no saved search has id {0}")]
    SavedSearchNotFound(SavedSearchId),
    #[error("a saved search named {0:?} exists already")]
    SavedSearchExists(String),
    #[error("no tag has id {0}")]
    TagNotFound(TagId),
    #[error("a tag named {0:?} exists already")]
    TagExists(String),
    /// A tag that cannot be kept as given: an empty name or one too long.
    #[error("{0}")]
    InvalidTag(String),
    /// A search or saved search that cannot be run or kept as given: a
    /// cursor no search gave, or a name that is empty or too long.
    #[error("{0}")]
    InvalidSearch(String),
    #[error("the account or server approved for this search has changed")]
    SearchTargetChanged,
    #[error("{0}")]
    InvalidRecord(String),
    #[error("the local message record changed while it was being edited")]
    RecordChanged,
    #[error("sync the JMAP account once to identify its mailbox before transferring records")]
    RecordMailboxUnknown,
    #[error("the attachment cache changed since it was reviewed")]
    AttachmentCacheChanged,
    #[error("the destination calendar changed")]
    CalendarChanged,
    #[error("the calendar cannot safely answer one occurrence of this invitation")]
    CalendarReplyUnsupported,
    /// A keyserver or key publication that cannot be done as given.
    #[error("{0}")]
    InvalidKeyserver(String),
    #[error("no template has id {0}")]
    TemplateNotFound(TemplateId),
    #[error("a template named {0:?} exists already")]
    TemplateExists(String),
    #[error("the reviewed mail merge template changed")]
    MergeTemplateChanged,
    /// A template or a mail merge that cannot be kept or run as given.
    #[error("{0}")]
    InvalidTemplate(String),
    #[error("message {0} has no reply reminder")]
    ReminderNotFound(MessageId),
    /// A reply reminder that cannot be set as given.
    #[error("{0}")]
    InvalidReminder(String),
    /// A decision about a sender that cannot be kept as given: no address,
    /// or one of the person's own.
    #[error("{0}")]
    InvalidSender(String),
    #[error("mailbox {0} has no retention policy")]
    RetentionNotFound(MailboxId),
    /// A retention policy that cannot be kept as given.
    #[error("{0}")]
    InvalidRetention(String),
    /// A translation request that cannot be carried out as given.
    #[error("{0}")]
    InvalidTranslation(String),
    /// A name that is not a public domain name.
    #[error("not a domain name: {0:?}")]
    InvalidDomain(String),
    #[error("{0}")]
    Unsubscribe(#[from] fluxmail_proto::UnsubscribeError),
    /// The translation service failed a request.
    #[error("translation failed: {0}")]
    Translation(RemoteError),
}

fn describe(error: &RemoteError) -> String {
    match error.kind {
        RemoteErrorKind::Rejected => format!("the mail server refused the login: {error}"),
        RemoteErrorKind::Denied => format!("the mail server denied the account this: {error}"),
        RemoteErrorKind::OverQuota => format!("the mail server's quota is reached: {error}"),
        RemoteErrorKind::Unreachable => format!("the mail server cannot be reached: {error}"),
        RemoteErrorKind::RateLimited => {
            format!("the mail server's request rate is limited: {error}")
        }
        RemoteErrorKind::Paced => error.message.clone(),
        RemoteErrorKind::Protocol => format!("the mail server failed a request: {error}"),
        RemoteErrorKind::Unsupported => format!("the mail server cannot do this: {error}"),
        RemoteErrorKind::UntrustedCertificate => error.message.clone(),
        RemoteErrorKind::InvalidInput => format!("the mail server refused the request: {error}"),
        RemoteErrorKind::Deferred => {
            format!("the mail server asked to try again later: {error}")
        }
        RemoteErrorKind::MailboxUnavailable => {
            format!("the mailbox is no longer available: {error}")
        }
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        let kind = match &error {
            Error::CopyOutcomeUnknown(_)
            | Error::AccountExists(_)
            | Error::AccountRemovalChanged
            | Error::OutgoingServerChanged
            | Error::GmailProtocolChange
            | Error::GraphMailboxInUse
            | Error::PendingSubmission
            | Error::OperationNotFailed(_)
            | Error::SavedSearchExists(_)
            | Error::SearchTargetChanged
            | Error::TagExists(_)
            | Error::TemplateExists(_)
            | Error::ContactChanged(_)
            | Error::ContactMergeChanged
            | Error::MergeTemplateChanged
            | Error::ContactImportConflict
            | Error::RecordChanged
            | Error::RecordMailboxUnknown
            | Error::AttachmentCacheChanged
            | Error::CalendarChanged
            | Error::ContactSyncConflict
            | Error::MailboxExists(_) => FailureKind::Conflict,
            Error::MailboxInUse { waiting } => FailureKind::MailboxInUse {
                waiting: u32::try_from(*waiting).unwrap_or(u32::MAX),
            },
            Error::AccountNotFound(_)
            | Error::KeyNotFound(_)
            | Error::AuthorityNotFound(_)
            | Error::DirectoryNotFound(_)
            | Error::ContactNotFound(_)
            | Error::SavedSearchNotFound(_)
            | Error::TagNotFound(_)
            | Error::TemplateNotFound(_)
            | Error::ReminderNotFound(_)
            | Error::RetentionNotFound(_)
            | Error::DirectoryCertificateNotFound(_)
            | Error::TrustNotFound { .. }
            | Error::PinNotFound { .. }
            | Error::IdentityNotFound(_)
            | Error::OutboxNotFound(_)
            | Error::MessageNotFound(_)
            | Error::MessageGone(_)
            | Error::CalendarNotFound(_)
            | Error::CalendarEventNotFound(_)
            | Error::MailboxNotFound(_)
            | Error::OperationNotFound(_)
            | Error::ThreadNotFound(_)
            | Error::NoRoleMailbox { .. } => FailureKind::NotFound,
            Error::TransferProtected => FailureKind::TransferProtected,
            Error::CopyPending => FailureKind::CopyPending,
            Error::MessageBusy(_)
            | Error::MessageMoved(_)
            | Error::MailboxBusy(_)
            | Error::ReplyActivityChanged
            | Error::OutboxBusy(_) => FailureKind::Conflict,
            Error::NotEditable(_) => FailureKind::InvalidInput,
            Error::OutboxUnconfirmed(_) => FailureKind::Unconfirmed,
            Error::DisplayNameTooLong
            | Error::DisplayNameControlCharacters
            | Error::InvalidSyncInterval
            | Error::InvalidHost
            | Error::InvalidPort
            | Error::InvalidPubSub(_)
            | Error::InvalidUsername
            | Error::InvalidCertificate(_)
            | Error::InvalidBypass(_)
            | Error::InvalidFingerprint
            | Error::EmptyPassword
            | Error::InvalidTransfer(_)
            | Error::InvalidBackup(_)
            | Error::EmptyToken
            | Error::OutgoingInvalid(_)
            | Error::TooLarge { .. }
            | Error::InvalidDkimSetup(_)
            | Error::MailboxUnusable(_)
            | Error::CrossAccount
            | Error::InvalidMailboxName
            | Error::InvalidMailboxColor
            | Error::InvalidKeyword(_)
            | Error::InvalidRule(_)
            | Error::InvalidAcl(_)
            | Error::InvalidQuota(_)
            | Error::InvalidDirectory(_)
            | Error::InvalidContact(_)
            | Error::InvalidRecord(_)
            | Error::InvalidSearch(_)
            | Error::InvalidTag(_)
            | Error::InvalidKeyserver(_)
            | Error::InvalidTemplate(_)
            | Error::InvalidReminder(_)
            | Error::InvalidSender(_)
            | Error::InvalidRetention(_)
            | Error::InvalidTranslation(_)
            | Error::InvalidDomain(_)
            | Error::InvalidCalendar(_)
            | Error::AccountNotConfigured(_) => FailureKind::InvalidInput,
            Error::Unsubscribe(reason) => FailureKind::Unsubscribe(*reason),
            Error::PasswordMissing(_) => FailureKind::Unauthenticated,
            Error::NotPermitted { .. } => FailureKind::PermissionDenied,
            Error::Auth(error) => match error.kind {
                AuthErrorKind::Denied | AuthErrorKind::TimedOut => FailureKind::Unauthenticated,
                AuthErrorKind::Invalid => FailureKind::InvalidInput,
                AuthErrorKind::Unreachable | AuthErrorKind::NotConfigured => {
                    FailureKind::Unavailable
                }
                AuthErrorKind::Unsupported => FailureKind::Unsupported,
                AuthErrorKind::Expired => FailureKind::CodeExpired,
                AuthErrorKind::WrongAddress => FailureKind::WrongAddress,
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
                RemoteErrorKind::MailboxUnavailable => FailureKind::MailboxUnavailable,
                RemoteErrorKind::Rejected => FailureKind::Unauthenticated,
                RemoteErrorKind::Unsupported => FailureKind::Unsupported,
                RemoteErrorKind::Denied => FailureKind::PermissionDenied,
                RemoteErrorKind::OverQuota => FailureKind::QuotaExceeded,
                RemoteErrorKind::RateLimited | RemoteErrorKind::Paced => FailureKind::RateLimited,
                RemoteErrorKind::UntrustedCertificate => FailureKind::UntrustedCertificate,
                RemoteErrorKind::InvalidInput => FailureKind::InvalidInput,
                RemoteErrorKind::Unreachable
                | RemoteErrorKind::Protocol
                | RemoteErrorKind::Deferred => FailureKind::Unavailable,
            },
            Error::Translation(remote) => match remote.kind {
                RemoteErrorKind::MailboxUnavailable => FailureKind::MailboxUnavailable,
                RemoteErrorKind::Rejected => FailureKind::Unauthenticated,
                RemoteErrorKind::Unsupported => FailureKind::Unsupported,
                RemoteErrorKind::Denied => FailureKind::PermissionDenied,
                RemoteErrorKind::OverQuota => FailureKind::QuotaExceeded,
                RemoteErrorKind::RateLimited | RemoteErrorKind::Paced => FailureKind::RateLimited,
                RemoteErrorKind::UntrustedCertificate => FailureKind::UntrustedCertificate,
                RemoteErrorKind::InvalidInput => FailureKind::InvalidInput,
                RemoteErrorKind::Unreachable
                | RemoteErrorKind::Protocol
                | RemoteErrorKind::Deferred => FailureKind::Unavailable,
            },
            Error::MailAuth(error) => match error {
                MailAuthError::Invalid(_) => FailureKind::InvalidInput,
                MailAuthError::Failed(_) => FailureKind::Internal,
            },
            Error::DkimKeyMissing(_)
            | Error::Secrets(_)
            | Error::Discovery(_)
            | Error::SyncUnavailable(_)
            | Error::FetchTimedOut
            | Error::SyncStopped
            | Error::ExportStopped
            | Error::Storage(_) => FailureKind::Unavailable,
            Error::Poisoned => FailureKind::Internal,
            Error::File(file) => match file.kind {
                crate::FileErrorKind::Unsupported => FailureKind::Unsupported,
                crate::FileErrorKind::NotFound => FailureKind::NotFound,
                crate::FileErrorKind::Exists => FailureKind::Conflict,
                crate::FileErrorKind::Denied => FailureKind::PermissionDenied,
                crate::FileErrorKind::Io => FailureKind::Unavailable,
            },
            Error::BackupTooNew { .. } | Error::CalendarReplyUnsupported => {
                FailureKind::Unsupported
            }
            Error::BackupPassphrase => FailureKind::WrongPassphrase,
            Error::DownloadsHeld => FailureKind::DownloadsHeld,
        };
        let failure = Failure::new(kind, error.to_string());
        match &error {
            Error::Remote(remote) => match &remote.status {
                Some(status) => failure.with_status(status.clone()),
                None => failure,
            },
            _ => failure,
        }
    }
}
