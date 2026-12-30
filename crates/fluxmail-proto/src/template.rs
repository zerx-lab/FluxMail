use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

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

/// One message of a mail merge: who gets it and what fills its placeholders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeRow {
    /// The only recipient of the message.
    pub to: Correspondent,
    /// What each placeholder is replaced with, by name.
    #[serde(default)]
    pub values: BTreeMap<String, String>,
}

/// A template sent to many people, one message each
/// ([`Command::SendMerge`](crate::Command::SendMerge)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeRequest {
    pub template: TemplateId,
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
