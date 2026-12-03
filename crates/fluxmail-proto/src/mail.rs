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
    /// Messages the server judged important (JMAP `important`).
    Important,
    /// Messages the person starred, as a folder (JMAP `flagged`).
    Flagged,
    /// Messages snoozed until later (JMAP `snoozed`).
    Snoozed,
    /// Messages held to be sent later (JMAP `scheduled`).
    Scheduled,
    /// Notes to oneself (JMAP `memos`).
    Memos,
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
    /// The total size of its messages in bytes, as the server reports it
    /// (IMAP `STATUS ... SIZE`, RFC 8438). `None` for servers and protocols
    /// that cannot tell without reading every message.
    #[serde(default)]
    pub size: Option<u64>,
    /// Whether the person subscribes to it (IMAP `LSUB`, JMAP
    /// `isSubscribed`). Folders of protocols without subscriptions are.
    pub subscribed: bool,
    /// Whether it can hold messages; `false` for a folder that only holds
    /// other folders (IMAP `\Noselect`).
    pub selectable: bool,
    #[serde(default)]
    pub color: Option<MailboxColor>,
    /// Whether the folder belongs to another user and is shared with the
    /// account (IMAP's other-users and shared namespaces, RFC 2342).
    #[serde(default)]
    pub shared: bool,
    /// What the account may do in the folder, when the server reports it
    /// (IMAP `MYRIGHTS`, RFC 4314); `None` means no restriction is known.
    #[serde(default)]
    pub rights: Option<MailboxRights>,
}

/// Text and background colors of a server mailbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailboxColor {
    pub text: String,
    pub background: String,
}

/// What an account may do in a mailbox, as its server's access rights say
/// (RFC 4314 letters, folded to what FluxMail acts on).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MailboxRights {
    /// Open the folder and read its messages (`r`).
    pub read: bool,
    /// Change a message's flags and keywords (`s`, `w`).
    pub write: bool,
    /// Add messages to the folder: copy, move or append into it (`i`).
    pub insert: bool,
    /// Delete messages from the folder: move out, expunge (`t` and `e`).
    pub delete: bool,
    /// Change the folder itself: delete or rename it (`x`), administer its
    /// access (`a`).
    pub admin: bool,
}

impl MailboxRights {
    /// Every right.
    pub const ALL: Self = Self {
        read: true,
        write: true,
        insert: true,
        delete: true,
        admin: true,
    };

    /// The rights an RFC 4314 rights string grants. The obsolete `d` stands
    /// for `t` and `e`, the obsolete `c` for `x` and `k`.
    pub fn from_letters(letters: &str) -> Self {
        let has = |letter: char| letters.contains(letter);
        Self {
            read: has('r'),
            write: has('s') || has('w'),
            insert: has('i'),
            delete: has('d') || (has('t') && has('e')),
            admin: has('a') || has('x') || has('c'),
        }
    }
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
    /// Until when the message is [snoozed](crate::Command::Snooze): lists of
    /// its folder and of role scopes leave it out until then (seconds since
    /// the Unix epoch).
    pub snoozed_until: Option<i64>,
    /// Whether Outlook's Focused Inbox files it under Focused (`true`) or
    /// Other (`false`); `None` when the account has no such classification
    /// or the server did not say. Only Microsoft Graph accounts have one.
    /// Absent from summaries older versions wrote, which read as `None`.
    #[serde(default)]
    pub focused: Option<bool>,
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
    /// What the message reports, when it is a delivery status or a read
    /// receipt. Boxed: most messages report nothing, and the body is sent
    /// by value in every [`Response`](crate::Response).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<Box<Report>>,
    /// The calendar event the message invites to, answers, changes or
    /// withdraws (iMIP, RFC 6047), with what this account knows of it. Boxed
    /// for the reason `report` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invitation: Option<Box<crate::Invitation>>,
    /// The headers the sender protected inside the signed or encrypted
    /// content (RFC 9788); they stand in for the outer ones. Boxed for the
    /// same reason as `report`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected_headers: Option<Box<ProtectedHeaders>>,
}

