//! Local work linked to a message. These fields never become server flags,
//! message headers or part of a reply.

use crate::{AccountId, Bytes, EmailAddress, MessageId, MessageSummary, ReplyReminder};
use serde::{Deserialize, Serialize};

/// A snapshot of the local copies in a folder scope. A message filed in
/// two folders counts twice, even when search would collapse the copies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalMailCoverage {
    /// Last successful scheduled or manual full mail round. Only populated
    /// for a single account. A completed round can still leave older history.
    #[serde(default)]
    pub last_sync: Option<i64>,
    pub messages: u64,
    /// Message text has been indexed, including bodies with no plain text.
    pub indexed: u64,
    /// The original message is held locally. Independent of text indexing.
    pub originals: u64,
    /// Folders known to have more history on their server.
    pub incomplete_folders: u64,
    /// Account and global counts include work waiting for another JMAP
    /// mailbox to reopen. Removing the account removes that work too.
    pub tasks: u64,
    pub expenses: u64,
    /// Files the person explicitly kept for offline use.
    pub offline_files: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Open,
    Waiting,
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailTask {
    pub status: TaskStatus,
    /// Seconds since the epoch. A due date is independent of a reply reminder.
    pub due: Option<i64>,
    /// Optional one-shot alarm. Cleared when delivered or completed.
    #[serde(default)]
    pub remind_at: Option<i64>,
    pub note: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpenseStatus {
    Pending,
    Submitted,
    Reimbursed,
    Ignored,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Expense {
    pub status: ExpenseStatus,
    /// Decimal amount in hundredths. No currency conversion or floating point.
    pub hundredths: Option<u64>,
    /// Three uppercase letters when an amount is entered.
    pub currency: String,
    pub number: String,
    pub note: String,
}

/// Updated as a pair with an expected previous value. Empty records are removed.
#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageRecord {
    pub task: Option<MailTask>,
    pub expense: Option<Expense>,
}

impl MessageRecord {
    /// A restore never replaces an existing task or expense, even if only
    /// a single field in it would change.
    pub fn with_additions(mut self, extra: &Self) -> Option<Self> {
        if (self.task.is_some() && extra.task.is_some())
            || (self.expense.is_some() && extra.expense.is_some())
        {
            return None;
        }
        self.task = self.task.or_else(|| extra.task.clone());
        self.expense = self.expense.or_else(|| extra.expense.clone());
        Some(self)
    }
}

/// A separate, opt-in transfer file. Never bundled into the settings backup.
pub const RECORD_ARCHIVE_LIMIT: u32 = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordArchive {
    pub data: Bytes,
    pub written: u32,
    pub skipped: u32,
}

/// Links are local to this preview. The engine resolves them again before
/// import so a concurrent move, sync or edit cannot change the reviewed set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordAddition {
    pub index: u32,
    pub message: MessageId,
    pub task: bool,
    pub expense: bool,
    pub reminder: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordImport {
    pub address: EmailAddress,
    pub account: Option<AccountId>,
    pub additions: Vec<RecordAddition>,
    /// Individual tasks or expenses already present locally.
    pub kept: u32,
    /// Unmatched or ambiguous messages.
    pub unmatched: u32,
    pub expired_reminders: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskFilter {
    Active,
    DueBy(i64),
    Waiting,
    Deferred,
    Starred,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpenseFilter {
    /// File names and subjects that look like receipts, plus recorded expenses.
    All,
    Unreviewed,
    Status(ExpenseStatus),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupFilter {
    Largest,
    AtLeast(u32),
    Before(i64),
    WithFiles,
    Subscriptions,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type", content = "data")]
pub enum OrganizerView {
    Subscriptions,
    /// Individual messages belonging to one subscription, never across accounts.
    Subscription {
        account: AccountId,
        sender: String,
        list: String,
    },
    Cleanup(CleanupFilter),
    Tasks(TaskFilter),
    Expenses(ExpenseFilter),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrganizerCursor {
    pub rank: i64,
    pub id: MessageId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrganizerQuery {
    pub view: OrganizerView,
    pub account: Option<AccountId>,
    /// Literal substring in the sender, subject, list, file name or local record.
    pub text: String,
    /// Message date, inclusive start and exclusive end, in Unix seconds.
    #[serde(default)]
    pub dated: Option<(i64, i64)>,
    pub after: Option<OrganizerCursor>,
    pub limit: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrganizerItem {
    /// For a subscription this is the latest message in that group.
    pub message: MessageSummary,
    pub record: MessageRecord,
    pub reminder: Option<ReplyReminder>,
    /// Last successful one-click POST for this list (or this individual
    /// message in the detail view). The list may still send more mail.
    #[serde(default)]
    pub unsubscribe_requested_at: Option<i64>,
    pub count: u32,
    pub unread: u32,
    pub bytes: u64,
    pub unknown_sizes: u32,
    /// A matching attachment name, when the local index found one.
    pub file: Option<String>,
}

#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrganizerPage {
    pub items: Vec<OrganizerItem>,
    pub next: Option<OrganizerCursor>,
    /// Across all pages. A subscription counts as one row.
    pub rows: u32,
    pub messages: u32,
    pub bytes: u64,
    pub unknown_sizes: u32,
}

/// Decoded attachment cache on this device, across accounts. Excludes raw
/// messages, staged drafts, files saved elsewhere and an open file's lease.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentCache {
    pub evictable: u64,
    pub pinned: u64,
}

/// Hints only. Classification never reads a file, fills an amount or sends data.
pub const RECEIPT_TERMS: &[&str] = &[
    "发票",
    "發票",
    "收据",
    "收據",
    "行程单",
    "电子票",
    "报销凭证",
    "付款凭证",
    "报销单",
    "增值税",
    "invoice",
    "receipt",
    "e-ticket",
    "payment confirmation",
    "tax document",
];
