//! Graph's JSON as far as FluxMail reads it, and what it becomes in the
//! engine's terms.

use fluxmail_engine::{RemoteError, RemoteItem, parse};
use fluxmail_proto::{
    Attachment, AttachmentLocation, Correspondent, FollowUp, MessageBody, MessageFlags, MessageId,
    PartId, Priority,
};
use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use crate::http::{protocol, unsupported, value};
use crate::stamp;

/// `PidTagMessageSize`: what Exchange stores for the message.
pub(crate) const PROP_SIZE: &str = "Integer 0x0E08";
/// `PidTagLastVerbExecuted`: 102 and 103 replied, 104 forwarded.
pub(crate) const PROP_VERB: &str = "Integer 0x1081";
/// `PidTagInReplyToId`.
const PROP_IN_REPLY_TO: &str = "String 0x1042";
/// `PidTagInternetReferences`.
const PROP_REFERENCES: &str = "String 0x1039";

/// The last second of year 9999: Graph's times stop there.
const LAST_SECOND: i64 = 253_402_300_799;

/// `dateTimeTimeZone`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Moment {
    date_time: String,
    time_zone: String,
}

impl Moment {
    /// Seconds since the Unix epoch. Graph answers in UTC for a schedule it
    /// was given in UTC; any other zone is not guessed at.
    pub(crate) fn seconds(&self) -> Result<i64, RemoteError> {
        if !self.time_zone.eq_ignore_ascii_case("UTC") {
            return Err(protocol(format!(
                "Graph answered a time in the time zone {}",
                self.time_zone
            )));
        }
        // `2024-05-01T08:00:00.0000000`: the zone is the other property.
        let text = self.date_time.trim_end_matches(['Z', 'z']);
        stamp::parse(&format!("{text}Z")).ok_or_else(|| protocol("Graph answered an invalid time"))
    }

    /// The `dateTimeTimeZone` for `seconds`.
    pub(crate) fn of(seconds: i64) -> Result<Value, RemoteError> {
        if !(0..=LAST_SECOND).contains(&seconds) {
            return Err(unsupported("the time is out of Outlook's range"));
        }
        let text = stamp::format(seconds);
        Ok(json!({
            "dateTime": format!("{}.0000000", text.trim_end_matches('Z')),
            "timeZone": "UTC",
        }))
    }
}

/// The folder properties FluxMail reads.
pub(crate) const FOLDER_SELECT: &str =
    "id,displayName,parentFolderId,totalItemCount,unreadItemCount,isHidden";

/// The message properties FluxMail reads, but for the headers.
const MESSAGE_SELECT: &str = "id,conversationId,internetMessageId,subject,bodyPreview,from,toRecipients,ccRecipients,receivedDateTime,sentDateTime,isRead,isDraft,hasAttachments,flag,categories,parentFolderId,inferenceClassification,importance";

/// The MAPI properties that carry what the message resource lacks: size,
/// reply and forward state, and the threading headers.
const EXPAND: &str = "singleValueExtendedProperties($filter=(id eq 'Integer 0x0E08') or (id eq 'Integer 0x1081') or (id eq 'String 0x1042') or (id eq 'String 0x1039'))";

/// The query options that make a message or a listing of them return full
/// [`RemoteItem`]s.
pub(crate) fn message_options() -> String {
    format!(
        "$select={}&$expand={}",
        value(&format!("{MESSAGE_SELECT},internetMessageHeaders")),
        value(EXPAND)
    )
}

/// The query options of a message delta, whose links remember them. Graph
/// answers 400 to a delta that expands extended properties ("Parsing OData
/// Select and Expand failed"), so [`detail_options`] asks for the rest.
pub(crate) fn delta_options() -> String {
    format!("$select={}", value(MESSAGE_SELECT))
}

/// The query options for what [`message_options`] asks for and
/// [`delta_options`] does not.
pub(crate) fn detail_options() -> String {
    format!(
        "$select={}&$expand={}",
        value("id,internetMessageHeaders"),
        value(EXPAND)
    )
}

const BODY_SELECT: &str =
    "id,ccRecipients,bccRecipients,replyTo,body,hasAttachments,importance,internetMessageHeaders";

pub(crate) fn body_options() -> String {
    format!("$select={}", value(BODY_SELECT))
}

