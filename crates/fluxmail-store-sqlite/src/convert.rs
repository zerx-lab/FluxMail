//! What the database stores, and the engine's types it stands for.

use fluxmail_engine::{MailboxStatus, StorageError, StoredMailbox};
use fluxmail_proto::{
    Account, AccountId, EmailAddress, Endpoint, Mailbox, MailboxId, MailboxRole, MessageFlags,
    MessageId, MessageSummary, Security, ServerSettings,
};
use sea_orm::FromQueryResult;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::entity::{account, mailbox};

/// Stored text that names nothing this build knows.
#[derive(Debug, thiserror::Error)]
#[error("unknown {what} {value:?} in the database")]
struct Unrecognized {
    what: &'static str,
    value: String,
}

/// A row that lacks a value its other columns promise.
#[derive(Debug, thiserror::Error)]
#[error("the database row lacks its {column}")]
struct Incomplete {
    column: &'static str,
}

#[derive(Debug, thiserror::Error)]
#[error("mailbox {0} does not exist")]
pub(crate) struct NoSuchMailbox(pub MailboxId);

pub(crate) fn encode(value: &impl Serialize) -> Result<String, StorageError> {
    serde_json::to_string(value).map_err(StorageError::backend)
}

pub(crate) fn decode<T: DeserializeOwned>(text: &str) -> Result<T, StorageError> {
    serde_json::from_str(text).map_err(StorageError::backend)
}

pub(crate) fn role_text(role: MailboxRole) -> &'static str {
    match role {
        MailboxRole::Inbox => "inbox",
        MailboxRole::Drafts => "drafts",
        MailboxRole::Sent => "sent",
        MailboxRole::Archive => "archive",
        MailboxRole::Junk => "junk",
        MailboxRole::Trash => "trash",
        MailboxRole::Other => "other",
    }
}

fn role_from_text(text: &str) -> Result<MailboxRole, StorageError> {
    Ok(match text {
        "inbox" => MailboxRole::Inbox,
        "drafts" => MailboxRole::Drafts,
        "sent" => MailboxRole::Sent,
        "archive" => MailboxRole::Archive,
        "junk" => MailboxRole::Junk,
        "trash" => MailboxRole::Trash,
        "other" => MailboxRole::Other,
        value => {
            return Err(StorageError::backend(Unrecognized {
                what: "mailbox role",
                value: value.to_owned(),
            }));
        }
    })
}

pub(crate) fn security_text(security: Security) -> &'static str {
    match security {
        Security::Tls => "tls",
        Security::StartTls => "starttls",
    }
}

fn security_from_text(text: &str) -> Result<Security, StorageError> {
    match text {
        "tls" => Ok(Security::Tls),
        "starttls" => Ok(Security::StartTls),
        value => Err(StorageError::backend(Unrecognized {
            what: "connection security",
            value: value.to_owned(),
        })),
    }
}

fn present<T>(value: Option<T>, column: &'static str) -> Result<T, StorageError> {
    value.ok_or_else(|| StorageError::backend(Incomplete { column }))
}

pub(crate) fn account(row: account::Model) -> Result<Account, StorageError> {
    let settings = match row.incoming_host {
        None => None,
        Some(host) => Some(ServerSettings {
            incoming: Endpoint {
                host,
                port: present(row.incoming_port, "incoming_port")?,
                security: security_from_text(&present(
                    row.incoming_security,
                    "incoming_security",
                )?)?,
            },
            outgoing: Endpoint {
                host: present(row.outgoing_host, "outgoing_host")?,
                port: present(row.outgoing_port, "outgoing_port")?,
                security: security_from_text(&present(
                    row.outgoing_security,
                    "outgoing_security",
                )?)?,
            },
            username: present(row.username, "username")?,
        }),
    };
    Ok(Account {
        id: AccountId::new(row.id),
        display_name: row.display_name,
        address: EmailAddress::parse(&row.address).map_err(StorageError::backend)?,
        settings,
    })
}

/// HIGHESTMODSEQ as the database stores it: an `i64`, since SeaORM's
/// rusqlite driver reads no `u64`. RFC 7162 keeps the value below 2^63, so a
/// larger one is a server fault worth failing the write for.
pub(crate) fn mod_seq_to_db(value: Option<u64>) -> Result<Option<i64>, StorageError> {
    value
        .map(i64::try_from)
        .transpose()
        .map_err(StorageError::backend)
}

/// The mailbox as stored; `path` is its already decoded display path.
pub(crate) fn stored_mailbox(
    row: mailbox::Model,
    path: Vec<String>,
    role: MailboxRole,
) -> Result<StoredMailbox, StorageError> {
    let status = match row.status_uid_validity {
        None => None,
        Some(uid_validity) => Some(MailboxStatus {
            uid_validity,
            uid_next: row.status_uid_next,
            exists: present(row.status_exists, "status_exists")?,
            unseen: present(row.status_unseen, "status_unseen")?,
            highest_mod_seq: row
                .status_mod_seq
                .map(u64::try_from)
                .transpose()
                .map_err(StorageError::backend)?,
        }),
    };
    Ok(StoredMailbox {
        mailbox: Mailbox {
            id: MailboxId::new(row.id),
            account: AccountId::new(row.account_id),
            path,
            role,
            total: row.total,
            unread: row.unread,
        },
        remote: row.remote,
        uid_validity: row.uid_validity,
        status,
    })
}

/// The mailbox as the database holds it, its path and role decoded.
pub(crate) fn decoded_mailbox(row: mailbox::Model) -> Result<StoredMailbox, StorageError> {
    let path = decode(&row.path)?;
    let role = role_from_text(&row.role)?;
    stored_mailbox(row, path, role)
}

/// The flags of a row, whichever query it came from.
pub(crate) fn flags(seen: bool, flagged: bool, answered: bool, draft: bool) -> MessageFlags {
    MessageFlags {
        seen,
        flagged,
        answered,
        draft,
    }
}

/// A message row joined with its mailbox's account: what lists show.
#[derive(Debug, FromQueryResult)]
pub(crate) struct SummaryRow {
    id: i64,
    account_id: i64,
    mailbox_id: i64,
    subject: String,
    sender: Option<String>,
    recipients: String,
    date: i64,
    seen: bool,
    flagged: bool,
    answered: bool,
    draft: bool,
    size: u32,
    preview: Option<String>,
}

impl SummaryRow {
    pub(crate) fn into_summary(self) -> Result<MessageSummary, StorageError> {
        Ok(MessageSummary {
            id: MessageId::new(self.id),
            account: AccountId::new(self.account_id),
            mailbox: MailboxId::new(self.mailbox_id),
            subject: self.subject,
            from: self.sender.as_deref().map(decode).transpose()?,
            to: decode(&self.recipients)?,
            date: self.date,
            flags: flags(self.seen, self.flagged, self.answered, self.draft),
            size: self.size,
            preview: self.preview,
        })
    }
}
