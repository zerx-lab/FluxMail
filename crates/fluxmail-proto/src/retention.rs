use serde::{Deserialize, Serialize};

use crate::MailboxId;

/// What a [`RetentionPolicy`] does with the messages it finds old enough.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetentionAction {
    /// Move them to the account's archive: the folder the policy names, else
    /// its Archive folder, else its All Mail folder (Gmail).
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
///
/// Messages that are snoozed, set aside or pinned, and those with a
/// [`ReplyReminder`](crate::ReplyReminder) that has not fired, are left
/// alone. A local task, expense, retained attachment or calendar link also
/// protects a message across labels of the same account.
/// The days of a message that came back from a snooze count from its
/// return ([`MessageSummary::returned_at`](crate::MessageSummary::returned_at)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RetentionPolicy {
    /// The folder it keeps; one policy per folder.
    pub mailbox: MailboxId,
    /// A message counts once it is dated at least this many days ago, or, in
    /// Trash, reached it at least this many days ago
    /// ([`SearchCriteria::saved_before`](crate::SearchCriteria::saved_before)):
    /// 1 to 36500.
    pub older_than_days: u32,
    pub action: RetentionAction,
    /// The folder of the account that [`RetentionAction::Archive`] files in,
    /// when the person chose one ([`Mailbox::can_be_archive`]). `None`, and
    /// a folder that is gone or cannot serve any more, leave it to the
    /// server's own.
    ///
    /// [`Mailbox::can_be_archive`]: crate::Mailbox::can_be_archive
    #[serde(default)]
    pub archive: Option<MailboxId>,
    /// Leave unread messages alone.
    pub only_read: bool,
    /// Leave starred (flagged) messages alone.
    pub skip_flagged: bool,
}

impl RetentionPolicy {
    /// The most days a policy may wait: a hundred years.
    pub const MAX_DAYS: u32 = 36_500;
}
