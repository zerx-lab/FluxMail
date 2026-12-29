//! Emails and mailboxes as JMAP spells them, and their translation to the
//! engine's values.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};

use fluxmail_engine::{RemoteEdit, RemoteFolder, RemoteItem, ServerIdentity, parse};
use fluxmail_proto::{
    Attachment, AttachmentLocation, Correspondent, EmailAddress, MailboxRights, MailboxRole,
    MessageBody, MessageFlags, MessageId, PartId,
};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::api::{nullable, pointer_escape};

/// What `Email/get` fetches for a listing: everything a [`RemoteItem`]
/// holds, and the blob a later download needs.
pub(crate) const LIST_PROPERTIES: [&str; 20] = [
    "id",
    "blobId",
    "threadId",
    "mailboxIds",
    "keywords",
    "messageId",
    "inReplyTo",
    "references",
    "subject",
    "from",
    "to",
    "cc",
    "receivedAt",
    "sentAt",
    "size",
    "hasAttachment",
    "preview",
    "header:List-Id",
    "header:List-Unsubscribe",
    "header:List-Unsubscribe-Post",
];

/// What `Email/get` fetches for a structured body without downloading
/// attachments.
pub(crate) const BODY_PROPERTIES: [&str; 19] = [
    "bodyStructure",
    "textBody",
    "htmlBody",
    "attachments",
    "bodyValues",
    "cc",
    "bcc",
    "replyTo",
    "header:Disposition-Notification-To:asAddresses",
    "header:List-Id",
    "header:List-Post",
    "header:List-Archive",
    "header:List-Unsubscribe",
    "header:List-Unsubscribe-Post",
    "header:Importance",
    "header:X-Priority",
    "header:Priority",
    "header:X-MSMail-Priority",
    "header:Sensitivity",
];

/// What `Mailbox/get` fetches.
pub(crate) const MAILBOX_PROPERTIES: [&str; 9] = [
    "id",
    "name",
    "parentId",
    "role",
    "sortOrder",
    "totalEmails",
    "unreadEmails",
    "isSubscribed",
    "myRights",
];

const SEEN: &str = "$seen";
const FLAGGED: &str = "$flagged";
const ANSWERED: &str = "$answered";
/// The keyword of a message not yet sent (RFC 8621 §2).
pub(crate) const DRAFT: &str = "$draft";
const FORWARDED: &str = "$forwarded";

/// An `EmailAddress` (RFC 8621 §4.1.2.3).
#[derive(Debug, Clone, Deserialize)]
struct AddressDoc {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    email: Option<String>,
}

impl AddressDoc {
    fn into_correspondent(self) -> Option<Correspondent> {
        Some(Correspondent {
            name: self.name.filter(|name| !name.is_empty()),
            address: self.email?,
        })
    }
}

fn correspondents(list: Option<Vec<AddressDoc>>) -> Vec<Correspondent> {
    list.into_iter()
        .flatten()
        .filter_map(AddressDoc::into_correspondent)
        .collect()
}

/// An `Email` as `Email/get` returns it for [`LIST_PROPERTIES`].
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EmailDoc {
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) blob_id: Option<String>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    mailbox_ids: BTreeMap<String, bool>,
    #[serde(default, deserialize_with = "nullable")]
    keywords: BTreeMap<String, bool>,
    #[serde(default)]
    message_id: Option<Vec<String>>,
    #[serde(default)]
    in_reply_to: Option<Vec<String>>,
    #[serde(default)]
    references: Option<Vec<String>>,
    #[serde(default)]
    subject: Option<String>,
    #[serde(default)]
    from: Option<Vec<AddressDoc>>,
    #[serde(default)]
    to: Option<Vec<AddressDoc>>,
    #[serde(default)]
    cc: Option<Vec<AddressDoc>>,
    #[serde(default)]
    pub(crate) received_at: Option<String>,
    #[serde(default)]
    sent_at: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    has_attachment: Option<bool>,
    #[serde(default)]
    preview: Option<String>,
    #[serde(rename = "header:List-Unsubscribe")]
    list_unsubscribe: Option<String>,
    #[serde(rename = "header:List-Id")]
    list_id: Option<String>,
    #[serde(rename = "header:List-Unsubscribe-Post")]
    list_unsubscribe_post: Option<String>,
}

impl EmailDoc {
    /// Whether the email is marked as a draft.
    pub(crate) fn is_draft(&self) -> bool {
        self.keywords.get(DRAFT).copied().unwrap_or(false)
    }

