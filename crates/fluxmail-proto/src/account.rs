use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{EmailAddress, ServerSettings};

/// An account's identity, assigned by the engine that stores it. Opaque to
/// clients: compare and send it back, never derive meaning from its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AccountId(i64);

impl AccountId {
    pub const fn new(raw: i64) -> Self {
        Self(raw)
    }

    pub const fn get(self) -> i64 {
        self.0
    }
}

impl fmt::Display for AccountId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A mail account as the engine stores it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: AccountId,
    /// The sender name shown to recipients; may be empty.
    pub display_name: String,
    pub address: EmailAddress,
    /// Where the account's mail lives; `None` until it is configured with
    /// [`Command::ConfigureAccount`](crate::Command::ConfigureAccount).
    pub settings: Option<ServerSettings>,
    /// Optional per-account sync interval override, in seconds; `None` uses
    /// the engine default.
    #[serde(default)]
    pub sync_interval_secs: Option<u32>,
}

impl Account {
    /// The shortest custom per-account sync interval the engine accepts.
    pub const MIN_SYNC_INTERVAL_SECS: u32 = 15;
    /// The longest custom per-account sync interval the engine accepts.
    pub const MAX_SYNC_INTERVAL_SECS: u32 = 86_400;

    /// What the UI calls the account: its display name, else its address.
    pub fn label(&self) -> &str {
        if self.display_name.is_empty() {
            self.address.as_str()
        } else {
            &self.display_name
        }
    }
}

/// An account to add, without servers yet. The engine trims `display_name`
/// and enforces its limits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewAccount {
    pub display_name: String,
    pub address: EmailAddress,
}

/// What removing an account takes away. No addresses, notes, credentials,
/// message data or contact cards are needed to review the consequences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRemovalImpact {
    pub account: AccountId,
    pub local: AccountRemovalData,
    /// Unsent messages and drafts held only by this device.
    pub unsent: u64,
    /// A server holds the send. Removing the account does not cancel it.
    pub server_held: u64,
    /// Local copies explicitly kept for editing after confirmed cancellation.
    #[serde(default)]
    pub returned: u64,
    /// Submissions or draft saves whose outcome has not been confirmed.
    pub unconfirmed: u64,
    /// At least one recipient got the message. Filing or other deliveries
    /// are still unfinished.
    pub unfinished: u64,
    /// Queued server actions, including moves from here to another account.
    pub operations: u64,
    pub private_keys: u64,
    pub signing_keys: u64,
    pub local_rules: bool,
    /// Opaque check for replaced messages, outgoing mail, keys and rules,
    /// in addition to comparing the displayed counts on confirmation.
    pub version: crate::Bytes,
}

/// Counts of account-scoped data, including work parked for other JMAP
/// mailboxes. One message may have several kinds of local data.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRemovalData {
    /// Folders with no remote counterpart, even after a protocol change.
    pub folders: u64,
    pub folder_messages: u64,
    /// Downloaded POP3 inbox originals. No assumption about server retention.
    pub pop3_originals: u64,
    /// Local copies awaiting confirmation of a move, copy or upload.
    pub pending_messages: u64,
    /// Settled messages with flags or keywords still pending.
    pub edited_messages: u64,
    /// Counts include distinct versions retained for review.
    pub tasks: u64,
    pub expenses: u64,
    pub offline_files: u64,
    /// Snoozes and reply reminders.
    pub reminders: u64,
    /// Tags, marks, returned snoozes or unsubscribe history on this device.
    pub has_annotations: bool,
    /// Visible account-linked contact and group cards. Device-only cards stay.
    pub contacts: u64,
    /// Includes pending removals, which are no longer visible.
    pub contact_changes: u64,
    pub invitation_calendars: u64,
    /// Stored invitations, counting each recurring series once.
    pub invitations: u64,
}

/// A mail account of a JMAP server's session resource (RFC 8620 §2): the
/// signed-in person's own, or one another person shares with them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JmapAccount {
    /// The server's id for it, which a JMAP account's settings name to open
    /// exactly this account.
    pub id: String,
    /// What the server calls it.
    pub name: String,
    /// The account is the person's own, not one shared with them.
    pub is_personal: bool,
    /// The person may read it but not change it.
    pub is_read_only: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_falls_back_to_the_address() {
        let address = EmailAddress::parse("ada@example.com").unwrap();
        let mut account = Account {
            id: AccountId::new(1),
            display_name: String::new(),
            address,
            settings: None,
            sync_interval_secs: None,
        };
        assert_eq!(account.label(), "ada@example.com");
        account.display_name = "Ada".to_owned();
        assert_eq!(account.label(), "Ada");
    }
}
