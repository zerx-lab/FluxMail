//! Moving mail and settings in and out of the engine as files: exports of
//! whole folders and accounts, Maildir, the settings backup, and which
//! folders announce new mail.
//!
//! Nothing here touches a file system: the engine writes and reads files
//! through the host it runs in, and these types only name where (a path the
//! host understands) and report what happened.

use serde::{Deserialize, Serialize};

use crate::{AccountId, Bytes, EmailAddress, Failure, MailboxId, MessageFormat, MessageId};

mod mbox;

/// The portable identity of a mailbox. Never transfer account row ids,
/// session URLs, usernames or credentials to identify a saved view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferMailbox {
    pub address: EmailAddress,
    pub delegate: Option<TransferDelegate>,
}

/// A JMAP default can name different mailboxes on different devices.
/// Keep the actual resolved id, including for an implicit default.
#[derive(derive_more::Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferDelegate {
    Jmap(#[debug(skip)] String),
    Graph(EmailAddress),
}

impl TransferMailbox {
    pub fn same_as(&self, other: &Self) -> bool {
        self.address
            .as_str()
            .eq_ignore_ascii_case(other.address.as_str())
            && match (&self.delegate, &other.delegate) {
                (Some(TransferDelegate::Graph(a)), Some(TransferDelegate::Graph(b))) => {
                    a.as_str().eq_ignore_ascii_case(b.as_str())
                }
                (left, right) => left == right,
            }
    }
}

impl MessageFormat {
    /// Maximum size of a single original, including a member of an archive.
    pub const MAX_IMPORT_BYTES: u64 = 64 * 1024 * 1024;

    /// Recognize a mail header block before treating an arbitrary picked
    /// file as a message. Keep folded headers, older whitespace before the
    /// colon, non-UTF-8 values and header-only messages. Never inspect the
    /// body as text: MIME attachments may be binary.
    pub fn has_mail_headers(data: &[u8]) -> bool {
        let mut recognized = false;
        let mut previous = false;
        for line in header_lines(data) {
            if line.contains(&0) {
                return false;
            }
            if previous
                && line
                    .first()
                    .is_some_and(|byte| matches!(byte, b' ' | b'\t'))
            {
                continue;
            }
            let Some(name) = field_name(line) else {
                return false;
            };
            if name.is_empty() || !name.iter().all(u8::is_ascii_graphic) {
                return false;
            }
            previous = true;
            recognized |= is_mail_field(name);
        }
        recognized
    }

    /// Whether the header block names a mail field, whatever else it holds.
    /// Enough for a message of an mbox file or a Maildir that holds mail: a
    /// broken header line, which mail does carry, must not keep it out.
    pub fn names_mail_field(data: &[u8]) -> bool {
        header_lines(data).filter_map(field_name).any(is_mail_field)
    }
}

/// The lines of a message before its first blank one, without their ends.
fn header_lines(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.split(|byte| *byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .take_while(|line| !line.is_empty())
}

/// What stands before the colon of a header line.
fn field_name(line: &[u8]) -> Option<&[u8]> {
    let colon = line.iter().position(|byte| *byte == b':')?;
    line.get(..colon).map(<[u8]>::trim_ascii_end)
}

fn is_mail_field(name: &[u8]) -> bool {
    const FIELDS: &[&[u8]] = &[
        b"From",
        b"To",
        b"Cc",
        b"Bcc",
        b"Sender",
        b"Reply-To",
        b"Subject",
        b"Date",
        b"Message-ID",
        b"In-Reply-To",
        b"References",
        b"Received",
        b"Return-Path",
        b"Delivered-To",
        b"Resent-From",
        b"Resent-To",
        b"MIME-Version",
        b"Content-Type",
    ];
    FIELDS.iter().any(|field| name.eq_ignore_ascii_case(field))
}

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

/// Maximum number of explicitly selected ids in a single export request.
/// Folder and account exports have no such limit.
pub const MAX_ARCHIVE_SELECTION: usize = 10_000;

/// Which messages a folder export takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveFilter {
    All,
    Unread,
    Starred,
}

/// What an archive reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ArchiveScope {
    Account(AccountId),
    Mailbox {
        mailbox: MailboxId,
        filter: ArchiveFilter,
    },
    /// One mbox in the requested order. Repeated ids are ignored. Folders,
    /// threads and other copies of the same mail are never added implicitly.
    /// Accepts one to [`MAX_ARCHIVE_SELECTION`] ids across accounts.
    Messages(Vec<MessageId>),
}

