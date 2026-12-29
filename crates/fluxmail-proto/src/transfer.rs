//! Moving mail and settings in and out of the engine as files: exports of
//! whole folders and accounts, Maildir, the settings backup, and which
//! folders announce new mail.
//!
//! Nothing here touches a file system: the engine writes and reads files
//! through the host it runs in, and these types only name where (a path the
//! host understands) and report what happened.

use serde::{Deserialize, Serialize};

use crate::{AccountId, Bytes, EmailAddress, Failure, MailboxId, MessageId};

/// The way a folder or an account is laid out as files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveFormat {
    /// A folder is one mbox file (mboxrd, as [`MessageFormat::Mbox`](crate::MessageFormat)).
    /// An account is a directory with one `<folder>.mbox` file per folder,
    /// the names of a folder and its parents joined by dots.
    Mbox,
    /// A folder is a Maildir: a directory with `cur`, `new` and `tmp`, each
    /// message a file whose name ends in `:2,` and the letters of its flags
    /// (`D` draft, `F` flagged, `P` forwarded, `R` answered, `S` seen). An
    /// account is a Maildir++ tree: its inbox in the directory itself and
    /// every other folder in a Maildir named `.Parent.Child` below it.
    Maildir,
}

/// Where an export takes its messages from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ExportSource {
    /// Every selectable folder of the account, each written apart.
    Account(AccountId),
    Mailbox(MailboxId),
    /// These messages together, of whatever folders and accounts.
    Messages(Vec<MessageId>),
}

/// Which messages of its source an export takes. Every given criterion must
/// hold.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportFilter {
    /// Dated on or after, seconds since the Unix epoch.
    pub since: Option<i64>,
    /// Dated before, seconds since the Unix epoch.
    pub before: Option<i64>,
    pub unread: Option<bool>,
    pub flagged: Option<bool>,
    /// A message of which it is not known yet is read to find out.
    pub has_attachments: Option<bool>,
    /// The sender's name or address contains this, whatever the case.
    pub from: Option<String>,
}

/// An export of mail ([`Query::ExportMail`](crate::Query::ExportMail)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportRequest {
    pub source: ExportSource,
    #[serde(default)]
    pub filter: ExportFilter,
    pub format: ArchiveFormat,
    /// Take the messages too that are only on the server so far. Each goes
    /// from the server into the export and is not stored here, except on a
    /// POP3 account, which stores whatever it downloads. Without meaning for
    /// [`ExportSource::Messages`].
    #[serde(default)]
    pub server: bool,
    /// The file or directory to write. It names the export while it runs
    /// ([`Event::ExportProgress`](crate::Event::ExportProgress),
    /// [`Command::StopExport`](crate::Command::StopExport)).
    pub path: String,
}

/// How far a running export is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportProgress {
    /// The [`ExportRequest::path`] of the export.
    pub path: String,
    /// Messages dealt with, those left out included.
    pub done: u32,
    pub total: u32,
}

/// What an export wrote.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportReport {
    /// Folders written: empty ones too, unless a filter left them empty. 0
    /// for an export of single messages.
    pub folders: u32,
    /// Messages written.
    pub messages: u32,
    /// Those of the [`messages`](Self::messages) that are not stored here and
    /// came straight from their server.
    #[serde(default)]
    pub from_server: u32,
    /// Folders whose server did not list all they hold: messages that are
    /// only there may be missing from the export.
    #[serde(default)]
    pub unlisted: u32,
    /// Messages left out because they were deleted, here or on their server,
    /// while the export ran.
    pub skipped: u32,
    /// Messages left out because their text could not be had: the server
    /// refused it, or a move of the message has yet to reach the server.
    #[serde(default)]
    pub unreadable: u32,
    /// Bytes of message text written (without the framing the format adds).
    pub bytes: u64,
}

/// What an import of mail did
/// ([`Event::MailImported`](crate::Event::MailImported)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    pub account: AccountId,
    /// The folder the mail went into; `None` for a Maildir tree, which
    /// fills several.
    pub mailbox: Option<MailboxId>,
    /// Messages stored. They stay when the import then failed.
    pub stored: u32,
    /// Messages left out because their folder holds them, or the import
    /// brought them before: the same Message-ID and the same content. A
    /// message without a Message-ID is never left out.
    pub skipped: u32,
    /// Messages among the [`stored`](Self::stored) that may be in the folder
    /// twice now: it holds one with the same Message-ID, whose content could
    /// not be fetched from the server to compare.
    #[serde(default)]
    pub unconfirmed: u32,
    /// Why the rest did not come in, when the import failed midway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<Failure>,
}