    /// Whether the email is in mailbox `folder`.
    pub(crate) fn in_folder(&self, folder: &str) -> bool {
        self.mailbox_ids.get(folder).copied().unwrap_or(false)
    }

    /// Whether a mailbox other than `folder` holds the email.
    pub(crate) fn elsewhere(&self, folder: &str) -> bool {
        self.mailbox_ids
            .iter()
            .any(|(id, member)| *member && id != folder)
    }

    /// When the server received the email.
    pub(crate) fn received(&self) -> Option<i64> {
        self.received_at.as_deref().and_then(parse_date)
    }

    pub(crate) fn into_item(self) -> RemoteItem {
        let (flags, keywords) = split_keywords(&self.keywords);
        let received = self.received();
        let date = self
            .sent_at
            .as_deref()
            .and_then(parse_date)
            .or(received)
            .unwrap_or(0);
        let listing = if self.list_unsubscribe.is_some()
            || self.list_unsubscribe_post.is_some()
            || self.list_id.is_some()
        {
            parse::listing(&parse::header_block(
                [
                    ("List-Id", self.list_id.as_deref()),
                    ("List-Unsubscribe", self.list_unsubscribe.as_deref()),
                    (
                        "List-Unsubscribe-Post",
                        self.list_unsubscribe_post.as_deref(),
                    ),
                ]
                .into_iter()
                .filter_map(|(name, value)| value.map(|value| (name, value))),
            ))
        } else {
            parse::Listing::default()
        };
        RemoteItem {
            id: self.id,
            folders: self
                .mailbox_ids
                .into_iter()
                .filter(|(_, member)| *member)
                .map(|(id, _)| id)
                .collect(),
            thread: self.thread_id,
            message_id: self.message_id.and_then(|ids| ids.into_iter().next()),
            in_reply_to: self.in_reply_to.unwrap_or_default(),
            references: self.references.unwrap_or_default(),
            subject: self.subject.unwrap_or_default(),
            from: correspondents(self.from).into_iter().next(),
            to: correspondents(self.to),
            cc: correspondents(self.cc),
            date,
            received,
            size: u32::try_from(self.size.unwrap_or(0)).unwrap_or(u32::MAX),
            flags,
            keywords,
            has_attachments: self.has_attachment,
            preview: self.preview.filter(|preview| !preview.is_empty()),
            unsubscribe_hint: listing.unsubscribe.as_ref().map(|list| list.hint()),
            list_id: listing.list_id,
            focused: None,
            priority: None,
            follow_up: None,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BodyPartDoc {
    #[serde(default)]
    part_id: Option<String>,
    #[serde(default)]
    blob_id: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, rename = "type")]
    mime_type: Option<String>,
    #[serde(default)]
    disposition: Option<String>,
    #[serde(default)]
    cid: Option<String>,
    #[serde(default)]
    sub_parts: Option<Vec<Self>>,
}

impl BodyPartDoc {
    /// Adds the blobs of the parts that may hold a calendar to `out`, in
    /// document order: iMIP's `text/calendar`, and the `application/ics`
    /// some producers attach.
    fn collect_calendars(&self, out: &mut Vec<String>) {
        let is_calendar = self.mime_type.as_deref().is_some_and(|mime| {
            mime.eq_ignore_ascii_case("text/calendar")
                || mime.eq_ignore_ascii_case("application/ics")
        });
        if is_calendar && let Some(blob) = &self.blob_id {
            out.push(blob.clone());
        }
        for part in self.sub_parts.iter().flatten() {
            part.collect_calendars(out);
        }
    }

    fn is_html(&self) -> bool {
        self.mime_type
            .as_deref()
            .is_some_and(|mime| mime.eq_ignore_ascii_case("text/html"))
    }

    fn has_protected(&self) -> bool {
        self.mime_type
            .as_deref()
            .is_some_and(parse::is_protected_mime_type)
            || self
                .sub_parts
                .as_deref()
                .unwrap_or_default()
                .iter()
                .any(Self::has_protected)
    }

    fn normalized_cid(&self) -> Option<String> {
        self.cid
            .as_deref()
            .map(|cid| cid.trim().trim_matches(['<', '>']).trim())
            .filter(|cid| !cid.is_empty())
            .map(str::to_owned)
    }