/// The headers a message carries inside its cryptographic payload (RFC 9788
/// "Header Protection for Cryptographically Protected Email"): what the
/// sender signed or encrypted, as opposed to what any relay could change or
/// read. Only headers the payload has are set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtectedHeaders {
    /// The payload's `Content-Type` said `hp="cipher"`: the headers were
    /// encrypted, and the outer `Subject` hides the real one.
    pub encrypted: bool,
    pub subject: Option<String>,
    /// Shown only when its address is the outer `From`'s: a sender cannot
    /// speak in another's name through the payload.
    pub from: Option<Correspondent>,
    /// The payload has a `From` whose address is not the outer one's. Then
    /// `from` is empty, and a message that is only signed keeps no inner
    /// header at all (RFC 9788 section 4.4).
    #[serde(default)]
    pub from_mismatch: bool,
    pub to: Vec<Correspondent>,
    pub cc: Vec<Correspondent>,
    pub reply_to: Vec<Correspondent>,
    /// Seconds since the Unix epoch, UTC.
    pub date: Option<i64>,
    /// Without angle brackets.
    pub message_id: Option<String>,
    pub in_reply_to: Vec<String>,
    pub references: Vec<String>,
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
    /// What decided the status, for the person to read: why a certificate is
    /// not trusted, what was revoked, the algorithm that is unsupported; for
    /// a `Valid` signature, what a revocation check could not reach.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignatureStatus {
    /// It verifies, with a key or certificate this engine trusts for the
    /// sender's address: an OpenPGP key the person imported, generated or
    /// verified (not one the engine learned by itself: that is
    /// [`SignatureStatus::Unverified`]), or for S/MIME a certificate that
    /// chains to a trusted authority or that the person trusted for the
    /// address.
    Valid,
    /// It verifies, but the key or certificate does not belong to the
    /// sender's address, may not sign mail, or is untrusted (for S/MIME: no
    /// trusted authority issued it and the person did not trust it).
    Untrusted,
    /// It does not verify: the message was changed.
    Invalid,
    /// No key or certificate here can check it.
    UnknownKey,
    /// It uses an algorithm this build cannot check; the signature's note
    /// names it.
    Unsupported,
    /// It verifies, but the signer's certificate (or one that vouches for
    /// it) was revoked by its issuer; the signature's note says which.
    Revoked,
    /// It verifies with a key held for the sender's address that the engine
    /// learned by itself (Autocrypt, WKD, a keyserver) and the person has
    /// not [verified](crate::Command::SetKeyVerified): the message was not
    /// changed, but nothing vouches that the key is the sender's.
    Unverified,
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

/// How [`Command::Unsubscribe`](crate::Command::Unsubscribe) would leave a
/// message's mailing list now, as
/// [`Query::UnsubscribeMethod`](crate::Query::UnsubscribeMethod) answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum UnsubscribeMethod {
    /// The list accepts a one-click request (RFC 8058) and the message's DKIM
    /// signature covers it: the command completes it without a browser.
    OneClick,
    /// The command mails the list's address. `address` is the first
    /// recipient of the `mailto:` link, decoded; `subject`, `body` and `cc`
    /// are its parameters (RFC 6068), decoded: the command's mail carries
    /// them, and no other header field of the link.
    Mailto {
        address: String,
        subject: Option<String>,
        body: Option<String>,
        /// The addresses of its `cc` parameters, which get a copy.
        #[serde(default)]
        cc: Vec<String>,
    },
    /// The list offers a page only: the client opens `url` (`https`, else
    /// `http`) in a browser; the command refuses.
    Web { url: String },
    /// The message carries no way to leave its list.
    None,
}

/// A file format messages are exported to and imported from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageFormat {
    /// Many messages, each after a `From ` line, with `From ` lines inside
    /// them quoted by a `>` (mboxrd). Importing also reads mboxo files.
    Mbox,
    /// One message: its RFC 5322 source as is.
    Eml,
}

