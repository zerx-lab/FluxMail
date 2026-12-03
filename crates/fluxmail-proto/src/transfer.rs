//! Moving mail and settings in and out of the engine as files: exports of
//! whole folders and accounts, Maildir, the settings backup, and which
//! folders announce new mail.
//!
//! Nothing here touches a file system: the engine writes and reads files
//! through the host it runs in, and these types only name where (a path the
//! host understands) and report what happened.

use serde::{Deserialize, Serialize};

use crate::{Bytes, EmailAddress, MailboxId};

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

/// What an export wrote.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportReport {
    /// Folders written, empty ones too.
    pub folders: u32,
    /// Messages written.
    pub messages: u32,
    /// Messages left out because they were deleted, here or on their server,
    /// while the export ran.
    pub skipped: u32,
    /// Bytes of message text written (without the framing the format adds).
    pub bytes: u64,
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

/// A settings backup: the JSON file and what could not be put in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupExport {
    pub data: Bytes,
    /// What the backup lacks and why: a rule list a server did not give, a
    /// secret key that is locked.
    #[serde(default)]
    pub warnings: Vec<String>,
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
    /// is failed as unauthenticated.
    pub needs_credentials: bool,
    /// What of the account's settings the restore could not apply, and why.
    #[serde(default)]
    pub notes: Vec<String>,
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
    /// Everything else that was not applied, and why.
    #[serde(default)]
    pub warnings: Vec<String>,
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
        round_trip(&ExportReport {
            folders: 3,
            messages: 120,
            skipped: 1,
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
            warnings: vec!["the rules of one account were not read".to_owned()],
        });
        round_trip(&RestoreReport {
            accounts: vec![RestoredAccount {
                address: EmailAddress::parse("ada@example.com").unwrap(),
                outcome: RestoredAccountOutcome::Added,
                needs_credentials: true,
                notes: vec!["no folder Work".to_owned()],
            }],
            contacts: 2,
            saved_searches: 1,
            keys: 4,
            warnings: Vec::new(),
        });
    }

    #[test]
    fn a_report_written_without_warnings_reads_back() {
        let report: RestoreReport = serde_json::from_str(
            r#"{"accounts":[{"address":"ada@example.com","outcome":"kept","needs_credentials":false}],"contacts":0,"saved_searches":0,"keys":0}"#,
        )
        .unwrap();
        assert_eq!(report.accounts[0].outcome, RestoredAccountOutcome::Kept);
        assert!(report.warnings.is_empty());
    }
}
