use std::fmt;

use serde::{Deserialize, Serialize};

use crate::AccountId;

macro_rules! id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(i64);

        impl $name {
            pub const fn new(raw: i64) -> Self {
                Self(raw)
            }

            pub const fn get(self) -> i64 {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

id! {
    /// A mailbox's identity, assigned by the engine. Opaque to clients.
    MailboxId
}

id! {
    /// A message's identity, assigned by the engine. Opaque to clients; a
    /// message the server renumbers (a new UIDVALIDITY) gets a new id.
    MessageId
}

/// What a mailbox is for. The engine takes it from the server's special-use
/// attributes, else from well-known names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailboxRole {
    Inbox,
    Drafts,
    Sent,
    Archive,
    Junk,
    Trash,
    /// A folder of the person's own.
    Other,
}

/// A folder on an account's server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mailbox {
    pub id: MailboxId,
    pub account: AccountId,
    /// The folder's name and those of its parents, outermost first, decoded
    /// for display (`["Work", "Invoices"]`). Never empty.
    pub path: Vec<String>,
    pub role: MailboxRole,
    /// Messages in the folder on the server, at the last sync.
    pub total: u32,
    /// Unread messages in the folder: the server's count at the last sync,
    /// moved by the reads marked here since.
    pub unread: u32,
}

impl Mailbox {
    /// The folder's own name: the last element of its path.
    pub fn name(&self) -> &str {
        self.path.last().map_or("", String::as_str)
    }
}

/// A sender or recipient as the message names them. The address is kept as
/// written: mail in the wild carries addresses no account form would accept.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Correspondent {
    pub name: Option<String>,
    pub address: String,
}

/// The flags FluxMail shows and changes. Other IMAP flags are left alone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MessageFlags {
    pub seen: bool,
    pub flagged: bool,
    pub answered: bool,
    pub draft: bool,
}

/// A message as a list shows it. Its body is read with
/// [`Query::MessageBody`](crate::Query::MessageBody).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSummary {
    pub id: MessageId,
    pub account: AccountId,
    pub mailbox: MailboxId,
    /// Decoded; empty when the message has none.
    pub subject: String,
    pub from: Option<Correspondent>,
    pub to: Vec<Correspondent>,
    /// Seconds since the Unix epoch, UTC: the `Date` header, else the time
    /// the server received the message.
    pub date: i64,
    pub flags: MessageFlags,
    /// The message's size on the server, in bytes.
    pub size: u32,
    /// The start of the body's text, once the body has been fetched.
    pub preview: Option<String>,
}

/// A message's content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageBody {
    pub id: MessageId,
    pub cc: Vec<Correspondent>,
    pub reply_to: Vec<Correspondent>,
    /// The plain-text body; derived from the HTML when the message has only
    /// that.
    pub text: Option<String>,
    /// The HTML body as sent: untrusted, to be sanitized before display.
    pub html: Option<String>,
    pub attachments: Vec<Attachment>,
}

/// A file attached to a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub name: Option<String>,
    /// `type/subtype`, lowercase.
    pub mime_type: String,
    /// Decoded size in bytes.
    pub size: u64,
}

/// Which messages a [`Query::Messages`](crate::Query::Messages) lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum MessageScope {
    /// One folder.
    Mailbox(MailboxId),
    /// Every account's folders of this role together (all inboxes).
    Role(MailboxRole),
}

/// A change to the flags of a set of messages. `None` leaves a flag as it is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FlagChange {
    pub seen: Option<bool>,
    pub flagged: Option<bool>,
}

impl FlagChange {
    /// `flags` with this change applied.
    pub fn apply(self, flags: MessageFlags) -> MessageFlags {
        MessageFlags {
            seen: self.seen.unwrap_or(flags.seen),
            flagged: self.flagged.unwrap_or(flags.flagged),
            ..flags
        }
    }
}

/// Where an account's synchronization stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum SyncState {
    /// No server settings yet: nothing to sync.
    NotConfigured,
    /// Talking to the server now.
    Syncing,
    /// The last sync finished; the next follows on schedule or on request.
    Idle,
    /// The last sync failed; the engine retries on schedule or on request.
    /// [`FailureKind::Unauthenticated`](crate::FailureKind::Unauthenticated)
    /// waits for new credentials instead.
    Failed(crate::Failure),
}

/// An account's [`SyncState`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSync {
    pub account: AccountId,
    pub state: SyncState,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flag_change_touches_only_what_it_names() {
        let flags = MessageFlags {
            seen: false,
            flagged: true,
            answered: true,
            draft: false,
        };
        let read = FlagChange {
            seen: Some(true),
            flagged: None,
        };
        assert_eq!(
            read.apply(flags),
            MessageFlags {
                seen: true,
                ..flags
            }
        );
        assert_eq!(FlagChange::default().apply(flags), flags);
    }
}
