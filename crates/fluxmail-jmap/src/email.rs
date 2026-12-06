//! Emails and mailboxes as JMAP spells them, and their translation to the
//! engine's values.

use std::collections::BTreeMap;

use fluxmail_engine::{RemoteFolder, RemoteItem, ServerIdentity};
use fluxmail_proto::{Correspondent, EmailAddress, MailboxRights, MailboxRole, MessageFlags};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::api::nullable;

/// What `Email/get` fetches for a listing: everything a [`RemoteItem`]
/// holds, and the blob a later download needs.
pub(crate) const LIST_PROPERTIES: [&str; 17] = [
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
    received_at: Option<String>,
    #[serde(default)]
    sent_at: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    has_attachment: Option<bool>,
    #[serde(default)]
    preview: Option<String>,
}

impl EmailDoc {
    /// Whether the email is in mailbox `folder`.
    pub(crate) fn in_folder(&self, folder: &str) -> bool {
        self.mailbox_ids.get(folder).copied().unwrap_or(false)
    }

    pub(crate) fn into_item(self) -> RemoteItem {
        let (flags, keywords) = split_keywords(&self.keywords);
        let date = self
            .sent_at
            .as_deref()
            .and_then(parse_date)
            .or_else(|| self.received_at.as_deref().and_then(parse_date))
            .unwrap_or(0);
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
            size: u32::try_from(self.size.unwrap_or(0)).unwrap_or(u32::MAX),
            flags,
            keywords,
            has_attachments: self.has_attachment,
            preview: self.preview.filter(|preview| !preview.is_empty()),
            focused: None,
            priority: None,
            follow_up: None,
        }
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
            "hasAttachment": true,
            "preview": ""
        }))
        .unwrap();
        assert!(doc.in_folder("m1"));
        assert!(!doc.in_folder("m2"));
        let item = doc.into_item();
        assert_eq!(item.folders, ["m1", "m3"]);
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