/// A folder's own say on whether its new mail is announced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MailboxNotify {
    pub mailbox: MailboxId,
    pub notify: bool,
}

/// Which mail is announced with [`Event::NewMail`](crate::Event::NewMail).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewMailSettings {
    /// The folders the person decided for, either way. A folder not listed
    /// announces its new mail when it is an inbox, and only then.
    pub folders: Vec<MailboxNotify>,
    /// Senders whose new mail is marked in the event
    /// ([`Event::NewMail::vip`](crate::Event::NewMail)), lowercase.
    pub vip: Vec<EmailAddress>,
}

/// A part of the settings a backup holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupItem {
    ServerSettings,
    /// The password or sign-in this device keeps for an account.
    Credentials,
    Identity,
    Rules,
    AutomaticReply,
    JunkFilter,
    /// The proxy one account uses.
    AccountProxy,
    Tag,
    SavedSearch,
    Contact,
    ContactGroup,
    /// The proxy of every account without one of its own.
    Proxy,
    ProxyMode,
    ProxyBypass,
    RevocationPolicy,
    CertificateAuthority,
    PinnedCertificate,
    SmimeAuthority,
    SmimeCertificate,
    /// An OpenPGP key or S/MIME certificate of the person or a contact.
    Key,
    /// That a key was verified.
    KeyVerification,
    /// Which folders announce new mail.
    FolderNotifications,
}

/// Why a [`BackupItem`] was left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupReason {
    /// The backup protects it with a passphrase, and none was given.
    PassphraseNeeded,
    /// It needs a password, which a backup never holds: it has to be set
    /// again.
    PasswordNeeded,
    /// It belongs to an account that is not here.
    AccountMissing,
    /// It names a folder that is not here, or not yet.
    FolderMissing,
    /// The secret key is locked: unlock it, then back up again.
    KeyLocked,
    /// The server keeps it in a form the engine cannot edit.
    ServerManaged,
    /// The system's store of secrets could not be read.
    SecretsUnavailable,
    /// The backup lacks something it needs.
    Incomplete,
    /// The engine or a server refused it. The engine's log says why.
    Failed,
}

/// Something a backup or a restore left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupIssue {
    /// The account whose setting it is, for one of an account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<EmailAddress>,
    pub item: BackupItem,
    /// What tells it from others of its kind: a tag's or a rule's name, a
    /// key's fingerprint, a proxy's host and port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub reason: BackupReason,
}

impl BackupIssue {
    pub fn new(item: BackupItem, reason: BackupReason) -> Self {
        Self {
            account: None,
            item,
            name: None,
            reason,
        }
    }

    /// The same issue, of a setting of the account `address`.
    #[must_use]
    pub fn of(mut self, address: &EmailAddress) -> Self {
        self.account = Some(address.clone());
        self
    }

    /// The same issue, about the item called `name`.
    #[must_use]
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }
}

/// A settings backup: the JSON file and what could not be put in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupExport {
    pub data: Bytes,
    /// What the backup lacks and why.
    #[serde(default)]
    pub issues: Vec<BackupIssue>,
}

/// The settings of this device merged with the copy its person's devices
/// share ([`Query::MergeSettings`](crate::Query::MergeSettings)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsMerge {
    /// The shared copy as it should be now.
    pub data: Bytes,
    /// Whether that differs from the copy that was merged.
    pub changed: bool,
    /// Accounts of the shared copy that this device does not have.
    pub offered: Vec<EmailAddress>,
    /// Accounts of this device that another device took out of the shared
    /// copy: they are to be left out from now on.
    pub withdrawn: Vec<EmailAddress>,
}

/// What [`Command::ApplySettings`](crate::Command::ApplySettings) left.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsApplied {
    /// How the settings here and the shared copy stand to each other: the
    /// next merge starts from it. Holds digests, no setting.
    pub state: Bytes,
    /// Something is still to be applied or shared, such as a rule whose
    /// folder has not been synced yet: merge again later.
    pub unfinished: bool,
}