/// How to handle original messages that are missing from the local cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveSource {
    FetchMissing,
    /// Never contact a server. Missing originals count as
    /// [`ExportReport::unreadable`].
    LocalOnly,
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
    /// The output path supplied to the export query. For staged exports
    /// this identifies the temporary file or directory.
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
    /// Messages left out because their original was unavailable locally in
    /// offline mode, the server refused it or a move had not reached it.
    #[serde(default)]
    pub unreadable: u32,
    /// Bytes of message text written (without the framing the format adds).
    pub bytes: u64,
}

/// Maximum number of originals checked on one explicit retry. Callers
/// importing several files together share this budget across those files.
pub const MAX_IMPORT_CHECKS: usize = 4096;

/// A message without a Message-ID written before an import stopped. This
/// only names a candidate. The engine checks the target and original bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportCheck {
    /// Zero-based position in that import, counting skipped messages too.
    pub position: u32,
    pub mailbox: MailboxId,
    pub message: MessageId,
}

/// The separate local destination confirmed for a POP3 Maildir++ inbox.
/// A POP3 inbox itself is reserved for the server's downloaded messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pop3MaildirInbox {
    pub name: String,
    /// An explicitly chosen local folder. If absent, create a new one and
    /// refuse a name that has since been taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailbox: Option<MailboxId>,
    /// Number of messages at the root shown when the user confirmed.
    pub messages: u32,
}

/// An explicit review is valid for this mailbox and upload policy only.
/// Counts and unread state may change while the file picker is open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportDestination {
    pub account: AccountId,
    /// This also pins the resolved target of an implicit JMAP default.
    pub target: TransferMailbox,
    pub mailbox: MailboxId,
    pub fingerprint: String,
    pub path: Vec<String>,
    pub role: crate::MailboxRole,
    pub uploads: bool,
}

/// Exactly one selected message. A member of an mbox includes its original
/// envelope and status headers, preserving flags and mboxrd escaping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewedMail {
    pub format: MessageFormat,
    pub data: Bytes,
}

impl ReviewedMail {
    pub const MAX_MESSAGES: usize = 100_000;
    pub const MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;
}

/// Exactly one source which the user asked to import or retry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum MailImportSource {
    Reviewed {
        destination: ImportDestination,
        messages: Vec<ReviewedMail>,
    },
    File {
        mailbox: MailboxId,
        format: MessageFormat,
        data: Bytes,
    },
    Maildir {
        mailbox: MailboxId,
        path: String,
    },
    MaildirTree {
        account: AccountId,
        path: String,
    },
    /// A tree with mail at its root for a POP3 account. Its other folders
    /// keep their usual mapping and must not collide with the new inbox.
    Pop3MaildirTree {
        account: AccountId,
        path: String,
        inbox: Pop3MaildirInbox,
    },
}

impl MailImportSource {
    /// Decode a Maildir++ folder below the inbox. The picker and importer
    /// must agree on every name that contributes messages to a tree.
    pub fn maildir_folder(name: &str) -> Option<Vec<String>> {
        fn decode(part: &str) -> Option<String> {
            let mut bytes = part.bytes();
            let mut out = Vec::with_capacity(part.len());
            while let Some(byte) = bytes.next() {
                if byte == b'%' {
                    let hex = [bytes.next()?, bytes.next()?];
                    if !hex.iter().all(u8::is_ascii_hexdigit) {
                        return None;
                    }
                    out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
                } else {
                    out.push(byte);
                }
            }
            let value = String::from_utf8(out).ok()?;
            (!value.trim().is_empty() && !value.chars().any(char::is_control)).then_some(value)
        }

        // The writer numbers paths that would collide on a case-insensitive
        // file system. A literal percent sign inside a name is encoded as %25.
        let mut name = name.strip_prefix('.')?;
        if let Some((stem, number)) = name.rsplit_once("%~")
            && !number.is_empty()
            && number.bytes().all(|byte| byte.is_ascii_digit())
        {
            name = stem;
        }
        name.split('.').map(decode).collect()
    }
}

/// What an import of mail did
/// ([`Event::MailImported`](crate::Event::MailImported)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    /// Echoed unchanged for [`Command::ImportMailTracked`](crate::Command::ImportMailTracked).
    /// Other imports have no request identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<Bytes>,
    pub account: AccountId,
    /// The folder the mail went into; `None` for a Maildir tree, which
    /// fills several.
    pub mailbox: Option<MailboxId>,
    /// A POP3 tree's confirmed local inbox, pinned for a partial retry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_inbox: Option<MailboxId>,
    /// Messages stored. They stay when the import then failed.
    pub stored: u32,
    /// Messages left out because their folder holds them, or the import
    /// brought them before: the same Message-ID and the same content.
    /// Only an explicit retry can skip a message without a Message-ID,
    /// when it still has the same original in the same folder.
    pub skipped: u32,
    /// Files of a Maildir left out because none of their header lines is a
    /// mail field.
    #[serde(default)]
    pub left_out: u32,
    /// Messages among the [`stored`](Self::stored) that may be in the folder
    /// twice now: it holds one with the same Message-ID, whose content could
    /// not be fetched from the server to compare.
    #[serde(default)]
    pub unconfirmed: u32,
    /// On partial failure only, at most [`MAX_IMPORT_CHECKS`] local copies
    /// from this source which a subsequent retry can check individually.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<ImportCheck>,
    /// Why the rest did not come in, when the import failed midway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<Failure>,
}

