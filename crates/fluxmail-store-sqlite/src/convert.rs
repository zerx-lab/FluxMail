//! What the database stores, and the engine's types it stands for.

use fluxmail_engine::{MailboxStatus, OpKind, StorageError, StoredMailbox};
use fluxmail_proto::{
    Account, AccountId, Correspondent, EmailAddress, FollowUp, KeywordHue, Mailbox, MailboxId,
    MailboxRole, MessageFlags, MessageId, MessageSummary, Priority, Screening, Sensitivity, TagId,
    ThreadId, UnsubscribeHint,
};
use sea_orm::FromQueryResult;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::entity::{account, mailbox};

/// Stored text that names nothing this build knows.
#[derive(Debug, thiserror::Error)]
#[error("unknown {what} {value:?} in the database")]
pub(crate) struct Unrecognized {
    pub(crate) what: &'static str,
    pub(crate) value: String,
}

/// A row that lacks a value its other columns promise.
#[derive(Debug, thiserror::Error)]
#[error("the database row lacks its {column}")]
struct Incomplete {
    column: &'static str,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct Refused(pub &'static str);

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
        MailboxRole::All => "all",
        MailboxRole::Important => "important",
        MailboxRole::Flagged => "flagged",
        MailboxRole::Snoozed => "snoozed",
        MailboxRole::Scheduled => "scheduled",
        MailboxRole::Memos => "memos",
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
        "all" => MailboxRole::All,
        "important" => MailboxRole::Important,
        "flagged" => MailboxRole::Flagged,
        "snoozed" => MailboxRole::Snoozed,
        "scheduled" => MailboxRole::Scheduled,
        "memos" => MailboxRole::Memos,
        "other" => MailboxRole::Other,
        value => {
            return Err(StorageError::backend(Unrecognized {
                what: "mailbox role",
                value: value.to_owned(),
            }));
        }
    })
}

pub(crate) fn op_kind_text(kind: OpKind) -> &'static str {
    match kind {
        OpKind::Move => "move",
        OpKind::Copy => "copy",
        OpKind::Delete => "delete",
        OpKind::Expunge => "expunge",
        OpKind::Append => "append",
        OpKind::CreateMailbox => "create_mailbox",
        OpKind::RenameMailbox => "rename_mailbox",
        OpKind::DeleteMailbox => "delete_mailbox",
        OpKind::Subscribe => "subscribe",
        OpKind::MarkRead => "mark_read",
        OpKind::SetMailboxColor => "set_mailbox_color",
    }
}

pub(crate) fn op_kind_from_text(text: &str) -> Result<OpKind, StorageError> {
    Ok(match text {
        "move" => OpKind::Move,
        "copy" => OpKind::Copy,
        "delete" => OpKind::Delete,
        "expunge" => OpKind::Expunge,
        "append" => OpKind::Append,
        "create_mailbox" => OpKind::CreateMailbox,
        "rename_mailbox" => OpKind::RenameMailbox,
        "delete_mailbox" => OpKind::DeleteMailbox,
        "subscribe" => OpKind::Subscribe,
        "mark_read" => OpKind::MarkRead,
        "set_mailbox_color" => OpKind::SetMailboxColor,
        value => {
            return Err(StorageError::backend(Unrecognized {
                what: "operation kind",
                value: value.to_owned(),
            }));
        }
    })
}

fn present<T>(value: Option<T>, column: &'static str) -> Result<T, StorageError> {
    value.ok_or_else(|| StorageError::backend(Incomplete { column }))
}

pub(crate) fn address(text: &str) -> Result<EmailAddress, StorageError> {
    EmailAddress::parse(text).map_err(StorageError::backend)
}

pub(crate) fn account(row: account::Model) -> Result<Account, StorageError> {
    let settings = row.settings.as_deref().map(decode).transpose()?;
    let sync_interval_secs = row
        .sync_interval_secs
        .map(u32::try_from)
        .transpose()
        .map_err(StorageError::backend)?;
    Ok(Account {
        id: AccountId::new(row.id),
        display_name: row.display_name,
        address: address(&row.address)?,
        settings,
        sync_interval_secs,
    })
}

/// HIGHESTMODSEQ and a mailbox's SIZE as the database stores them: an `i64`,
/// since SeaORM's rusqlite driver reads no `u64`. RFC 7162 keeps the first
/// below 2^63, and no mailbox holds that many bytes, so a larger value is a
/// server fault worth failing the write for.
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
            size: row
                .status_size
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
            size: status.and_then(|status| status.size),
            has_older: row.has_older,
            subscribed: row.subscribed,
            selectable: row.selectable,
            color: row.color.as_deref().map(decode).transpose()?,
            shared: row.shared,
            rights: row.rights.as_deref().map(decode).transpose()?,
        },
        remote: row.remote,
        local: row.local,
        parent_remote: row.parent_remote,
        uid_validity: row.uid_validity,
        status,
        sync_state: row.sync_state,
        history_from: row.history_from,
    })
}

/// The mailbox as the database holds it, its path and role decoded.
pub(crate) fn decoded_mailbox(row: mailbox::Model) -> Result<StoredMailbox, StorageError> {
    let path = decode(&row.path)?;
    let role = role_from_text(&row.role)?;
    stored_mailbox(row, path, role)
}

/// The flags of a row, whichever query it came from.
pub(crate) fn flags(
    seen: bool,
    flagged: bool,
    answered: bool,
    draft: bool,
    forwarded: bool,
) -> MessageFlags {
    MessageFlags {
        seen,
        flagged,
        answered,
        draft,
        forwarded,
    }
}

/// Keywords as stored: sorted, without duplicates, as JSON.
pub(crate) fn keywords_text(keywords: &[String]) -> Result<String, StorageError> {
    let mut sorted = keywords.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    encode(&sorted)
}