/// What a restore did with one account of the backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoredAccountOutcome {
    /// The engine had no account with the address: it was made from the
    /// backup.
    Added,
    /// The engine had the account already: its server settings, name and
    /// credentials stay as they are, and the backup only adds what it lacks.
    Kept,
}

/// One account of a restored backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoredAccount {
    pub address: EmailAddress,
    pub outcome: RestoredAccountOutcome,
    /// The account has server settings but no credentials here: the backup
    /// never holds a password or token, so the person enters it again (or
    /// signs in again) before the account syncs. Until then its sync state
    /// is failed as unauthenticated. Also set when they could not be read
    /// ([`BackupItem::Credentials`]).
    pub needs_credentials: bool,
}

/// What [`Command::RestoreBackup`](crate::Command::RestoreBackup) did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreReport {
    pub accounts: Vec<RestoredAccount>,
    /// Contacts added; those already in the address book are not repeated.
    pub contacts: u32,
    /// Saved searches added; a name already taken is kept as it is.
    pub saved_searches: u32,
    /// Keys and certificates added.
    pub keys: u32,
    /// What was not applied, and why.
    #[serde(default)]
    pub issues: Vec<BackupIssue>,
    /// Why the restore stopped midway. What it did before stays; the rest of
    /// the backup was not applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<Failure>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip<T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(
        value: &T,
    ) {
        let json = serde_json::to_string(value).unwrap();
        let back: T = serde_json::from_str(&json).unwrap();
        assert_eq!(&back, value, "through {json}");
    }

    #[test]
    fn transfer_types_round_trip_through_json() {
        round_trip(&ArchiveFormat::Maildir);
        assert_eq!(
            serde_json::to_string(&[ArchiveFormat::Mbox, ArchiveFormat::Maildir]).unwrap(),
            r#"["mbox","maildir"]"#
        );
        round_trip(&ExportRequest {
            source: ExportSource::Messages(vec![MessageId::new(4)]),
            filter: ExportFilter {
                since: Some(1),
                from: Some("ada".to_owned()),
                ..ExportFilter::default()
            },
            format: ArchiveFormat::Mbox,
            server: false,
            path: "/tmp/mail.mbox".to_owned(),
        });
        round_trip(&ExportReport {
            folders: 3,
            messages: 120,
            from_server: 20,
            unlisted: 1,
            skipped: 1,
            unreadable: 2,
            bytes: 9_000_000_000,
        });
        round_trip(&NewMailSettings {
            folders: vec![
                MailboxNotify {
                    mailbox: MailboxId::new(4),
                    notify: true,
                },
                MailboxNotify {
                    mailbox: MailboxId::new(1),
                    notify: false,
                },
            ],
            vip: vec![EmailAddress::parse("boss@example.com").unwrap()],
        });
        round_trip(&BackupExport {
            data: Bytes(b"{}".to_vec()),
            issues: vec![
                BackupIssue::new(BackupItem::Rules, BackupReason::ServerManaged)
                    .of(&EmailAddress::parse("ada@example.com").unwrap()),
            ],
        });
        round_trip(&ImportReport {
            account: AccountId::new(1),
            mailbox: Some(MailboxId::new(4)),
            stored: 20,
            skipped: 3,
            unconfirmed: 2,
            failure: Some(Failure::new(crate::FailureKind::Unavailable, "disk")),
        });
        round_trip(&RestoreReport {
            accounts: vec![RestoredAccount {
                address: EmailAddress::parse("ada@example.com").unwrap(),
                outcome: RestoredAccountOutcome::Added,
                needs_credentials: true,
            }],
            contacts: 2,
            saved_searches: 1,
            keys: 4,
            issues: vec![
                BackupIssue::new(BackupItem::Key, BackupReason::PassphraseNeeded).named("AB12"),
            ],
            failure: Some(Failure::new(crate::FailureKind::Unavailable, "disk")),
        });
    }

    #[test]
    fn a_report_written_without_issues_reads_back() {
        let report: RestoreReport = serde_json::from_str(
            r#"{"accounts":[{"address":"ada@example.com","outcome":"kept","needs_credentials":false}],"contacts":0,"saved_searches":0,"keys":0}"#,
        )
        .unwrap();
        assert_eq!(report.accounts[0].outcome, RestoredAccountOutcome::Kept);
        assert!(report.issues.is_empty() && report.failure.is_none());
    }
}