/// The query options of an attachment listing without the content. Only a
/// file attachment has a `contentId`: Graph answers 400 to the bare name.
pub(crate) fn attachments_options() -> String {
    format!(
        "$select={}",
        value("id,name,contentType,size,isInline,microsoft.graph.fileAttachment/contentId")
    )
}

/// A page of a collection, with the links that continue it.
#[derive(Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
pub(crate) struct Page<T> {
    #[serde(default = "Vec::new", deserialize_with = "or_default")]
    pub(crate) value: Vec<T>,
    #[serde(rename = "@odata.nextLink")]
    pub(crate) next: Option<String>,
    #[serde(rename = "@odata.deltaLink")]
    pub(crate) delta: Option<String>,
}

/// A mail folder, or a folder delta's note that one is gone.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireFolder {
    pub(crate) id: String,
    #[serde(rename = "@removed")]
    removed: Option<IgnoredAny>,
    pub(crate) display_name: Option<String>,
    pub(crate) parent_folder_id: Option<String>,
    pub(crate) total_item_count: Option<u32>,
    pub(crate) unread_item_count: Option<u32>,
    pub(crate) is_hidden: Option<bool>,
}

impl WireFolder {
    /// A delta entry for a folder that is gone.
    pub(crate) fn is_removed(&self) -> bool {
        self.removed.is_some()
    }

    /// Takes over what `update` says of the same folder; a property it
    /// leaves out is unchanged.
    pub(crate) fn merge(&mut self, update: Self) {
        self.display_name = update.display_name.or(self.display_name.take());
        self.parent_folder_id = update.parent_folder_id.or(self.parent_folder_id.take());
        self.total_item_count = update.total_item_count.or(self.total_item_count);
        self.unread_item_count = update.unread_item_count.or(self.unread_item_count);
        self.is_hidden = update.is_hidden.or(self.is_hidden);
    }
}

/// What Graph answers to a creation or a move: the new thing's id.
#[derive(Deserialize)]
pub(crate) struct Id {
    pub(crate) id: String,
}

/// A message, or a delta's note that one is gone.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireMessage {
    pub(crate) id: String,
    #[serde(rename = "@removed")]
    removed: Option<IgnoredAny>,
    conversation_id: Option<String>,
    internet_message_id: Option<String>,
    subject: Option<String>,
    body_preview: Option<String>,
    from: Option<Recipient>,
    #[serde(default, deserialize_with = "or_default")]
    to_recipients: Vec<Recipient>,
    #[serde(default, deserialize_with = "or_default")]
    cc_recipients: Vec<Recipient>,
    received_date_time: Option<String>,
    sent_date_time: Option<String>,
    is_read: Option<bool>,
    is_draft: Option<bool>,
    has_attachments: Option<bool>,
    flag: Option<Flag>,
    #[serde(default, deserialize_with = "or_default")]
    categories: Vec<String>,
    parent_folder_id: Option<String>,
    inference_classification: Option<String>,
    importance: Option<String>,
    #[serde(default, deserialize_with = "or_default")]
    single_value_extended_properties: Vec<ExtendedProperty>,
    #[serde(default, deserialize_with = "or_default")]
    internet_message_headers: Vec<MessageHeader>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Recipient {
    email_address: Option<EmailAddress>,
}

#[derive(Deserialize)]
struct EmailAddress {
    name: Option<String>,
    address: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Flag {
    flag_status: Option<String>,
    due_date_time: Option<Moment>,
    completed_date_time: Option<Moment>,
}

#[derive(Deserialize)]
struct ExtendedProperty {
    id: String,
    value: Option<String>,
}

/// `null` where a collection is expected reads as empty.
pub(crate) fn or_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

impl WireMessage {
    /// A delta entry for a message that left the folder.
    pub(crate) fn is_removed(&self) -> bool {
        self.removed.is_some()
    }

    /// Whether a delta named the message with only what changed. `isDraft`
    /// tells: every message has it, a draft too, it is never null, and it
    /// does not change while the message stays in its folder.
    pub(crate) fn is_partial(&self) -> bool {
        self.is_draft.is_none()
    }

    /// Takes over what a delta leaves out from `details`, the same message
    /// read with [`detail_options`].
    pub(crate) fn add_details(&mut self, details: Self) {
        self.single_value_extended_properties = details.single_value_extended_properties;
        self.internet_message_headers = details.internet_message_headers;
    }