impl ImportReport {
    /// Length of a client-generated import request identifier.
    pub const REQUEST_BYTES: usize = 16;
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
    /// Echoed only for [`Command::RestoreBackupTracked`](crate::Command::RestoreBackupTracked).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<Bytes>,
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

impl RestoreReport {
    /// Length of a client-generated restore request identifier.
    pub const REQUEST_BYTES: usize = ImportReport::REQUEST_BYTES;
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
    fn maildir_folder_names_decode_escapes_and_refuse_empty_or_unreadable_parts() {
        assert_eq!(
            MailImportSource::maildir_folder(".Work.%E5%8F%91%E7%A5%A8%2E100%25"),
            Some(vec!["Work".to_owned(), "发票.100%".to_owned()])
        );
        for bad in [
            "cur",
            ".A..B",
            ".A%zz",
            ".X%FF",
            ".Empty.%20",
            ".Bad%00",
            ".Bad%+1",
            ".100%",
        ] {
            assert_eq!(MailImportSource::maildir_folder(bad), None, "{bad}");
        }
    }

    #[test]
    fn mail_headers_distinguish_legacy_messages_from_other_files() {
        assert!(MessageFormat::has_mail_headers(
            b"X-Old: value\nsUbJeCt : \xff\n folded\n\n\0binary"
        ));
        assert!(MessageFormat::has_mail_headers(b"From: a@example.org"));
        assert!(MessageFormat::has_mail_headers(
            b"Message-Id: <1@old>\r\n\r\n"
        ));
        for file in [
            &b"Just some notes\n\nSubject: text"[..],
            b"{\"subject\":\"notes\"}",
            b"BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n",
            b"%PDF-1.7\nSubject: PDF\n",
            b"Subject: \0broken\n\n",
            b"From someone Mon Jan 1 01:02:03 2024\nSubject: mbox\n",
        ] {
            assert!(!MessageFormat::has_mail_headers(file));
        }
        // A member of an archive needs one mail field among its lines.
        for member in [
            &b"Subject: Hi\r\nlost its indent\r\n\r\n"[..],
            b">From ada Mon Jan 1 01:02:03 2024\nDate : today\n",
            b"X Bad: 1\nX-Nul: \0\nFrom: a@example.org\n\nbody",
        ] {
            assert!(!MessageFormat::has_mail_headers(member));
            assert!(MessageFormat::names_mail_field(member));
        }
        for file in [
            &b"Just some notes\n\nSubject: text"[..],
            b"BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n",
            b"  Subject: folded from nothing\n",
        ] {
            assert!(!MessageFormat::names_mail_field(file));
        }
        assert!(MessageFormat::is_mbox_separator(
            b"From - Sat Dec  7 08:59:31 2024"
        ));
        assert!(!MessageFormat::is_mbox_separator(
            b"From now on: send replies here"
        ));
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
        round_trip(&MailImportSource::Pop3MaildirTree {
            account: AccountId::new(1),
            path: "/tmp/ada".to_owned(),
            inbox: Pop3MaildirInbox {
                name: "Imported inbox".to_owned(),
                mailbox: Some(MailboxId::new(4)),
                messages: 23,
            },
        });
        round_trip(&ImportReport {
            request: Some(Bytes(vec![5; ImportReport::REQUEST_BYTES])),
            account: AccountId::new(1),
            mailbox: None,
            local_inbox: Some(MailboxId::new(4)),
            stored: 20,
            skipped: 3,
            left_out: 1,
            unconfirmed: 2,
            checks: vec![ImportCheck {
                position: 3,
                mailbox: MailboxId::new(4),
                message: MessageId::new(10),
            }],
            failure: Some(Failure::new(crate::FailureKind::Unavailable, "disk")),
        });
        round_trip(&RestoreReport {
            request: Some(Bytes(vec![7; RestoreReport::REQUEST_BYTES])),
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
        assert_eq!(report.request, None);
        assert!(report.issues.is_empty() && report.failure.is_none());
    }
}