    fn to_attachment(&self, blob_id: String, cid_refs: &[String]) -> Attachment {
        let content_id = self.normalized_cid();
        let is_inline_disp = self
            .disposition
            .as_deref()
            .is_some_and(|disp| disp.eq_ignore_ascii_case("inline"));
        let inline = content_id.as_deref().is_some_and(|cid| {
            is_inline_disp
                || cid_refs
                    .iter()
                    .any(|reference| reference.eq_ignore_ascii_case(cid))
        });
        let mime_type = self
            .mime_type
            .as_deref()
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "application/octet-stream".to_owned());
        Attachment {
            part: PartId(blob_id),
            name: self
                .name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned),
            mime_type,
            size: self.size.unwrap_or(0),
            content_id,
            inline,
            location: AttachmentLocation::Remote,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BodyValueDoc {
    #[serde(default)]
    value: String,
    #[serde(default)]
    is_encoding_problem: bool,
    #[serde(default)]
    is_truncated: bool,
}

/// An `Email` asked for nothing but its attachments.
#[derive(Debug, Deserialize)]
pub(crate) struct EmailFilesDoc {
    pub(crate) id: String,
    #[serde(default, deserialize_with = "nullable")]
    attachments: Vec<BodyPartDoc>,
}

impl EmailFilesDoc {
    /// The files, without the images shown in the text.
    pub(crate) fn files(&self) -> Vec<Attachment> {
        self.attachments
            .iter()
            .map(|part| part.to_attachment(part.blob_id.clone().unwrap_or_default(), &[]))
            .filter(|file| !file.inline)
            .collect()
    }
}

/// An `Email` as `Email/get` returns it for [`BODY_PROPERTIES`].
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EmailBodyDoc {
    pub(crate) id: String,
    #[serde(default)]
    body_structure: Option<BodyPartDoc>,
    #[serde(default, deserialize_with = "nullable")]
    text_body: Vec<BodyPartDoc>,
    #[serde(default, deserialize_with = "nullable")]
    html_body: Vec<BodyPartDoc>,
    #[serde(default, deserialize_with = "nullable")]
    attachments: Vec<BodyPartDoc>,
    #[serde(default, deserialize_with = "nullable")]
    body_values: BTreeMap<String, BodyValueDoc>,
    #[serde(default)]
    cc: Option<Vec<AddressDoc>>,
    #[serde(default)]
    bcc: Option<Vec<AddressDoc>>,
    #[serde(default)]
    reply_to: Option<Vec<AddressDoc>>,
    #[serde(rename = "header:Disposition-Notification-To:asAddresses", default)]
    receipt_to: Option<Vec<AddressDoc>>,
    #[serde(rename = "header:List-Id", default)]
    list_id: Option<String>,
    #[serde(rename = "header:List-Post", default)]
    list_post: Option<String>,
    #[serde(rename = "header:List-Archive", default)]
    list_archive: Option<String>,
    #[serde(rename = "header:List-Unsubscribe", default)]
    list_unsubscribe: Option<String>,
    #[serde(rename = "header:List-Unsubscribe-Post", default)]
    list_unsubscribe_post: Option<String>,
    #[serde(rename = "header:Importance", default)]
    importance: Option<String>,
    #[serde(rename = "header:X-Priority", default)]
    x_priority: Option<String>,
    #[serde(rename = "header:Priority", default)]
    priority: Option<String>,
    #[serde(rename = "header:X-MSMail-Priority", default)]
    msmail_priority: Option<String>,
    #[serde(rename = "header:Sensitivity", default)]
    sensitivity: Option<String>,
}

impl EmailBodyDoc {
    /// The blobs of the parts that may hold the event of an invitation, in
    /// document order.
    pub(crate) fn calendar_blobs(&self) -> Vec<String> {
        let mut blobs = Vec::new();
        if let Some(structure) = &self.body_structure {
            structure.collect_calendars(&mut blobs);
        }
        blobs
    }

