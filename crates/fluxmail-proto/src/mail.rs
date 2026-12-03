use serde::{Deserialize, Serialize};

use crate::{AccountId, Bytes};

id! {
    /// A mailbox's identity, assigned by the engine. Opaque to clients.
    MailboxId
}

id! {
    /// A message's identity, assigned by the engine. Opaque to clients; a
    /// message the server renumbers (a new UIDVALIDITY) gets a new id.
    MessageId
}

id! {
    /// A conversation's identity, assigned by the engine. Messages that
    /// answer each other share one, across the account's folders.
    ThreadId
}

/// What a mailbox is for. The engine takes it from the server's special-use
/// attributes (IMAP), roles (JMAP) or well-known folders (Graph), else from
/// well-known names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailboxRole {
    Inbox,
    Drafts,
    Sent,
    Archive,
    Junk,
    Trash,
    /// Every message of the account (Gmail's "All Mail", `\All`).
    All,
    /// A folder of the person's own.
    Other,
}

/// A folder on an account's server, or on this device for a POP3 account.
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
    /// Whether the person subscribes to it (IMAP `LSUB`, JMAP
    /// `isSubscribed`). Folders of protocols without subscriptions are.
    pub subscribed: bool,
    /// Whether it can hold messages; `false` for a folder that only holds
    /// other folders (IMAP `\Noselect`).
    pub selectable: bool,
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

/// The system flags FluxMail shows and changes. Every other flag or keyword
/// is in [`MessageSummary::keywords`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MessageFlags {
    pub seen: bool,
    pub flagged: bool,
    pub answered: bool,
    pub draft: bool,
    /// `$Forwarded` (RFC 5550).
    pub forwarded: bool,
}

/// A message as a list shows it. Its body is read with
/// [`Query::MessageBody`](crate::Query::MessageBody).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSummary {
    pub id: MessageId,
    pub account: AccountId,
    pub mailbox: MailboxId,
    /// The conversation it belongs to.
    pub thread: ThreadId,
    /// Decoded; empty when the message has none.
    pub subject: String,
    pub from: Option<Correspondent>,
    pub to: Vec<Correspondent>,
    pub cc: Vec<Correspondent>,
    /// Seconds since the Unix epoch, UTC: the `Date` header, else the time
    /// the server received the message.
    pub date: i64,
    pub flags: MessageFlags,
    /// The message's other keywords as the server names them (`$Junk`,
    /// `$label1`, Graph categories), sorted, without duplicates.
    pub keywords: Vec<String>,
    /// The message's size on the server, in bytes.
    pub size: u32,
    /// Whether it carries attachments, as far as its structure tells.
    pub has_attachments: bool,
    /// The start of the body's text, once the body has been fetched.
    pub preview: Option<String>,
}

/// One part of a message's MIME tree, named the way its protocol fetches it:
/// an IMAP section (`"1.2"`), a JMAP blob id or a Graph attachment id.
/// Opaque to clients: take it from an [`Attachment`] and send it back.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PartId(pub String);

/// A message's content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageBody {
    pub id: MessageId,
    pub cc: Vec<Correspondent>,
    /// Recipients the message was copied to blindly; only messages this
    /// account sent or drafted show them.
    pub bcc: Vec<Correspondent>,
    pub reply_to: Vec<Correspondent>,
    /// The plain-text body; derived from the HTML when the message has only
    /// that.
    pub text: Option<String>,
    /// The HTML body as sent: untrusted, to be sanitized before display.
    /// Inline images it references by `cid:` are among `attachments`.
    pub html: Option<String>,
    pub attachments: Vec<Attachment>,
    /// The message was encrypted or signed, and how that went.
    pub security: Option<MessageSecurity>,
    /// Who asks for a read receipt (`Disposition-Notification-To`, RFC
    /// 8098), when the message asks and none was sent yet.
    pub receipt_to: Option<Correspondent>,
    /// How to leave the mailing list the message came from.
    pub unsubscribe: Option<Unsubscribe>,
}

/// A file attached to a message, or an inline part of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// What [`Query::Attachment`](crate::Query::Attachment) downloads.
    pub part: PartId,
    pub name: Option<String>,
    /// `type/subtype`, lowercase.
    pub mime_type: String,
    /// Decoded size in bytes; an estimate before the part is downloaded.
    pub size: u64,
    /// The `Content-ID`, without angle brackets: what `cid:` URLs in the
    /// HTML body name.
    pub content_id: Option<String>,
    /// Shown within the body rather than as a file (`Content-Disposition:
    /// inline` with a content id).
    pub inline: bool,
}

/// How a received message was protected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSecurity {
    pub scheme: CryptoScheme,
    /// It arrived encrypted.
    pub encrypted: bool,
    /// It arrived encrypted and could be decrypted: the body shown is the
    /// decrypted one. `false` with `encrypted` means no key here opens it.
    pub decrypted: bool,
    /// Its signature, when it carries one.
    pub signature: Option<Signature>,
}

/// A message's signature and what checking it found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    pub status: SignatureStatus,
    /// Who signed, as the key or certificate names them.
    pub signer: Option<String>,
    /// The signing key's fingerprint (OpenPGP) or certificate's SHA-256
    /// fingerprint (S/MIME), uppercase hex.
    pub fingerprint: Option<String>,
    /// What decided a status other than `Valid`, for the person to read: the
    /// algorithm that is unsupported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignatureStatus {
    /// It verifies, with a key or certificate this engine trusts for the
    /// sender's address.
    Valid,
    /// It verifies, but the key or certificate does not belong to the
    /// sender's address, may not sign mail, or is untrusted.
    Untrusted,
    /// It does not verify: the message was changed.
    Invalid,
    /// No key or certificate here can check it.
    UnknownKey,
    /// It uses an algorithm this build cannot check; the signature's note
    /// names it.
    Unsupported,
}

