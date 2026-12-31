use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{AccountId, ComposeId, Correspondent, IdentityId, NewAttachment};

id!(
    /// A message template's id, as the engine numbers it.
    TemplateId
);

/// The parts of a message a template keeps: a [`Draft`](crate::Draft)
/// without its account, compose window and threading, which come with the
/// request that makes a draft of it.
///
/// Subject and bodies may hold placeholders, written `{{name}}`: a request
/// fills each with a value (see [`TemplateRequest::values`]). Surrounding
/// blanks inside the braces are ignored, a name is letters, digits, `_`,
/// `-` and `.`, and a placeholder without a value stays as written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateDraft {
    /// The identity to send as, when the template is used for the identity's
    /// own account; any other account sends as its default identity (or the
    /// one the request names).
    pub identity: Option<IdentityId>,
    pub to: Vec<Correspondent>,
    pub cc: Vec<Correspondent>,
    pub bcc: Vec<Correspondent>,
    pub subject: String,
    /// The plain-text body.
    pub text: Option<String>,
    /// The HTML body. A value that fills a placeholder in it is escaped.
    pub html: Option<String>,
    /// Only [`AttachmentContent::Bytes`](crate::AttachmentContent::Bytes):
    /// a template is kept apart from the messages of any account.
    pub attachments: Vec<NewAttachment>,
}

impl TemplateDraft {
    /// The exact subject and bodies reviewed for a merge. Keep their contents
    /// out of the request. The sender, recipients and files are checked apart.
    pub fn merge_text_fingerprint(&self) -> crate::Bytes {
        let mut hash = Sha256::new().chain_update(b"fluxmail/merge-text/v1");
        for field in [
            Some(self.subject.as_str()),
            self.text.as_deref(),
            self.html.as_deref(),
        ] {
            match field {
                Some(value) => {
                    hash.update([1]);
                    hash.update(u64::try_from(value.len()).unwrap_or(u64::MAX).to_le_bytes());
                    hash.update(value.as_bytes());
                }
                None => hash.update([0]),
            }
        }
        crate::Bytes(hash.finalize().to_vec())
    }
}

/// A message template, kept on this device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Template {
    pub id: TemplateId,
    /// Unique regardless of case.
    pub name: String,
    pub draft: TemplateDraft,
}

/// A request for a draft made of a template
/// ([`Query::TemplateDraft`](crate::Query::TemplateDraft)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateRequest {
    pub template: TemplateId,
    /// A merge preview must be filled from its selected template version.
    /// Other uses of a template may request the current version by id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_template: Option<crate::Bytes>,
    /// The account the draft is for.
    pub account: AccountId,
    /// The compose window the draft is for.
    pub compose: ComposeId,
    /// The identity to send as; `None` takes the template's, else the
    /// account's default.
    #[serde(default)]
    pub identity: Option<IdentityId>,
    /// What each placeholder is replaced with, by name.
    #[serde(default)]
    pub values: BTreeMap<String, String>,
}

/// An inspected file for exactly one spreadsheet recipient. Only the display
/// name and snapshot travel to the engine. A cell can never name a local path.
#[derive(derive_more::Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeFile {
    #[debug(skip)]
    pub address: String,
    #[debug(skip)]
    pub name: String,
    pub data: crate::Bytes,
}

impl MergeFile {
    pub const MAX_BYTES: usize = 16 * 1024 * 1024;
    pub const MAX_BATCH_BYTES: usize = 64 * 1024 * 1024;

    /// Also reject a private file copied into the template under another
    /// name. Borrow the existing bytes so a large batch needs no extra copies.
    pub fn shared_contents(files: &[NewAttachment]) -> std::collections::HashSet<&[u8]> {
        files
            .iter()
            .filter_map(|file| match &file.content {
                crate::AttachmentContent::Bytes(data) => Some(data.0.as_slice()),
                _ => None,
            })
            .collect()
    }

    pub fn valid_name(name: &str) -> bool {
        !matches!(name, "" | "." | "..")
            && name.trim() == name
            && name.len() <= 255
            && !name.contains(['/', '\\', ':'])
            && !name.chars().any(|ch| {
                ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
    }

    pub fn into_attachment(self) -> NewAttachment {
        NewAttachment {
            name: self.name,
            content: crate::AttachmentContent::Bytes(self.data),
            content_id: None,
            mime_type: String::new(),
        }
    }
}

/// One message of a mail merge: who gets it and what fills its placeholders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeRow {
    /// The only recipient of the message.
    pub to: Correspondent,
    /// Either all rows bind a separate file or none do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personal_file: Option<MergeFile>,
    /// What each placeholder is replaced with, by name.
    #[serde(default)]
    pub values: BTreeMap<String, String>,
}

/// A template sent to many people, one message each
/// ([`Command::SendMerge`](crate::Command::SendMerge)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeRequest {
    pub template: TemplateId,
    /// [`TemplateDraft::merge_text_fingerprint`] as reviewed, retained on
    /// retries. Older merges without personal files may omit this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_template: Option<crate::Bytes>,
    /// The exact files approved for this submission. An older client that
    /// supplies none can only send a template without attachments.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checked_attachments: Vec<NewAttachment>,
    pub account: AccountId,
    /// The identity to send as; `None` takes the template's, else the
    /// account's default.
    #[serde(default)]
    pub identity: Option<IdentityId>,
    /// The sender the writer approved for every row of this merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sender: Option<String>,
    /// The mailbox the writer reviewed, including the delegated target
    /// even when the same account and From address can open another one.
    /// See [`Account::mailbox_fingerprint`](crate::Account::mailbox_fingerprint).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_mailbox: Option<String>,
    /// The compose id of the first row's message; the message of row `n`
    /// has this plus `n`, so each outbox entry can be told apart.
    pub compose: ComposeId,
    pub rows: Vec<MergeRow>,
}

impl MergeRequest {
    /// Length of the client's random identifier for a single queue attempt.
    pub const RECEIPT_BYTES: usize = 16;
}

/// One local merge submission. Its first outbox id identifies the batch even
/// after the entries leave the queue. Never contains files, bodies or paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeHistory {
    pub batch: crate::OutboxId,
    pub rows: Vec<MergeDelivery>,
    pub has_older: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeDelivery {
    pub id: crate::OutboxId,
    pub identity: IdentityId,
    pub sender: String,
    pub recipient: Correspondent,
    pub subject: String,
    pub queued_at: i64,
    pub status: MergeStatus,
    /// A DSN naming this message and recipient reported permanent failure.
    pub bounced: bool,
    /// An MDN was received. This does not imply that a person read the mail.
    pub receipt: bool,
    /// Set explicitly by the sender, never inferred from a receipt.
    pub confirmed_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeStatus {
    Waiting,
    Failed,
    /// The sending service accepted the submission, not proof of reading.
    Sent,
    Canceled,
    Unknown,
}