/// What a report message says (`multipart/report`, RFC 6522): a delivery
/// status notification, the bounce or delay notice of a mail server (RFC
/// 3464), or a message disposition notification, a read receipt (RFC 8098).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub kind: ReportKind,
    /// Who made the report: the `Reporting-MTA` host of a delivery status
    /// (its `dns;` type removed), the `Reporting-UA` of a receipt as sent.
    pub reporter: Option<String>,
    /// The `Message-ID`, without angle brackets, of the message the report
    /// is about: the `Original-Message-ID` of a receipt, the id in the
    /// original message or headers a delivery status returns.
    pub original_message_id: Option<String>,
    /// What happened to each address, in the order the report lists them.
    pub recipients: Vec<ReportRecipient>,
    /// The `Original-Envelope-ID` the report quotes: the `ENVID` the
    /// sender's submission gave the message (RFC 3461), to match the report
    /// to it.
    #[serde(default)]
    pub original_envelope_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportKind {
    /// A bounce, delay or delivery notice from a mail server.
    Delivery,
    /// A read receipt (or the notice that the message was deleted unread).
    Receipt,
}

/// What a [`Report`] says of one address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportRecipient {
    /// The `Final-Recipient`, without its address type (`rfc822;`).
    pub address: String,
    /// The `Original-Recipient` the sender addressed, without its type.
    pub original_recipient: Option<String>,
    /// A delivery status's `Action`; `None` for a receipt, and for an action
    /// this version does not know.
    pub action: Option<DeliveryAction>,
    /// A delivery status's `Status`: the enhanced status code (`5.1.1`, RFC
    /// 3463) without the comment that may follow it.
    pub status: Option<String>,
    /// The `Diagnostic-Code` the server gave, on one line (`smtp; 550 5.1.1
    /// <ada@example.org>: Recipient address rejected`).
    pub diagnostic: Option<String>,
    /// The `Remote-MTA` that gave the diagnostic, without its `dns;` type.
    pub remote_server: Option<String>,
    /// For a delayed message, when the reporter gives up (`Will-Retry-Until`),
    /// in seconds since the Unix epoch, UTC.
    pub retry_until: Option<i64>,
    /// A receipt's `Disposition`: what became of the message.
    pub disposition: Option<ReceiptDisposition>,
}

/// A delivery status's `Action` (RFC 3464 section 2.3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryAction {
    /// The message could not be delivered and will not be retried.
    Failed,
    /// Delivery is delayed; the server keeps trying.
    Delayed,
    /// The message reached the mailbox.
    Delivered,
    /// The message was passed to a system that sends no status reports.
    Relayed,
    /// The message went on to the members of a list or alias.
    Expanded,
}

/// A receipt's `Disposition` field (RFC 8098 section 3.2.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptDisposition {
    pub kind: ReceiptKind,
    /// The receipt went out without its recipient's decision
    /// (`MDN-sent-automatically`): it says the message arrived, not that
    /// anyone read it.
    pub automatic: bool,
    /// The recipient's client acted on its own, with nobody deciding to
    /// (`automatic-action`, as when a rule filed or forwarded the message);
    /// `false` is `manual-action`, the person did it.
    #[serde(default)]
    pub automatic_action: bool,
    /// The disposition modifiers (`error`, `warning`), as sent.
    pub modifiers: Vec<String>,
}

/// What became of the message a receipt is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptKind {
    Displayed,
    Dispatched,
    Processed,
    Deleted,
    Denied,
    Failed,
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

    #[test]
    fn rights_letters_fold_into_what_the_client_acts_on() {
        assert_eq!(
            MailboxRights::from_letters("lrswipkxtea"),
            MailboxRights::ALL
        );
        assert_eq!(
            MailboxRights::from_letters("lr"),
            MailboxRights {
                read: true,
                ..MailboxRights::default()
            }
        );
        // Deleting needs both `t` and `e`; the obsolete `d` stands for them,
        // `c` for `x`, and `w` is a flag right like `s`.
        assert!(!MailboxRights::from_letters("lrt").delete);
        assert!(MailboxRights::from_letters("lrte").delete);
        assert!(MailboxRights::from_letters("lrd").delete);
        assert!(MailboxRights::from_letters("lrc").admin);
        assert!(MailboxRights::from_letters("lrw").write);
        assert_eq!(MailboxRights::from_letters(""), MailboxRights::default());
    }
}