    /// The message's `receivedDateTime`, as Graph wrote it.
    pub(crate) fn received(&self) -> Option<&str> {
        self.received_date_time.as_deref()
    }

    fn property(&self, id: &str) -> Option<&str> {
        self.single_value_extended_properties
            .iter()
            .find(|property| property.id.eq_ignore_ascii_case(id))
            .and_then(|property| property.value.as_deref())
    }

    /// The engine's view of the message; `folder` stands in for a missing
    /// `parentFolderId`.
    pub(crate) fn into_item(self, folder: &str) -> RemoteItem {
        let verb = self
            .property(PROP_VERB)
            .and_then(|text| text.trim().parse::<i64>().ok());
        let size = self
            .property(PROP_SIZE)
            .and_then(|text| text.trim().parse::<i64>().ok())
            .map_or(0, |size| u32::try_from(size.max(0)).unwrap_or(u32::MAX));
        let in_reply_to = self.property(PROP_IN_REPLY_TO).map(message_ids);
        let references = self.property(PROP_REFERENCES).map(message_ids);
        let mut list_headers = self
            .internet_message_headers
            .iter()
            .filter_map(|header| {
                let name = header.name.as_deref()?;
                (name.eq_ignore_ascii_case("List-Unsubscribe")
                    || name.eq_ignore_ascii_case("List-Unsubscribe-Post")
                    || name.eq_ignore_ascii_case("List-Id"))
                .then_some((name, header.value.as_deref()?))
            })
            .peekable();
        let listing = if list_headers.peek().is_some() {
            parse::listing(&parse::header_block(list_headers))
        } else {
            parse::Listing::default()
        };
        let unsubscribe_hint = listing.unsubscribe.as_ref().map(|list| list.hint());

        let flags = MessageFlags {
            seen: self.is_read.unwrap_or(false),
            flagged: self
                .flag
                .as_ref()
                .and_then(|flag| flag.flag_status.as_deref())
                == Some("flagged"),
            answered: matches!(verb, Some(102 | 103)),
            draft: self.is_draft.unwrap_or(false),
            forwarded: verb == Some(104),
        };
        // A time in a zone other than UTC is not guessed at: it reads as none.
        let follow_up = self.flag.as_ref().and_then(|flag| {
            let at =
                |moment: &Option<Moment>| moment.as_ref().and_then(|moment| moment.seconds().ok());
            let (due, completed) = (at(&flag.due_date_time), at(&flag.completed_date_time));
            (due.is_some() || completed.is_some()).then_some(FollowUp { due, completed })
        });
        let priority = match self.importance.as_deref() {
            Some("high") => Some(Priority::High),
            Some("low") => Some(Priority::Low),
            _ => None,
        };
        let received = self.received_date_time.as_deref().and_then(stamp::parse);
        let date = self
            .sent_date_time
            .as_deref()
            .and_then(stamp::parse)
            .or(received)
            .unwrap_or(0);

        RemoteItem {
            folders: self
                .parent_folder_id
                .or_else(|| Some(folder.to_owned()))
                .filter(|id| !id.is_empty())
                .into_iter()
                .collect(),
            thread: self.conversation_id.filter(|id| !id.is_empty()),
            message_id: self
                .internet_message_id
                .map(|id| id.trim().trim_matches(['<', '>']).to_owned())
                .filter(|id| !id.is_empty()),
            in_reply_to: in_reply_to.unwrap_or_default(),
            references: references.unwrap_or_default(),
            subject: self.subject.unwrap_or_default(),
            from: self.from.and_then(Recipient::into_correspondent),
            to: correspondents(self.to_recipients),
            cc: correspondents(self.cc_recipients),
            date,
            received,
            size,
            flags,
            keywords: self.categories,
            has_attachments: self.has_attachments,
            focused: match self.inference_classification.as_deref() {
                Some("focused") => Some(true),
                Some("other") => Some(false),
                _ => None,
            },
            priority,
            unsubscribe_hint,
            list_id: listing.list_id,
            follow_up,
            preview: self.body_preview.filter(|text| !text.is_empty()),
            id: self.id,
        }
    }
}

impl Recipient {
    fn into_correspondent(self) -> Option<Correspondent> {
        let EmailAddress { name, address } = self.email_address?;
        let address = address?;
        Some(Correspondent {
            name: name.filter(|name| !name.is_empty()),
            address,
        })
    }
}

fn correspondents(recipients: Vec<Recipient>) -> Vec<Correspondent> {
    recipients
        .into_iter()
        .filter_map(Recipient::into_correspondent)
        .collect()
}

/// The ids in a `References` or `In-Reply-To` value, without angle brackets.
fn message_ids(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|id| id.trim_matches(['<', '>']))
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireMessageBody {
    /// Graph names the type of a message only when it is a derived one.
    #[serde(rename = "@odata.type")]
    odata_type: Option<String>,
    #[serde(default)]
    pub(crate) id: String,
    #[serde(default, deserialize_with = "or_default")]
    cc_recipients: Vec<Recipient>,
    #[serde(default, deserialize_with = "or_default")]
    bcc_recipients: Vec<Recipient>,
    #[serde(default, deserialize_with = "or_default")]
    reply_to: Vec<Recipient>,
    body: Option<ItemBody>,
    has_attachments: Option<bool>,
    importance: Option<String>,
    #[serde(default, deserialize_with = "or_default")]
    internet_message_headers: Vec<MessageHeader>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemBody {
    content_type: Option<String>,
    content: Option<String>,
}

#[derive(Deserialize)]
struct MessageHeader {
    name: Option<String>,
    value: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireAttachment {
    #[serde(rename = "@odata.type")]
    odata_type: Option<String>,
    id: Option<String>,
    name: Option<String>,
    content_type: Option<String>,
    size: Option<i64>,
    is_inline: Option<bool>,
    content_id: Option<String>,
}

impl WireAttachment {
    /// The file as a listing shows it; `None` for an image shown in the text.
    pub(crate) fn listed(self) -> Option<Attachment> {
        let shown = self.is_inline.unwrap_or(false)
            && self
                .content_id
                .as_deref()
                .is_some_and(|id| !id.trim().is_empty());
        if shown {
            return None;
        }
        Some(Attachment {
            part: PartId(self.id.unwrap_or_default()),
            name: self
                .name
                .map(|name| name.trim().to_owned())
                .filter(|name| !name.is_empty()),
            mime_type: self
                .content_type
                .map(|kind| kind.trim().to_ascii_lowercase())
                .filter(|kind| !kind.is_empty())
                .unwrap_or_else(|| "application/octet-stream".to_owned()),
            size: u64::try_from(self.size.unwrap_or(0)).unwrap_or(0),
            content_id: None,
            inline: false,
            location: AttachmentLocation::Remote,
        })
    }
    pub(crate) fn is_unsupported_or_protected(&self) -> bool {
        if let Some(kind) = self.odata_type.as_deref()
            && !kind.eq_ignore_ascii_case("#microsoft.graph.fileAttachment")
        {
            return true;
        }
        if self.id.as_deref().is_none_or(str::is_empty) {
            return true;
        }
        if self
            .content_type
            .as_deref()
            .is_some_and(parse::is_protected_mime_type)
        {
            return true;
        }
        self.name.as_deref().is_some_and(|name| {
            let trimmed = name.trim();
            trimmed.eq_ignore_ascii_case("smime.p7m") || trimmed.eq_ignore_ascii_case("smime.p7s")
        })
    }
}

impl ItemBody {
    fn is_html(&self) -> bool {
        self.content_type
            .as_deref()
            .is_some_and(|kind| kind.eq_ignore_ascii_case("html"))
    }
}

impl WireMessageBody {
    /// Whether this is a meeting message: an `eventMessage`, or the
    /// `eventMessageRequest` and `eventMessageResponse` derived from it.
    pub(crate) fn is_event(&self) -> bool {
        self.odata_type
            .as_deref()
            .is_some_and(|kind| kind.starts_with("#microsoft.graph.eventMessage"))
    }

    /// Whether the message has attachments to list. `hasAttachments` does not
    /// count inline ones: the `cid:` references of the HTML give those away.
    pub(crate) fn has_files(&self) -> bool {
        self.has_attachments == Some(true)
            || self
                .body
                .as_ref()
                .filter(|body| body.is_html())
                .and_then(|body| body.content.as_deref())
                .is_some_and(|html| !parse::cid_references(html).is_empty())
    }

    pub(crate) fn has_protected_header(&self) -> bool {
        self.internet_message_headers.iter().any(|header| {
            header
                .name
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case("Content-Type"))
                && header
                    .value
                    .as_deref()
                    .is_some_and(parse::is_protected_mime_type)
        })
    }

    pub(crate) fn into_body(
        self,
        message: MessageId,
        attachments: Vec<WireAttachment>,
    ) -> Option<MessageBody> {
        if self.has_protected_header()
            || attachments
                .iter()
                .any(WireAttachment::is_unsupported_or_protected)
        {
            return None;
        }
        let item_body = self.body?;
        let is_html = item_body.is_html();
        let content = item_body.content.unwrap_or_default();
        let (text, html) = if is_html {
            let html = (!content.trim().is_empty()).then_some(content);
            let text = html
                .as_deref()
                .map(parse::html_to_text)
                .filter(|converted| !converted.trim().is_empty());
            (text, html)
        } else {
            let text = (!content.trim().is_empty()).then_some(content);
            (text, None)
        };
        let cid_refs = html
            .as_deref()
            .map(parse::cid_references)
            .unwrap_or_default();
        let mapped_attachments = attachments
            .into_iter()
            .map(|att| {
                let id = att.id?;
                let content_id = att
                    .content_id
                    .as_deref()
                    .map(|cid| cid.trim().trim_matches(['<', '>']).trim())
                    .filter(|cid| !cid.is_empty())
                    .map(str::to_owned);
                let inline = content_id.as_deref().is_some_and(|cid| {
                    att.is_inline.unwrap_or(false)
                        || cid_refs
                            .iter()
                            .any(|reference| reference.eq_ignore_ascii_case(cid))
                });
                let mime_type = att
                    .content_type
                    .as_deref()
                    .map(|kind| kind.trim().to_ascii_lowercase())
                    .filter(|kind| !kind.is_empty())
                    .unwrap_or_else(|| "application/octet-stream".to_owned());
                Some(Attachment {
                    part: PartId(id),
                    name: att
                        .name
                        .as_deref()
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned),
                    mime_type,
                    size: u64::try_from(att.size.unwrap_or(0).max(0)).unwrap_or(u64::MAX),
                    content_id,
                    inline,
                    location: AttachmentLocation::Remote,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let header_bytes = parse::header_block(
            self.internet_message_headers
                .iter()
                .filter_map(|header| Some((header.name.as_deref()?, header.value.as_deref()?))),
        );
        let fields = parse::header_fields(&header_bytes);
        let cc = if self.cc_recipients.is_empty() {
            fields.cc
        } else {
            correspondents(self.cc_recipients)
        };
        let bcc = if self.bcc_recipients.is_empty() {
            fields.bcc
        } else {
            correspondents(self.bcc_recipients)
        };
        let reply_to = if self.reply_to.is_empty() {
            fields.reply_to
        } else {
            correspondents(self.reply_to)
        };
        let priority = match self.importance.as_deref() {
            Some(value) if value.eq_ignore_ascii_case("high") => Some(Priority::High),
            Some(value) if value.eq_ignore_ascii_case("low") => Some(Priority::Low),
            Some(value) if value.eq_ignore_ascii_case("normal") => None,
            _ => fields.priority,
        };
        Some(MessageBody {
            cc,
            bcc,
            reply_to,
            text,
            html,
            attachments: mapped_attachments,
            receipt_to: fields.receipt_to,
            unsubscribe: fields.unsubscribe,
            priority,
            sensitivity: fields.sensitivity,
            list: fields.list.map(Box::new),
            ..parse::empty_body(message)
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn expands_exactly_the_properties_it_reads() {
        for id in [PROP_SIZE, PROP_VERB, PROP_IN_REPLY_TO, PROP_REFERENCES] {
            assert!(EXPAND.contains(&format!("'{id}'")), "{id}");
        }
        let options = message_options();
        assert!(options.starts_with("$select=id,conversationId,"));
        assert!(options.contains("&$expand=singleValueExtendedProperties($filter="));
        assert!(!options.contains(' '));
    }

    #[test]
    fn details_complete_what_a_delta_tells() {
        let read =
            |body: serde_json::Value| -> WireMessage { serde_json::from_value(body).unwrap() };
        let mut message = read(json!({"id": "m", "subject": "News", "isDraft": false}));
        message.add_details(read(json!({
            "id": "m",
            "internetMessageHeaders": [{"name": "List-Id", "value": "<news.example.com>"}],
            "singleValueExtendedProperties": [
                {"id": "Integer 0x0E08", "value": "4096"},
                {"id": "Integer 0x1081", "value": "102"}
            ]
        })));
        let item = message.into_item("inbox-id");
        assert_eq!(item.subject, "News");
        assert_eq!(item.size, 4096);
        assert!(item.flags.answered);
        assert_eq!(item.list_id.as_deref(), Some("news.example.com"));
    }

    #[test]
    fn a_full_message_maps_to_an_item() {
        let message: WireMessage = serde_json::from_value(json!({
            "id": "m1",
            "conversationId": "c1",
            "internetMessageId": "<abc@example.com>",
            "subject": "Plans",
            "bodyPreview": "See you",
            "from": {"emailAddress": {"name": "Ada", "address": "ada@example.com"}},
            "toRecipients": [
                {"emailAddress": {"name": "", "address": "bob@example.com"}},
                {"emailAddress": {"name": "No Address"}}
            ],
            "ccRecipients": null,
            "receivedDateTime": "2024-05-01T08:31:00Z",
            "sentDateTime": "2024-05-01T08:30:00Z",
            "isRead": true,
            "isDraft": false,
            "hasAttachments": true,
            "flag": {"flagStatus": "flagged"},
            "categories": ["Red category"],
            "parentFolderId": "inbox-id",
            "singleValueExtendedProperties": [
                {"id": "Integer 0x0E08", "value": "4096"},
                {"id": "Integer 0x1081", "value": "104"},
                {"id": "String 0x1042", "value": "<parent@example.com>"},
                {"id": "String 0x1039", "value": "<root@example.com> <parent@example.com>"}
            ]
        }))
        .unwrap();
        assert!(!message.is_removed());
        let item = message.into_item("fallback");
        assert_eq!(item.id, "m1");
        assert_eq!(item.folders, ["inbox-id"]);
        assert_eq!(item.thread.as_deref(), Some("c1"));
        assert_eq!(item.message_id.as_deref(), Some("abc@example.com"));
        assert_eq!(item.in_reply_to, ["parent@example.com"]);
        assert_eq!(item.references, ["root@example.com", "parent@example.com"]);
        assert_eq!(item.subject, "Plans");
        assert_eq!(item.from.unwrap().name.as_deref(), Some("Ada"));
        assert_eq!(item.to.len(), 1);
        assert_eq!(item.to[0].name, None);
        assert!(item.cc.is_empty());
        assert_eq!(item.date, 1_714_552_200);
        assert_eq!(item.size, 4096);
        assert_eq!(
            item.flags,
            MessageFlags {
                seen: true,
                flagged: true,
                answered: false,
                draft: false,
                forwarded: true
            }
        );
        assert_eq!(item.keywords, ["Red category"]);
        assert_eq!(item.has_attachments, Some(true));
        assert_eq!(item.preview.as_deref(), Some("See you"));
    }

    #[test]
    fn a_bare_message_gets_defaults() {
        let message: WireMessage = serde_json::from_value(json!({
            "id": "m2",
            "receivedDateTime": "2024-05-01T08:31:00Z",
            "flag": {"flagStatus": "complete"},
            "singleValueExtendedProperties": [{"id": "Integer 0x1081", "value": "103"}]
        }))
        .unwrap();
        let item = message.into_item("inbox-id");
        assert_eq!(item.folders, ["inbox-id"]);
        assert_eq!(item.date, 1_714_552_260);
        assert_eq!(item.subject, "");
        assert!(item.from.is_none());
        assert_eq!(item.size, 0);
        assert!(item.flags.answered && !item.flags.forwarded);
        assert!(!item.flags.flagged && !item.flags.seen && !item.flags.draft);
        assert_eq!(item.has_attachments, None);
        assert_eq!(item.preview, None);
    }

    #[test]
    fn a_delta_tombstone_is_removed() {
        let page: Page<WireMessage> = serde_json::from_value(json!({
            "value": [{"id": "gone", "@removed": {"reason": "deleted"}}],
            "@odata.deltaLink": "https://graph.microsoft.com/v1.0/x?$deltatoken=t"
        }))
        .unwrap();
        assert!(page.value[0].is_removed());
        assert!(page.next.is_none());
        assert!(page.delta.is_some());
    }

    #[test]
    fn the_inference_classification_is_the_focused_flag() {
        let focused = |value: serde_json::Value| {
            let mut body = json!({"id": "m"});
            if !value.is_null() {
                body["inferenceClassification"] = value;
            }
            let message: WireMessage = serde_json::from_value(body).unwrap();
            message.into_item("inbox-id").focused
        };
        assert_eq!(focused(json!("focused")), Some(true));
        assert_eq!(focused(json!("other")), Some(false));
        // A mailbox without the feature, or a value this client does not
        // know, says nothing either way.
        assert_eq!(focused(json!(null)), None);
        assert_eq!(focused(json!("somethingNew")), None);
        assert!(MESSAGE_SELECT.contains("inferenceClassification"));
    }

    #[test]
    fn a_folder_update_changes_only_what_it_names() {
        let folder =
            |body: serde_json::Value| -> WireFolder { serde_json::from_value(body).unwrap() };
        let mut kept = folder(json!({
            "id": "f", "displayName": "Work", "parentFolderId": "root",
            "totalItemCount": 5, "unreadItemCount": 2, "isHidden": false
        }));
        kept.merge(folder(
            json!({"id": "f", "unreadItemCount": 0, "displayName": "Jobs"}),
        ));
        assert_eq!(kept.display_name.as_deref(), Some("Jobs"));
        assert_eq!(kept.parent_folder_id.as_deref(), Some("root"));
        assert_eq!(
            (kept.total_item_count, kept.unread_item_count),
            (Some(5), Some(0))
        );
        assert_eq!(kept.is_hidden, Some(false));
        assert!(!kept.is_removed());
        assert!(folder(json!({"id": "f", "@removed": {"reason": "deleted"}})).is_removed());
    }

    fn item_of(extra: Value) -> RemoteItem {
        let mut body = json!({"id": "m1", "parentFolderId": "inbox-id"});
        if let (Some(map), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
            map.extend(extra.clone());
        }
        serde_json::from_value::<WireMessage>(body)
            .unwrap()
            .into_item("inbox-id")
    }

    #[test]
    fn listing_extracts_an_unsubscribe_hint_from_internet_headers() {
        let item = item_of(json!({"internetMessageHeaders": [
            {"name": "list-unsubscribe", "value": "<https://example.org/leave>"}
        ]}));
        assert_eq!(
            item.unsubscribe_hint,
            Some(fluxmail_proto::UnsubscribeHint::Web)
        );
    }

    #[test]
    fn importance_is_the_priority_and_normal_is_none() {
        assert!(MESSAGE_SELECT.contains("importance"));
        assert_eq!(
            item_of(json!({"importance": "high"})).priority,
            Some(Priority::High)
        );
        assert_eq!(
            item_of(json!({"importance": "low"})).priority,
            Some(Priority::Low)
        );
        assert_eq!(item_of(json!({"importance": "normal"})).priority, None);
        assert_eq!(item_of(json!({})).priority, None);
    }

    #[test]
    fn the_follow_up_flag_keeps_its_due_and_completion_dates() {
        let moment = |text: &str, zone: &str| json!({"dateTime": text, "timeZone": zone});
        let item = item_of(json!({"flag": {
            "flagStatus": "flagged",
            "dueDateTime": moment("2024-05-01T08:30:00.0000000", "UTC"),
            "completedDateTime": moment("2024-05-02T08:30:00.0000000", "utc"),
        }}));
        assert_eq!(
            item.follow_up,
            Some(FollowUp {
                due: Some(1_714_552_200),
                completed: Some(1_714_552_200 + 86_400),
            })
        );
        // No dates: no follow-up to keep. A zone other than UTC is not guessed.
        assert_eq!(
            item_of(json!({"flag": {"flagStatus": "flagged"}})).follow_up,
            None
        );
        let local = item_of(json!({"flag": {
            "flagStatus": "flagged",
            "dueDateTime": moment("2024-05-01T08:30:00.0000000", "Pacific Standard Time"),
        }}));
        assert_eq!(local.follow_up, None);
    }
}