/// Local tags as stored: sorted, without duplicates, as JSON.
pub(crate) fn tags_text(tags: &[TagId]) -> Result<String, StorageError> {
    let mut sorted = tags.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    encode(&sorted)
}

pub(crate) fn tag_color_text(color: fluxmail_proto::KeywordHue) -> Result<String, StorageError> {
    encode(&color)
}

pub(crate) fn tag_color_from_text(text: &str) -> Result<KeywordHue, StorageError> {
    decode(text)
}

/// The names and addresses of `people` as search matches them: each person
/// is "name address", or the address alone; people are joined by a space.
pub(crate) fn people_text<'a>(people: impl IntoIterator<Item = &'a Correspondent>) -> String {
    let mut text = String::new();
    for person in people {
        if !text.is_empty() {
            text.push(' ');
        }
        if let Some(name) = person.name.as_deref().filter(|name| !name.is_empty()) {
            text.push_str(name);
            text.push(' ');
        }
        text.push_str(&person.address);
    }
    text
}

/// A message row joined with its mailbox's account: what lists show.
#[derive(Debug, FromQueryResult)]
pub(crate) struct SummaryRow {
    id: i64,
    account_id: i64,
    mailbox_id: i64,
    thread: i64,
    subject: String,
    sender: Option<String>,
    recipients: String,
    cc: String,
    date: i64,
    seen: bool,
    flagged: bool,
    answered: bool,
    draft: bool,
    forwarded: bool,
    keywords: String,
    tags: String,
    size: u32,
    has_attachments: Option<bool>,
    preview: Option<String>,
    snoozed_until: Option<i64>,
    returned_at: Option<i64>,
    focused: Option<bool>,
    priority: Option<i64>,
    sensitivity: Option<i64>,
    list_id: Option<String>,
    unsubscribe_hint: Option<i64>,
    follow_up_due: Option<i64>,
    follow_up_done: Option<i64>,
    pinned: bool,
    set_aside: bool,
    muted: bool,
    /// [`Screening`] as it takes effect where the message lies.
    screening: i64,
}

impl SummaryRow {
    pub(crate) fn into_summary(self) -> Result<MessageSummary, StorageError> {
        Ok(MessageSummary {
            id: MessageId::new(self.id),
            account: AccountId::new(self.account_id),
            mailbox: MailboxId::new(self.mailbox_id),
            thread: ThreadId::new(self.thread),
            subject: self.subject,
            from: self.sender.as_deref().map(decode).transpose()?,
            to: decode(&self.recipients)?,
            cc: decode(&self.cc)?,
            date: self.date,
            flags: flags(
                self.seen,
                self.flagged,
                self.answered,
                self.draft,
                self.forwarded,
            ),
            keywords: decode(&self.keywords)?,
            tags: decode(&self.tags)?,
            size: self.size,
            has_attachments: self.has_attachments,
            preview: self.preview,
            snoozed_until: self.snoozed_until,
            returned_at: self.returned_at,
            focused: self.focused,
            priority: priority_of(self.priority),
            sensitivity: sensitivity_of(self.sensitivity),
            list_id: self.list_id,
            unsubscribe_hint: match self.unsubscribe_hint {
                Some(1) => Some(UnsubscribeHint::OneClick),
                Some(2) => Some(UnsubscribeHint::Mail),
                Some(3) => Some(UnsubscribeHint::Web),
                _ => None,
            },
            follow_up: follow_up_of(self.follow_up_due, self.follow_up_done),
            pinned: self.pinned,
            set_aside: self.set_aside,
            muted: self.muted,
            screening: screening_of(self.screening),
        })
    }
}

/// The follow-up dates a message's two columns hold; `None` when both are
/// `NULL`.
pub(crate) fn follow_up_of(due: Option<i64>, done: Option<i64>) -> Option<FollowUp> {
    (due.is_some() || done.is_some()).then_some(FollowUp {
        due,
        completed: done,
    })
}

/// How `messages.screening` stores whether a message is kept out of the
/// inbox.
pub(crate) fn screening_code(screening: Screening) -> i64 {
    match screening {
        Screening::Clear => 0,
        Screening::Held => 1,
        Screening::Blocked => 2,
    }
}

fn screening_of(code: i64) -> Screening {
    match code {
        1 => Screening::Held,
        2 => Screening::Blocked,
        _ => Screening::Clear,
    }
}

pub(crate) fn unsubscribe_code(hint: UnsubscribeHint) -> i64 {
    match hint {
        UnsubscribeHint::OneClick => 1,
        UnsubscribeHint::Mail => 2,
        UnsubscribeHint::Web => 3,
    }
}

/// How `messages.priority` stores a message's urgency.
pub(crate) fn priority_code(priority: Option<Priority>) -> Option<i64> {
    priority.map(|priority| match priority {
        Priority::Low => -1,
        Priority::High => 1,
    })
}

fn priority_of(code: Option<i64>) -> Option<Priority> {
    match code? {
        -1 => Some(Priority::Low),
        1 => Some(Priority::High),
        _ => None,
    }
}

/// How `messages.sensitivity` stores a message's sensitivity.
pub(crate) fn sensitivity_code(sensitivity: Option<Sensitivity>) -> Option<i64> {
    sensitivity.map(|sensitivity| match sensitivity {
        Sensitivity::Personal => 1,
        Sensitivity::Private => 2,
        Sensitivity::CompanyConfidential => 3,
    })
}

fn sensitivity_of(code: Option<i64>) -> Option<Sensitivity> {
    match code? {
        1 => Some(Sensitivity::Personal),
        2 => Some(Sensitivity::Private),
        3 => Some(Sensitivity::CompanyConfidential),
        _ => None,
    }
}