    pub(crate) fn into_body(self, message: MessageId) -> Option<MessageBody> {
        let structure = self.body_structure.as_ref()?;
        if structure.has_protected()
            || self.text_body.iter().any(BodyPartDoc::has_protected)
            || self.html_body.iter().any(BodyPartDoc::has_protected)
            || self.attachments.iter().any(BodyPartDoc::has_protected)
        {
            return None;
        }
        if self
            .body_values
            .values()
            .any(|value| value.is_truncated || value.is_encoding_problem)
        {
            return None;
        }
        let mut body_part_ids = HashSet::new();
        // `htmlBody` lists plain text too: a message with no HTML at all, or
        // text shown beside the HTML (RFC 8621 section 4.1.4).
        let has_html = self.html_body.iter().any(BodyPartDoc::is_html);
        let mut html_parts = Vec::with_capacity(self.html_body.len());
        for part in &self.html_body {
            if let Some(id) = &part.part_id {
                body_part_ids.insert(id.as_str());
            }
            let value = part
                .part_id
                .as_deref()
                .and_then(|id| self.body_values.get(id));
            match value {
                Some(doc) if part.is_html() => html_parts.push(Cow::Borrowed(doc.value.as_str())),
                Some(doc) => html_parts.push(Cow::Owned(parse::text_as_html(&doc.value))),
                None if part.size == Some(0) => {}
                None => return None,
            }
        }
        let mut text_parts = Vec::with_capacity(self.text_body.len());
        for part in &self.text_body {
            if let Some(id) = &part.part_id {
                body_part_ids.insert(id.as_str());
            }
            let value = part
                .part_id
                .as_deref()
                .and_then(|id| self.body_values.get(id));
            match value {
                Some(doc) => {
                    if part.is_html() {
                        text_parts.push(parse::html_to_text(&doc.value));
                    } else {
                        text_parts.push(doc.value.clone());
                    }
                }
                None if part.size == Some(0) => {}
                None => return None,
            }
        }
        let html = has_html
            .then(|| parse::join(html_parts.into_iter()))
            .flatten();
        let mut text = parse::join(text_parts.into_iter());
        if text.is_none()
            && let Some(html_str) = html.as_deref()
        {
            let converted = parse::html_to_text(html_str);
            if !converted.trim().is_empty() {
                text = Some(converted);
            }
        }
        let cid_refs = html
            .as_deref()
            .map(parse::cid_references)
            .unwrap_or_default();
        let mut attachments = Vec::with_capacity(self.attachments.len());
        let mut seen_blobs = HashSet::new();
        for part in &self.attachments {
            let blob_id = part.blob_id.as_deref().filter(|id| !id.is_empty())?;
            seen_blobs.insert(blob_id.to_owned());
            attachments.push(part.to_attachment(blob_id.to_owned(), &cid_refs));
        }
        collect_inline_parts(
            structure,
            &body_part_ids,
            &cid_refs,
            &mut seen_blobs,
            &mut attachments,
        );
        if self.text_body.is_empty() && self.html_body.is_empty() && attachments.is_empty() {
            return None;
        }
        let header_pairs = [
            ("List-Id", self.list_id.as_deref()),
            ("List-Post", self.list_post.as_deref()),
            ("List-Archive", self.list_archive.as_deref()),
            ("List-Unsubscribe", self.list_unsubscribe.as_deref()),
            (
                "List-Unsubscribe-Post",
                self.list_unsubscribe_post.as_deref(),
            ),
            ("Importance", self.importance.as_deref()),
            ("X-Priority", self.x_priority.as_deref()),
            ("Priority", self.priority.as_deref()),
            ("X-MSMail-Priority", self.msmail_priority.as_deref()),
            ("Sensitivity", self.sensitivity.as_deref()),
        ];
        let header_bytes = parse::header_block(
            header_pairs
                .into_iter()
                .filter_map(|(name, value)| value.map(|value| (name, value))),
        );
        let fields = parse::header_fields(&header_bytes);
        Some(MessageBody {
            cc: correspondents(self.cc),
            bcc: correspondents(self.bcc),
            reply_to: correspondents(self.reply_to),
            text,
            html,
            attachments,
            receipt_to: correspondents(self.receipt_to).into_iter().next(),
            unsubscribe: fields.unsubscribe,
            priority: fields.priority,
            sensitivity: fields.sensitivity,
            list: fields.list.map(Box::new),
            ..parse::empty_body(message)
        })
    }
}

fn collect_inline_parts(
    part: &BodyPartDoc,
    body_part_ids: &HashSet<&str>,
    cid_refs: &[String],
    seen_blobs: &mut HashSet<String>,
    out: &mut Vec<Attachment>,
) {
    if let Some(sub_parts) = &part.sub_parts {
        for child in sub_parts {
            collect_inline_parts(child, body_part_ids, cid_refs, seen_blobs, out);
        }
        return;
    }
    if part
        .part_id
        .as_deref()
        .is_some_and(|id| body_part_ids.contains(id))
    {
        return;
    }
    let Some(blob_id) = part.blob_id.as_deref().filter(|id| !id.is_empty()) else {
        return;
    };
    if let Some(cid) = part.normalized_cid()
        && (part
            .disposition
            .as_deref()
            .is_some_and(|disp| disp.eq_ignore_ascii_case("inline"))
            || cid_refs
                .iter()
                .any(|reference| reference.eq_ignore_ascii_case(&cid)))
        && seen_blobs.insert(blob_id.to_owned())
    {
        out.push(part.to_attachment(blob_id.to_owned(), cid_refs));
    }
}

/// A `Mailbox` as `Mailbox/get` returns it for [`MAILBOX_PROPERTIES`].
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MailboxDoc {
    pub(crate) id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    pub(crate) role: Option<String>,
    /// Where the server would list the mailbox among its siblings; lower
    /// first (RFC 8621 §2).
    #[serde(default)]
    pub(crate) sort_order: u32,
    #[serde(default)]
    total_emails: u64,
    #[serde(default)]
    unread_emails: u64,
    #[serde(default)]
    is_subscribed: bool,
    /// What the account may do in it; the server may leave it out.
    #[serde(default, deserialize_with = "nullable")]
    my_rights: Option<RightsDoc>,
}

/// `MailboxRights` (RFC 8621 §2).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RightsDoc {
    #[serde(default)]
    may_read_items: bool,
    #[serde(default)]
    may_add_items: bool,
    #[serde(default)]
    may_remove_items: bool,
    #[serde(default)]
    may_set_seen: bool,
    #[serde(default)]
    may_set_keywords: bool,
    #[serde(default)]
    may_rename: bool,
    #[serde(default)]
    may_delete: bool,
    /// RFC 9670: the account may change who the mailbox is shared with.
    #[serde(default)]
    may_admin: bool,
}

impl RightsDoc {
    /// The rights FluxMail acts on: changing the folder itself needs both
    /// renaming and deleting.
    fn into_rights(self) -> MailboxRights {
        MailboxRights {
            read: self.may_read_items,
            write: self.may_set_seen || self.may_set_keywords,
            insert: self.may_add_items,
            delete: self.may_remove_items,
            admin: self.may_admin || (self.may_rename && self.may_delete),
        }
    }
}

impl MailboxDoc {
    /// The folder; `shared` when the account is another user's (RFC 8620
    /// §1.6.2, `isPersonal` false).
    pub(crate) fn into_folder(self, shared: bool) -> RemoteFolder {
        RemoteFolder {
            role: self.role.as_deref().and_then(role),
            id: self.id,
            parent: self.parent_id,
            name: self.name,
            total: u32::try_from(self.total_emails).unwrap_or(u32::MAX),
            unread: u32::try_from(self.unread_emails).unwrap_or(u32::MAX),
            subscribed: self.is_subscribed,
            color: None,
            shared,
            rights: self.my_rights.map(RightsDoc::into_rights),
        }
    }
}

/// The engine's role for a JMAP mailbox role (the IANA "JMAP Mailbox Name
/// Attributes" registry). Roles without a counterpart (`subscribed`, the
/// ones the registry adds later) leave the folder to name-based
/// recognition.
pub(crate) fn role(role: &str) -> Option<MailboxRole> {
    match role.to_ascii_lowercase().as_str() {
        "inbox" => Some(MailboxRole::Inbox),
        "drafts" => Some(MailboxRole::Drafts),
        "sent" => Some(MailboxRole::Sent),
        "archive" => Some(MailboxRole::Archive),
        "junk" => Some(MailboxRole::Junk),
        "trash" => Some(MailboxRole::Trash),
        "all" => Some(MailboxRole::All),
        "important" => Some(MailboxRole::Important),
        "flagged" => Some(MailboxRole::Flagged),
        "snoozed" => Some(MailboxRole::Snoozed),
        "scheduled" => Some(MailboxRole::Scheduled),
        "memos" => Some(MailboxRole::Memos),
        _ => None,
    }
}

/// The JMAP role name of an engine role: the inverse of [`role`]; `None`
/// for `Other`, which no role stands for.
pub(crate) fn role_name(role: MailboxRole) -> Option<&'static str> {
    match role {
        MailboxRole::Inbox => Some("inbox"),
        MailboxRole::Drafts => Some("drafts"),
        MailboxRole::Sent => Some("sent"),
        MailboxRole::Archive => Some("archive"),
        MailboxRole::Junk => Some("junk"),
        MailboxRole::Trash => Some("trash"),
        MailboxRole::All => Some("all"),
        MailboxRole::Important => Some("important"),
        MailboxRole::Flagged => Some("flagged"),
        MailboxRole::Snoozed => Some("snoozed"),
        MailboxRole::Scheduled => Some("scheduled"),
        MailboxRole::Memos => Some("memos"),
        MailboxRole::Other => None,
    }
}