/// An end-to-end encryption standard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CryptoScheme {
    /// OpenPGP (RFC 9580) in PGP/MIME (RFC 3156), with Autocrypt.
    OpenPgp,
    /// S/MIME 4.0 (RFC 8551).
    Smime,
}

/// How to leave a mailing list (`List-Unsubscribe`, RFC 2369 and 8058).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unsubscribe {
    /// The list accepts a one-click unsubscribe (RFC 8058):
    /// [`Command::Unsubscribe`](crate::Command::Unsubscribe) completes it
    /// without a browser.
    pub one_click: bool,
    /// An `https` page to open, when one-click is not offered.
    pub url: Option<String>,
    /// An address to mail; the command sends that mail itself.
    pub mailto: Option<String>,
}

/// Which messages a [`Query::Messages`](crate::Query::Messages) or
/// [`Query::Threads`](crate::Query::Threads) lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum MessageScope {
    /// One folder.
    Mailbox(MailboxId),
    /// Every account's folders of this role together (all inboxes).
    Role(MailboxRole),
}

/// A change to the flags and keywords of a set of messages. `None` leaves a
/// flag as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FlagChange {
    pub seen: Option<bool>,
    pub flagged: Option<bool>,
    pub answered: Option<bool>,
    pub forwarded: Option<bool>,
    /// Keywords to add, as the server names them.
    pub add_keywords: Vec<String>,
    /// Keywords to remove.
    pub remove_keywords: Vec<String>,
}

impl FlagChange {
    /// `flags` with this change applied.
    pub fn apply(&self, flags: MessageFlags) -> MessageFlags {
        MessageFlags {
            seen: self.seen.unwrap_or(flags.seen),
            flagged: self.flagged.unwrap_or(flags.flagged),
            answered: self.answered.unwrap_or(flags.answered),
            forwarded: self.forwarded.unwrap_or(flags.forwarded),
            ..flags
        }
    }

    /// Applies the change and sorts the result. `$Junk` and `$NotJunk`
    /// match in any ASCII case. Other names match exactly.
    pub fn apply_keywords(&self, keywords: &[String]) -> Vec<String> {
        self.apply_keywords_with(keywords, |left, right| {
            left == right
                || ((left.eq_ignore_ascii_case("$Junk") || left.eq_ignore_ascii_case("$NotJunk"))
                    && left.eq_ignore_ascii_case(right))
        })
    }

    /// Applies the change using the server's keyword equality. Removal wins
    /// over addition. Equivalent names keep the first spelling already held,
    /// or the first one added. The result is sorted by spelling.
    pub fn apply_keywords_with(
        &self,
        keywords: &[String],
        matches: impl Fn(&str, &str) -> bool,
    ) -> Vec<String> {
        let mut changed: Vec<String> = Vec::new();
        for keyword in keywords.iter().chain(&self.add_keywords) {
            if !self
                .remove_keywords
                .iter()
                .any(|name| matches(name, keyword))
                && !changed.iter().any(|name| matches(name, keyword))
            {
                changed.push(keyword.clone());
            }
        }
        changed.sort_unstable();
        changed
    }

    /// Whether the change changes nothing.
    pub fn is_empty(&self) -> bool {
        self.seen.is_none()
            && self.flagged.is_none()
            && self.answered.is_none()
            && self.forwarded.is_none()
            && self.add_keywords.is_empty()
            && self.remove_keywords.is_empty()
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
    /// While `state` is [`SyncState::Failed`] and the engine retries on its
    /// own: when the next attempt is due, in seconds since the Unix epoch.
    /// Consecutive failures push it further out. `None` in every other state,
    /// and when the failure waits for new credentials or for a request.
    pub retry_at: Option<i64>,
}

/// A message's raw RFC 5322 source, as [`Query::MessageSource`](crate::Query::MessageSource)
/// returns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSource {
    pub id: MessageId,
    pub raw: Bytes,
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
            forwarded: false,
        };
        let read = FlagChange {
            seen: Some(true),
            ..FlagChange::default()
        };
        assert_eq!(
            read.apply(flags),
            MessageFlags {
                seen: true,
                ..flags
            }
        );
        assert_eq!(FlagChange::default().apply(flags), flags);
        assert!(FlagChange::default().is_empty());
        assert!(!read.is_empty());
    }

    #[test]
    fn keyword_changes_fold_junk_aliases_and_keep_opaque_spellings() {
        let change = FlagChange {
            add_keywords: ["$JUNK", "$label2", "$LABEL2", "work", "$notjunk"]
                .map(str::to_owned)
                .into(),
            remove_keywords: ["$NotJunk", "$LABEL2"].map(str::to_owned).into(),
            ..FlagChange::default()
        };
        let keywords = ["$junk", "$Junk", "$NOTJUNK", "Work"].map(str::to_owned);
        assert_eq!(
            change.apply_keywords(&keywords),
            ["$junk", "$label2", "Work", "work"]
        );
        let remove = FlagChange {
            remove_keywords: vec!["$Junk".to_owned()],
            ..FlagChange::default()
        };
        assert!(remove.apply_keywords(&["$junk".to_owned()]).is_empty());
    }
}
