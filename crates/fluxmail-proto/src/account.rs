use std::fmt;

use serde::{Deserialize, Serialize};

use sha2::{Digest, Sha256};

use crate::{EmailAddress, Endpoint, ServerSettings};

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

    fn fingerprint_server(add: &mut impl FnMut(&str), incoming: &Endpoint, username: &str) {
        add(&incoming.host.to_ascii_lowercase());
        add(&incoming.port.to_string());
        add(match incoming.security {
            crate::Security::Tls => "tls",
            crate::Security::StartTls => "starttls",
            crate::Security::Plain => "plain",
        });
        add(username);
    }

    /// Which mailbox this account opens, including a delegated target. Pair
    /// with the account id. This is a consistency check, never authorization.
    /// It excludes display names, tokens, passwords and other login secrets.
    /// The length-prefixed format also identifies existing device preferences.
    pub fn mailbox_fingerprint(&self) -> String {
        // An application data restore can reuse a numeric id. A delegated
        // mailbox can also change under the same sign-in. No credentials or
        // extra plain-text account addresses in the preference file.
        let mut hash = Sha256::new();
        let mut add = |part: &str| {
            // A web client and a native host must agree on length width.
            hash.update(u64::try_from(part.len()).unwrap_or(u64::MAX).to_le_bytes());
            hash.update(part.as_bytes());
        };
        add(self.address.as_str());
        match &self.settings {
            Some(ServerSettings::Jmap(s)) => {
                add("jmap");
                add(&s.session_url);
                add(&s.username);
                add(s.account_id.as_deref().unwrap_or_default());
            }
            Some(ServerSettings::Graph(s)) => {
                add("graph");
                if let Some(address) = &s.mailbox {
                    add(address.as_str());
                }
            }
            Some(ServerSettings::Imap(s)) => {
                add("imap");
                Self::fingerprint_server(&mut add, &s.incoming, &s.username);
            }
            Some(ServerSettings::Pop3(s)) => {
                add("pop3");
                Self::fingerprint_server(&mut add, &s.incoming, &s.username);
            }
            Some(ServerSettings::Gmail(_)) => add("gmail"),
            None => {}
        }
        format!("{:x}", hash.finalize())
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
    fn mailbox_fingerprint_is_stable_across_clients_but_distinguishes_delegates() {
        let mut target = crate::JmapSettings {
            session_url: "https://mail.example.org/session".into(),
            username: "ada".into(),
            auth: crate::Auth::Password,
            account_id: Some("operations".into()),
        };
        let mut account = Account {
            id: AccountId::new(47),
            display_name: String::new(),
            address: EmailAddress::parse("ada@example.com").unwrap(),
            settings: Some(ServerSettings::Jmap(target.clone())),
            sync_interval_secs: None,
        };
        let key = account.mailbox_fingerprint();
        assert_eq!(
            key,
            "abe31a8f2678b41c417aad70525466a4baec18457171a6453e9d642911d77806"
        );
        account.display_name = "Ada".into();
        account.sync_interval_secs = Some(90);
        target.auth = crate::Auth::Token;
        account.settings = Some(ServerSettings::Jmap(target.clone()));
        assert_eq!(account.mailbox_fingerprint(), key);
        target.account_id = Some("orders".into());
        account.settings = Some(ServerSettings::Jmap(target));
        assert_ne!(account.mailbox_fingerprint(), key);
        account.settings = Some(ServerSettings::Graph(crate::GraphSettings::default()));
        let own = account.mailbox_fingerprint();
        account.settings = Some(ServerSettings::Graph(crate::GraphSettings {
            mailbox: Some(EmailAddress::parse("help@example.org").unwrap()),
        }));
        assert_ne!(account.mailbox_fingerprint(), own);
    }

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