/// An `Identity` (RFC 8621 §6).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IdentityDoc {
    pub(crate) id: String,
    #[serde(default, deserialize_with = "nullable")]
    name: String,
    #[serde(default)]
    pub(crate) email: String,
    #[serde(default)]
    reply_to: Option<Vec<AddressDoc>>,
    #[serde(default, deserialize_with = "nullable")]
    text_signature: String,
    #[serde(default, deserialize_with = "nullable")]
    html_signature: String,
}

impl IdentityDoc {
    /// The identity as the engine keeps it; `None` for one that is not a
    /// mailbox the engine can send as (a wildcard such as `*@example.com`).
    pub(crate) fn into_server_identity(self) -> Option<ServerIdentity> {
        // RFC 8621 §6: `*@example.com` stands for every address of a domain.
        if self.email.starts_with('*') {
            return None;
        }
        let address = EmailAddress::parse(&self.email).ok()?;
        let reply_to = correspondents(self.reply_to)
            .into_iter()
            .find_map(|reply| EmailAddress::parse(&reply.address).ok());
        Some(ServerIdentity {
            remote_id: self.id,
            name: self.name,
            address,
            reply_to,
            signature: self.text_signature,
            signature_html: Some(self.html_signature).filter(|html| !html.trim().is_empty()),
            // JMAP has no default identity: the one the account already
            // sends as stays the default.
            is_default: false,
        })
    }
}

