use serde::{Deserialize, Serialize};

use crate::MailboxId;

/// What a [`RetentionPolicy`] does with the messages it finds old enough.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetentionAction {
    /// Move them to the account's archive: its Archive folder, else its
    /// All Mail folder (Gmail).
    Archive,
    /// Move them to the account's Trash.
    Trash,
    /// Delete them for good, here and on the server.
    Delete,
}

/// A rule that keeps a folder tidy: messages dated more than a number of
/// days ago are archived, trashed or deleted. The engine applies it on this
/// device from time to time, as the person's own move and delete commands
/// would, so the server hears of it like of any other change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RetentionPolicy {
    /// The folder it keeps; one policy per folder.
    pub mailbox: MailboxId,
    /// A message counts once it is dated at least this many days ago: 1 to
    /// 36500.
    pub older_than_days: u32,
    pub action: RetentionAction,
    /// Leave unread messages alone.
    pub only_read: bool,
    /// Leave starred (flagged) messages alone.
    pub skip_flagged: bool,
}

impl RetentionPolicy {
    /// The most days a policy may wait: a hundred years.
    pub const MAX_DAYS: u32 = 36_500;
}