/// A `Quota` (RFC 9425 §4).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QuotaDoc {
    pub(crate) id: String,
    pub(crate) resource_type: String,
    #[serde(default)]
    pub(crate) used: u64,
    #[serde(default)]
    pub(crate) hard_limit: Option<u64>,
    #[serde(default, deserialize_with = "nullable")]
    pub(crate) types: Vec<String>,
}

/// The system flags and the other keywords of a JMAP keyword set.
pub(crate) fn split_keywords(map: &BTreeMap<String, bool>) -> (MessageFlags, Vec<String>) {
    let mut flags = MessageFlags::default();
    let mut others = Vec::new();
    for keyword in map
        .iter()
        .filter(|(_, set)| **set)
        .map(|(keyword, _)| keyword)
    {
        let lower = keyword.to_ascii_lowercase();
        match lower.as_str() {
            SEEN => flags.seen = true,
            FLAGGED => flags.flagged = true,
            ANSWERED => flags.answered = true,
            DRAFT => flags.draft = true,
            FORWARDED => flags.forwarded = true,
            _ => others.push(keyword.clone()),
        }
    }
    (flags, others)
}

/// The patch of an email that makes the edits of `change` and leaves its
/// other keywords alone.
pub(crate) fn keyword_patch(change: &RemoteEdit) -> Map<String, Value> {
    let RemoteEdit { flags, edits, .. } = change;
    let system = [
        (SEEN, edits.flags.seen, flags.seen),
        (FLAGGED, edits.flags.flagged, flags.flagged),
        (ANSWERED, edits.flags.answered, flags.answered),
        (DRAFT, edits.flags.draft, flags.draft),
        (FORWARDED, edits.flags.forwarded, flags.forwarded),
    ];
    let removed = edits.removed.iter().map(|name| (name.as_str(), false));
    let added = edits.added.iter().map(|name| (name.as_str(), true));
    system
        .into_iter()
        .filter_map(|(name, edited, set)| edited.then_some((name, set)))
        .chain(removed)
        .chain(added)
        .map(|(name, set)| {
            let path = format!("keywords/{}", pointer_escape(&name.to_ascii_lowercase()));
            (path, if set { Value::Bool(true) } else { Value::Null })
        })
        .collect()
}

/// The JMAP keyword set of `flags` and `others`.
pub(crate) fn keyword_object(flags: MessageFlags, others: &[String]) -> Map<String, Value> {
    let system = [
        (SEEN, flags.seen),
        (FLAGGED, flags.flagged),
        (ANSWERED, flags.answered),
        (DRAFT, flags.draft),
        (FORWARDED, flags.forwarded),
    ];
    system
        .into_iter()
        .filter(|(_, set)| *set)
        .map(|(keyword, _)| keyword.to_owned())
        .chain(others.iter().cloned())
        // JMAP keywords are lower case (RFC 8621 §4.1.1): `$Junk` of IMAP
        // is `$junk` here.
        .map(|keyword| (keyword.to_ascii_lowercase(), Value::Bool(true)))
        .collect()
}

/// Seconds since the Unix epoch of an RFC 3339 date-time, as JMAP's `Date`
/// and `UTCDate` write it: `2014-10-30T14:12:00+08:00`.
pub(crate) fn parse_date(text: &str) -> Option<i64> {
    let (date, time) = text.split_once(['T', 't', ' '])?;
    let mut parts = date.splitn(3, '-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (clock, offset) = match time.strip_suffix(['Z', 'z']) {
        Some(clock) => (clock, 0),
        None => {
            let at = time.rfind(['+', '-'])?;
            let (clock, zone) = time.split_at_checked(at)?;
            let sign = if zone.starts_with('-') { -1 } else { 1 };
            let (hours, minutes) = zone.get(1..)?.split_once(':')?;
            let hours: i64 = hours.parse().ok()?;
            let minutes: i64 = minutes.parse().ok()?;
            (clock, sign * (hours * 3600 + minutes * 60))
        }
    };
    let mut fields = clock.splitn(3, ':');
    let hour: i64 = fields.next()?.parse().ok()?;
    let minute: i64 = fields.next()?.parse().ok()?;
    let second: i64 = fields.next()?.split('.').next()?.parse().ok()?;
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    Some(days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

/// `UTCDate` text (`2014-10-30T06:12:00Z`) for a Unix time.
pub(crate) fn format_utc(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The date `days` after 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn dates_parse_with_their_offsets() {
        assert_eq!(parse_date("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_date("2023-11-14T22:13:20Z"), Some(1_700_000_000));
        assert_eq!(parse_date("2023-11-15T06:13:20+08:00"), Some(1_700_000_000));
        assert_eq!(parse_date("2023-11-14T17:13:20-05:00"), Some(1_700_000_000));
        assert_eq!(parse_date("2023-11-14T22:13:20.123Z"), Some(1_700_000_000));
        assert_eq!(parse_date("1969-12-31T23:59:59Z"), Some(-1));
        assert_eq!(parse_date("2024-02-29T00:00:00Z"), Some(1_709_164_800));
        assert_eq!(parse_date("not a date"), None);
        assert_eq!(parse_date("2023-13-01T00:00:00Z"), None);
        assert_eq!(parse_date("2023-11-14T25:00:00Z"), None);
    }

    #[test]
    fn dates_format_back_to_utc() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(format_utc(-1), "1969-12-31T23:59:59Z");
        assert_eq!(format_utc(1_709_164_800), "2024-02-29T00:00:00Z");
        for seconds in [
            -86_400_000,
            -1,
            0,
            951_782_400,
            1_700_000_000,
            4_102_444_800,
        ] {
            assert_eq!(parse_date(&format_utc(seconds)), Some(seconds));
        }
    }

    #[test]
    fn keywords_split_into_flags_and_the_rest() {
        let map: BTreeMap<String, bool> = [
            ("$seen", true),
            ("$Flagged", true),
            ("$answered", false),
            ("$draft", true),
            ("$forwarded", true),
            ("$junk", true),
            ("work", true),
            ("old", false),
        ]
        .into_iter()
        .map(|(keyword, set)| (keyword.to_owned(), set))
        .collect();
        let (flags, others) = split_keywords(&map);
        assert_eq!(
            flags,
            MessageFlags {
                seen: true,
                flagged: true,
                answered: false,
                draft: true,
                forwarded: true
            }
        );
        assert_eq!(others, ["$junk", "work"]);
    }

    #[test]
    fn keywords_join_back_into_an_object() {
        let flags = MessageFlags {
            seen: true,
            answered: true,
            ..MessageFlags::default()
        };
        let object = keyword_object(flags, &["work".to_owned()]);
        assert_eq!(
            Value::Object(object),
            json!({"$seen": true, "$answered": true, "work": true})
        );
    }

    #[test]
    fn roles_map_and_the_unknown_ones_stay_open() {
        assert_eq!(role("inbox"), Some(MailboxRole::Inbox));
        assert_eq!(role("Sent"), Some(MailboxRole::Sent));
        assert_eq!(role("all"), Some(MailboxRole::All));
        assert_eq!(role("important"), Some(MailboxRole::Important));
        assert_eq!(role("FLAGGED"), Some(MailboxRole::Flagged));
        assert_eq!(role("snoozed"), Some(MailboxRole::Snoozed));
        assert_eq!(role("scheduled"), Some(MailboxRole::Scheduled));
        assert_eq!(role("memos"), Some(MailboxRole::Memos));
        assert_eq!(role("subscribed"), None);
    }

    #[test]
    fn mailbox_rights_fold_into_what_the_engine_acts_on() {
        let doc: MailboxDoc = serde_json::from_value(json!({
            "id": "m1", "name": "Team", "sortOrder": 7,
            "myRights": {
                "mayReadItems": true, "mayAddItems": false, "mayRemoveItems": true,
                "maySetSeen": true, "maySetKeywords": false,
                "mayCreateChild": true, "mayRename": true, "mayDelete": false,
                "maySubmit": false
            }
        }))
        .unwrap();
        assert_eq!(doc.sort_order, 7);
        let folder = doc.into_folder(true);
        assert!(folder.shared);
        assert_eq!(
            folder.rights,
            Some(MailboxRights {
                read: true,
                write: true,
                insert: false,
                delete: true,
                admin: false,
            })
        );
        let bare: MailboxDoc =
            serde_json::from_value(json!({"id": "m2", "myRights": null})).unwrap();
        let folder = bare.into_folder(false);
        assert!(!folder.shared);
        assert_eq!(folder.rights, None);
    }

    #[test]
    fn an_email_becomes_an_item() {
        let doc: EmailDoc = serde_json::from_value(json!({
            "id": "e1", "blobId": "b1", "threadId": "t1",
            "mailboxIds": {"m1": true, "m2": false, "m3": true},
            "keywords": {"$seen": true, "work": true},
            "messageId": ["a@x"], "inReplyTo": ["p@x"], "references": ["r1@x", "p@x"],
            "subject": "Hello",
            "from": [{"name": "Ada", "email": "ada@x"}],
            "to": [{"name": null, "email": "bob@x"}, {"name": "", "email": "cy@x"}],
            "cc": null,
            "receivedAt": "2023-11-14T22:13:20Z",
            "sentAt": "2023-11-15T06:00:00+08:00",
            "size": 5000000000u64,
            "header:List-Unsubscribe": "<https://example.org/leave>",
            "header:List-Unsubscribe-Post": "List-Unsubscribe=One-Click",
            "hasAttachment": true,
            "preview": ""
        }))
        .unwrap();
        assert!(doc.in_folder("m1"));
        assert!(!doc.in_folder("m2"));
        let item = doc.into_item();
        assert_eq!(item.folders, ["m1", "m3"]);
        assert_eq!(
            item.unsubscribe_hint,
            Some(fluxmail_proto::UnsubscribeHint::OneClick)
        );
        assert_eq!(item.thread.as_deref(), Some("t1"));
        assert_eq!(item.message_id.as_deref(), Some("a@x"));
        assert_eq!(item.in_reply_to, ["p@x"]);
        assert_eq!(item.references, ["r1@x", "p@x"]);
        assert_eq!(item.from.unwrap().name.as_deref(), Some("Ada"));
        assert_eq!(item.to.len(), 2);
        assert_eq!(item.to.first().unwrap().name, None);
        assert_eq!(item.to[1].name, None);
        assert!(item.cc.is_empty());
        // The Date header wins over the arrival time.
        assert_eq!(item.date, parse_date("2023-11-14T22:00:00Z").unwrap());
        assert_eq!(item.size, u32::MAX);
        assert!(item.flags.seen);
        assert_eq!(item.keywords, ["work"]);
        assert_eq!(item.has_attachments, Some(true));
        assert_eq!(item.preview, None);
    }

    #[test]
    fn a_missing_date_header_falls_back_to_arrival() {
        let doc: EmailDoc = serde_json::from_value(json!({
            "id": "e1", "mailboxIds": {"m1": true}, "keywords": {},
            "sentAt": null, "receivedAt": "2023-11-14T22:13:20Z"
        }))
        .unwrap();
        assert_eq!(doc.into_item().date, 1_700_000_000);
    }
}
