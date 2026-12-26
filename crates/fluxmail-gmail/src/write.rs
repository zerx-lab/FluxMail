//! Message writes use Gmail label deltas so unrelated labels stay on the message.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use fluxmail_engine::{Envelope, RemoteEdit, RemoteError};
use fluxmail_proto::MessageFlags;
use mail_parser::{Header, HeaderName, MessageParser};
use serde::Deserialize;
use serde_json::json;
use ureq::http::Method;

use crate::folders::{self, ALL, NewLabel};
use crate::http::{Http, protocol, segment, unsupported};
use crate::{
    batch, sync,
    upload::{nothing_sent, upload},
};

/// These mutable system labels round-trip as keywords, not as mailbox placements.
pub(crate) const KEYWORD_LABELS: &[&str] = &[
    "IMPORTANT",
    "CATEGORY_PERSONAL",
    "CATEGORY_SOCIAL",
    "CATEGORY_PROMOTIONS",
    "CATEGORY_UPDATES",
    "CATEGORY_FORUMS",
];

pub(crate) const UNREAD: &str = "UNREAD";
const STARRED: &str = "STARRED";
const DRAFT: &str = "DRAFT";
const SENT: &str = "SENT";
const TRASH: &str = "TRASH";
const SPAM: &str = "SPAM";
const BATCH_SIZE: usize = 1000;
/// Up to this many messages are asked for their labels one by one before
/// they are deleted; for more, listing the folder costs less quota.
const FEW: usize = 10;
/// How many messages have their labels read before those are acted on: few
/// enough that a round that starts with the quota refilled gets further.
const REMOVAL_CHUNK: usize = 50;

/// Gmail's own label ids and system keywords: never mapped to a user label by
/// their name.
const SYSTEM_LABELS: &[&str] = &[
    "INBOX",
    "UNREAD",
    "STARRED",
    "DRAFT",
    "SENT",
    "TRASH",
    "SPAM",
    "IMPORTANT",
    "CHAT",
    "CATEGORY_PERSONAL",
    "CATEGORY_SOCIAL",
    "CATEGORY_PROMOTIONS",
    "CATEGORY_UPDATES",
    "CATEGORY_FORUMS",
];

/// Whether `keyword` is a tag name to mirror as a Gmail user label.
fn is_user_keyword(keyword: &str) -> bool {
    !keyword.is_empty()
        && !keyword.starts_with(['$', '\\'])
        && !SYSTEM_LABELS
            .iter()
            .any(|label| label.eq_ignore_ascii_case(keyword))
}

/// The account's user labels, by id and by lowercased name, loaded once
/// while a batch creates the labels it needs.
struct UserLabels {
    by_id: HashMap<String, String>,
    by_name: HashMap<String, String>,
}

impl UserLabels {
    fn load(http: &Http) -> Result<Self, RemoteError> {
        Ok(Self::index(folders::user_labels(http)?))
    }

    /// The labels listed as `(id, name)`.
    fn index(listed: Vec<(String, String)>) -> Self {
        let mut labels = Self {
            by_id: HashMap::new(),
            by_name: HashMap::new(),
        };
        for (id, name) in listed {
            labels.by_name.insert(name.to_lowercase(), id.clone());
            labels.by_id.insert(id, name);
        }
        labels
    }

    /// The id of the label named `name`, creating it when absent. Returns
    /// `(id, labels_changed)`; `labels_changed` is true when the label was
    /// created or a concurrent creation made this reload the label list.
    fn id_for(&mut self, http: &Http, name: &str) -> Result<(String, bool), RemoteError> {
        let lower = name.to_lowercase();
        if let Some(id) = self.by_name.get(&lower) {
            return Ok((id.clone(), false));
        }
        match folders::create_label(http, name)? {
            NewLabel::Created(id) => {
                self.by_name.insert(lower, id.clone());
                self.by_id.insert(id.clone(), name.to_owned());
                Ok((id, true))
            }
            // Another client created the label after the listing: reuse it.
            NewLabel::Taken { labels, refusal } => {
                *self = Self::index(labels);
                let id = self.by_name.get(&lower).ok_or(refusal)?;
                Ok((id.clone(), true))
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Labels {
    #[serde(default)]
    label_ids: Vec<String>,
}

impl Labels {
    fn has(&self, label: &str) -> bool {
        self.label_ids.iter().any(|id| id == label)
    }
}

fn labels(http: &Http, ids: &[&str]) -> Result<Vec<Option<Labels>>, RemoteError> {
    let path = |id: &str| format!("/messages/{}?format=minimal", segment(id));
    if let [id] = ids {
        return Ok(vec![http.get_optional(&path(id))?]);
    }
    let paths: Vec<_> = ids.iter().map(|id| path(id)).collect();
    batch::request(http, Method::GET, &paths)?
        .into_iter()
        .map(batch::Part::optional)
        .collect()
}

type Modifications<'a> = std::collections::BTreeMap<(Vec<String>, Vec<String>), Vec<&'a str>>;

fn modify(http: &Http, groups: Modifications<'_>) -> Result<(), RemoteError> {
    for ((add, remove), ids) in groups {
        for ids in ids.chunks(BATCH_SIZE) {
            http.post_empty(
                "/messages/batchModify",
                &json!({"ids":ids,"addLabelIds":add,"removeLabelIds":remove}),
            )?;
        }
    }
    Ok(())
}

fn change<'a>(groups: &mut Modifications<'a>, id: &'a str, add: Vec<String>, remove: Vec<String>) {
    if !add.is_empty() || !remove.is_empty() {
        groups.entry((add, remove)).or_default().push(id);
    }
}

fn flag_labels(flags: MessageFlags) -> [(&'static str, bool); 2] {
    [(UNREAD, !flags.seen), (STARRED, flags.flagged)]
}

/// Makes the edits as label changes; labels of flags and keywords that are
/// not edited stay as Gmail has them.
pub(crate) fn set_flags(
    http: &Http,
    changes: &[RemoteEdit],
) -> Result<Option<HashMap<String, String>>, RemoteError> {
    let mut groups = Modifications::new();
    let mut user_labels: Option<UserLabels> = None;
    let mut rest = changes;
    while !rest.is_empty() {
        let size = http.batch_limit().min(rest.len());
        let (chunk, tail) = rest.split_at(size);
        rest = tail;
        let ids: Vec<_> = chunk.iter().map(|change| change.id.as_str()).collect();
        for (RemoteEdit { id, flags, edits }, current) in chunk.iter().zip(labels(http, &ids)?) {
            let Some(current) = current else { continue };
            // Gmail drafts can have no label besides DRAFT. Answered and
            // forwarded also have no writable Gmail message label.
            if current.has(DRAFT) {
                continue;
            }
            let mut add = Vec::new();
            let mut remove = Vec::new();
            let desired = flag_labels(*flags)
                .into_iter()
                .zip([edits.flags.seen, edits.flags.flagged])
                .filter_map(|(label, edited)| edited.then_some(label))
                .chain(KEYWORD_LABELS.iter().filter_map(|&label| {
                    let named = |keywords: &[String]| keywords.iter().any(|name| name == label);
                    if named(&edits.added) {
                        Some((label, true))
                    } else {
                        named(&edits.removed).then_some((label, false))
                    }
                }));
            for (label, enabled) in desired {
                match (enabled, current.has(label)) {
                    (true, false) => add.push(label.to_owned()),
                    (false, true) => remove.push(label.to_owned()),
                    _ => {}
                }
            }
            let user_keywords: Vec<&str> = edits
                .added
                .iter()
                .map(String::as_str)
                .filter(|keyword| is_user_keyword(keyword))
                .collect();
            let removed_user: Vec<&str> = edits
                .removed
                .iter()
                .map(String::as_str)
                .filter(|keyword| is_user_keyword(keyword))
                .collect();
            if !user_keywords.is_empty() || !removed_user.is_empty() {
                if user_labels.is_none() {
                    user_labels = Some(UserLabels::load(http)?);
                }
                let known = user_labels
                    .as_mut()
                    .ok_or_else(|| protocol("Gmail user labels could not be read"))?;
                let desired_lower: HashSet<String> = user_keywords
                    .iter()
                    .map(|name| name.to_lowercase())
                    .collect();
                for name in &removed_user {
                    let lower = name.to_lowercase();
                    if desired_lower.contains(&lower) {
                        continue;
                    }
                    let Some(label) = known.by_name.get(&lower) else {
                        continue;
                    };
                    if current.has(label) && !remove.contains(label) {
                        remove.push(label.clone());
                    }
                }
                let mut desired_ids = Vec::new();
                for name in &user_keywords {
                    let (label, _) = known.id_for(http, name)?;
                    if !desired_ids.contains(&label) {
                        desired_ids.push(label);
                    }
                }
                for label in desired_ids {
                    if !current.has(&label) && !add.contains(&label) {
                        add.push(label);
                    }
                }
            }
            change(&mut groups, id, add, remove);
        }
    }
    modify(http, groups)?;
    Ok(user_labels.map(|known| known.by_id))
}

/// Marks the messages read in as few `batchModify` calls as Gmail takes.
pub(crate) fn mark_read(http: &Http, ids: &[String]) -> Result<(), RemoteError> {
    let mut groups = Modifications::new();
    groups.insert(
        (Vec::new(), vec![UNREAD.to_owned()]),
        ids.iter().map(String::as_str).collect(),
    );
    modify(http, groups)
}

pub(crate) fn move_items(
    http: &Http,
    ids: &[String],
    from: &str,
    to: &str,
) -> Result<Vec<(String, String)>, RemoteError> {
    relocate(http, ids, Some(from), to)
}

pub(crate) fn copy_items(
    http: &Http,
    ids: &[String],
    to: &str,
) -> Result<Vec<(String, String)>, RemoteError> {
    relocate(http, ids, None, to)
}

fn hidden(folder: &str) -> bool {
    matches!(folder, SPAM | TRASH)
}

fn relocate(
    http: &Http,
    ids: &[String],
    from: Option<&str>,
    to: &str,
) -> Result<Vec<(String, String)>, RemoteError> {
    let mut placed = Vec::with_capacity(ids.len());
    let mut actions = Vec::new();
    let mut groups = Modifications::new();
    let mut rest = ids;
    while !rest.is_empty() {
        let size = http.batch_limit().min(rest.len());
        let (chunk, tail) = rest.split_at(size);
        rest = tail;
        let refs: Vec<_> = chunk.iter().map(String::as_str).collect();
        for (id, current) in chunk.iter().zip(labels(http, &refs)?) {
            let Some(current) = current else { continue };
            let source = from.filter(|&folder| folder != to && folder != ALL);
            let in_hidden_view = current.has(SPAM) || current.has(TRASH);
            let add = (to != ALL && !current.has(to)).then_some(to);
            let mut remove = Vec::new();

            // Trash is no label: `messages.trash` takes a draft too, which
            // keeps its Drafts label there for `untrash`.
            if add.is_some() && (matches!(to, SENT | DRAFT) || (current.has(DRAFT) && to != TRASH))
            {
                return Err(protocol(
                    "Gmail does not let messages be labeled as Sent or Drafts, or labels be applied to drafts",
                ));
            }
            if from.is_none() && (hidden(to) && add.is_some() || !hidden(to) && in_hidden_view) {
                return Err(protocol(
                    "Gmail cannot copy a message into or out of Spam or Trash without moving it",
                ));
            }
            if !hidden(to) && in_hidden_view {
                if !source.is_some_and(hidden) {
                    return Err(protocol("the Gmail message is in Spam or Trash"));
                }
                if current.has(SPAM) {
                    remove.push(SPAM.to_owned());
                }
            }
            if let Some(source) = source.filter(|source| current.has(source)) {
                match source {
                    SENT if hidden(to) => {} // Gmail hides Sent messages that go to Spam or Trash.
                    DRAFT if to == TRASH => {}
                    TRASH => {}
                    SENT | DRAFT => {
                        return Err(protocol("Gmail cannot remove the Sent or Drafts label"));
                    }
                    _ if !remove.iter().any(|label| label == source) => {
                        remove.push(source.to_owned());
                    }
                    _ => {}
                }
            }
            if to == TRASH && !current.has(TRASH) {
                actions.push((id, format!("/messages/{}/trash", segment(id))));
            } else if source == Some(TRASH) && current.has(TRASH) {
                actions.push((id, format!("/messages/{}/untrash", segment(id))));
            }
            change(
                &mut groups,
                id,
                add.into_iter()
                    .filter(|label| *label != TRASH)
                    .map(str::to_owned)
                    .collect(),
                remove,
            );
            placed.push(id);
        }
    }
    let mut gone = std::collections::HashSet::new();
    let mut rest = actions.as_slice();
    while !rest.is_empty() {
        let size = http.batch_limit().min(rest.len());
        let (chunk, tail) = rest.split_at(size);
        rest = tail;
        let paths: Vec<_> = chunk.iter().map(|(_, path)| path.clone()).collect();
        for ((id, _), part) in chunk
            .iter()
            .zip(batch::request(http, Method::POST, &paths)?)
        {
            if part.status == 404 {
                gone.insert(id.as_str());
            } else {
                part.success()?;
            }
        }
    }
    groups.retain(|_, ids| {
        ids.retain(|id| !gone.contains(id));
        !ids.is_empty()
    });
    modify(http, groups)?;
    Ok(placed
        .into_iter()
        .filter(|id| !gone.contains(id.as_str()))
        .map(|id| (id.clone(), id.clone()))
        .collect())
}

/// Whether `label` shows its messages as a folder other than All Mail.
fn is_folder(label: &str) -> bool {
    matches!(label, "INBOX" | SENT | DRAFT | SPAM | TRASH) || label.starts_with("Label_")
}

/// Deletes messages from `folder`. One that other folders show too only
/// loses the label; Gmail hides what is in Spam or Trash from the others, so
/// from there it goes for good. Returns the ids of those that stay.
pub(crate) fn destroy(
    http: &Http,
    ids: &[String],
    folder: &str,
) -> Result<Vec<String>, RemoteError> {
    let mut stayed = Vec::new();
    let mut present: Vec<&str> = ids.iter().map(String::as_str).collect();
    if ids.len() > FEW {
        let listed = sync::still_in(http, folder, ids)?;
        present.retain(|&id| {
            let here = listed.contains(id);
            if !here {
                stayed.push(id.to_owned());
            }
            here
        });
        if hidden(folder) {
            erase(http, &present)?;
            return Ok(stayed);
        }
    }
    let mut stuck = false;
    for chunk in present.chunks(http.batch_limit().clamp(1, REMOVAL_CHUNK)) {
        stuck |= take_out(http, chunk, folder, &mut stayed)?;
    }
    if stuck {
        return Err(protocol(
            "Gmail cannot take a message out of All Mail, Sent or Drafts while another folder holds it",
        ));
    }
    Ok(stayed)
}

/// [`destroy`] for a few messages, by the labels each has now. Says whether
/// one of them cannot leave `folder`.
fn take_out(
    http: &Http,
    ids: &[&str],
    folder: &str,
    stayed: &mut Vec<String>,
) -> Result<bool, RemoteError> {
    let mut stuck = false;
    let mut doomed = Vec::new();
    let mut groups = Modifications::new();
    for (&id, current) in ids.iter().zip(labels(http, ids)?) {
        let Some(current) = current else { continue };
        let here = if folder == ALL {
            !current.has(SPAM) && !current.has(TRASH)
        } else {
            current.has(folder)
        };
        if !here {
            stayed.push(id.to_owned());
            continue;
        }
        let elsewhere = !hidden(folder)
            && current
                .label_ids
                .iter()
                .any(|label| label != folder && is_folder(label));
        if !elsewhere {
            doomed.push(id);
        } else if matches!(folder, ALL | SENT | DRAFT) {
            stuck = true;
        } else {
            change(&mut groups, id, Vec::new(), vec![folder.to_owned()]);
            stayed.push(id.to_owned());
        }
    }
    modify(http, groups)?;
    if !doomed.is_empty() {
        erase(http, &doomed)?;
    }
    Ok(stuck)
}

fn erase(http: &Http, ids: &[&str]) -> Result<(), RemoteError> {
    let mut drafts = draft_index(http, ids.iter().copied())?;
    let mut messages = Vec::new();
    for &id in ids {
        if let Some(draft) = drafts.remove(id) {
            http.delete_optional(&format!("/drafts/{}", segment(&draft.id)))?;
        } else {
            messages.push(id);
        }
    }
    for ids in messages.chunks(BATCH_SIZE) {
        // Unlike trash, batchDelete is permanent and tolerates already-gone IDs.
        http.post_empty("/messages/batchDelete", &json!({"ids": ids}))?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessageId {
    id: String,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    label_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Draft {
    id: String,
    message: MessageId,
}

fn draft_index<'a>(
    http: &Http,
    ids: impl IntoIterator<Item = &'a str>,
) -> Result<HashMap<String, Draft>, RemoteError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Page {
        #[serde(default)]
        drafts: Vec<Draft>,
        next_page_token: Option<String>,
    }
    let ids: std::collections::HashSet<_> = ids.into_iter().collect();
    let mut found = HashMap::new();
    let mut path = "/drafts?maxResults=500".to_owned();
    while found.len() < ids.len() {
        let page: Page = http.get(&path)?;
        for draft in page.drafts {
            if ids.contains(draft.message.id.as_str()) {
                found.insert(draft.message.id.clone(), draft);
            }
        }
        let Some(token) = page.next_page_token else {
            break;
        };
        path = format!("/drafts?maxResults=500&pageToken={}", segment(&token));
    }
    Ok(found)
}

fn draft_message(draft: &Draft) -> serde_json::Value {
    match &draft.message.thread_id {
        Some(thread) => json!({"threadId":thread}),
        None => json!({}),
    }
}

fn update_draft(http: &Http, draft: &Draft, raw: &[u8]) -> Result<Option<Draft>, RemoteError> {
    upload(
        http,
        Method::PUT,
        &format!("/drafts/{}", segment(&draft.id)),
        &json!({"message": draft_message(draft)}),
        raw,
    )
}

pub(crate) fn append_replacing(
    http: &Http,
    folder: &str,
    raw: &[u8],
    flags: MessageFlags,
    received: Option<i64>,
    replaces: &str,
) -> Result<(String, bool), RemoteError> {
    if folder == DRAFT
        && let Some(draft) = draft_index(http, [replaces])?.remove(replaces)
        && let Some(updated) = update_draft(http, &draft, raw)?
    {
        return Ok((updated.message.id, true));
    }
    append(http, folder, raw, flags, received).map(|id| (id, false))
}

/// Stores a message so that it is dated like mail that arrived. Gmail's
/// internal date is the message's `Date` header when `received` says the
/// message came from somewhere else, and the time of the store otherwise;
/// the API takes no other instant. Other folders get `messages.import`, with
/// Gmail's spam filter told to leave the message where it was put. Sent gets
/// `messages.insert`, which is what applies the SENT label to a message from
/// this account; one from somebody else is refused before it is uploaded.
pub(crate) fn append(
    http: &Http,
    folder: &str,
    raw: &[u8],
    flags: MessageFlags,
    received: Option<i64>,
) -> Result<String, RemoteError> {
    if flags.draft && folder != DRAFT {
        return Err(protocol("Gmail drafts can only be appended to Drafts"));
    }
    if folder == DRAFT {
        return upload::<Draft>(http, Method::POST, "/drafts", &json!({"message":{}}), raw)?
            .map(|draft| draft.message.id)
            .ok_or_else(|| protocol("Gmail draft upload endpoint was not found"));
    }
    let mut label_ids = Vec::with_capacity(3);
    if !matches!(folder, ALL | SENT) {
        label_ids.push(folder);
    }
    label_ids.extend(
        flag_labels(flags)
            .into_iter()
            .filter_map(|(label, on)| on.then_some(label)),
    );
    let source = if received.is_some() {
        "dateHeader"
    } else {
        "receivedTime"
    };
    let path = if folder == SENT {
        format!("/messages?internalDateSource={source}")
    } else {
        format!("/messages/import?internalDateSource={source}&neverMarkSpam=true")
    };
    if folder == SENT && is_foreign(http, raw)? {
        return Err(protocol("Gmail keeps only this account's mail in Sent"));
    }
    let new = folder == SENT && is_new(http, raw);
    let message: MessageId = upload(
        http,
        Method::POST,
        &path,
        &json!({"labelIds":label_ids}),
        raw,
    )?
    .ok_or_else(|| protocol("Gmail message upload endpoint was not found"))?;
    // Gmail applies SENT itself when an inserted message is from this account.
    if folder == SENT && !message.label_ids.iter().any(|id| id == SENT) {
        if new
            && let Err(error) = http.delete_optional(&format!("/messages/{}", segment(&message.id)))
        {
            log::warn!("Gmail: a message refused by Sent stays in All Mail: {error}");
        }
        return Err(protocol("Gmail did not place the message in Sent"));
    }
    Ok(message.id)
}

/// Whether `raw` is known to be from none of the account's send-as addresses.
/// Without a `From`, or when Gmail does not tell the addresses, that stays
/// open, and what Gmail makes of the message decides.
fn is_foreign(http: &Http, raw: &[u8]) -> Result<bool, RemoteError> {
    let Some(message) = MessageParser::new().parse_headers(raw) else {
        return Ok(false);
    };
    let senders: Vec<&str> = message
        .from()
        .into_iter()
        .flat_map(|from| from.mailboxes())
        .filter_map(|sender| sender.address())
        .collect();
    if senders.is_empty() {
        return Ok(false);
    }
    let own = match crate::server_identities(http) {
        Ok(own) => own,
        Err(error) if error.is_refusal() => return Ok(false),
        Err(error) => return Err(nothing_sent(error)),
    };
    Ok(!senders.iter().any(|sender| {
        own.iter()
            .any(|own| may_be_same_sender(sender, own.address.as_str()))
    }))
}

/// Whether Gmail may take both addresses for one sender. Dots and a `+tag`
/// do not count, whatever the domain: a message let through by mistake is
/// still cleaned up, one refused by mistake is not stored at all.
fn may_be_same_sender(left: &str, right: &str) -> bool {
    fn plain(address: &str) -> Option<String> {
        let (local, domain) = address.rsplit_once('@')?;
        let name = local.split_once('+').map_or(local, |(name, _)| name);
        Some(format!("{}@{domain}", name.replace('.', "")))
    }
    match (plain(left), plain(right)) {
        (Some(left), Some(right)) => crate::same_mailbox(&left, &right),
        _ => false,
    }
}

/// Whether the account is known not to have `raw` yet. Gmail does not store a
/// message twice: it answers with the one it has, which is not ours to delete.
fn is_new(http: &Http, raw: &[u8]) -> bool {
    MessageParser::new()
        .parse_headers(raw)
        .and_then(|message| message.message_id().map(str::to_owned))
        .filter(|id| !id.contains(char::is_whitespace))
        .is_some_and(|id| matches!(sync::has_message(http, &id), Ok(false)))
}

// Only bare addresses that can be written verbatim into a new header are accepted.
fn safe_address(address: &str) -> bool {
    address.len() <= 254
        && address.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && !domain.is_empty() && !domain.contains('@')
        })
        && !address.chars().any(|ch| {
            ch.is_control()
                || ch.is_whitespace()
                || matches!(
                    ch,
                    '(' | ')' | '<' | '>' | '[' | ']' | ':' | ';' | '\\' | ',' | '"'
                )
        })
}

fn bcc_range(header: Header<'_>) -> Result<std::ops::Range<usize>, RemoteError> {
    let invalid = |_| protocol("invalid Gmail Bcc header offset");
    Ok(usize::try_from(header.offset_field()).map_err(invalid)?
        ..usize::try_from(header.offset_end()).map_err(invalid)?)
}

/// Gmail takes recipients from the MIME headers. Keep visible recipients and
/// replace the Bcc field only when there are envelope recipients to add.
fn with_bcc<'a>(raw: &'a [u8], envelope: &Envelope) -> Result<Cow<'a, [u8]>, RemoteError> {
    if envelope.recipients.is_empty() {
        return Err(protocol("Gmail submission has no recipients"));
    }
    let mut recipients = HashMap::with_capacity(envelope.recipients.len());
    for address in &envelope.recipients {
        if !safe_address(address) {
            return Err(protocol("invalid Gmail envelope recipient address"));
        }
        // The tuple records whether a recipient is visible and whether the
        // message already addresses them, independently of field order.
        recipients
            .entry(address.to_lowercase())
            .or_insert((false, false));
    }
    let message = MessageParser::new()
        .parse_headers(raw)
        .ok_or_else(|| protocol("Gmail submission has invalid message headers"))?;
    let mut to = false;
    let mut cc = false;
    let mut bcc = None;
    for header in message.headers() {
        let blind = match header.name() {
            HeaderName::To if !to => {
                to = true;
                false
            }
            HeaderName::Cc if !cc => {
                cc = true;
                false
            }
            HeaderName::Bcc if bcc.is_none() => {
                bcc = Some(bcc_range(header)?);
                true
            }
            HeaderName::To | HeaderName::Cc | HeaderName::Bcc => {
                return Err(protocol("Gmail submission has duplicate recipient headers"));
            }
            HeaderName::ResentTo | HeaderName::ResentCc | HeaderName::ResentBcc => {
                return Err(protocol(
                    "Gmail submission cannot preserve Resent recipients",
                ));
            }
            _ => continue,
        };
        let value = header.value();
        let Some(addresses) = value.as_address() else {
            if blind && header.raw_value().iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            return Err(protocol("Gmail submission has an invalid recipient header"));
        };
        for mailbox in addresses.mailboxes() {
            let (visible, addressed) = mailbox
                .address()
                .and_then(|address| recipients.get_mut(&address.to_lowercase()))
                .ok_or_else(|| protocol("Gmail recipient headers do not match the envelope"))?;
            *visible |= !blind;
            *addressed = true;
        }
    }
    if recipients.values().all(|&(_, addressed)| addressed) {
        return Ok(Cow::Borrowed(raw));
    }
    let range = bcc.unwrap_or(0..0);
    let before = raw
        .get(..range.start)
        .ok_or_else(|| protocol("invalid Gmail Bcc header offset"))?;
    let after = raw
        .get(range.end..)
        .ok_or_else(|| protocol("invalid Gmail Bcc header offset"))?;
    let header_capacity = 7 + envelope
        .recipients
        .iter()
        .map(|address| address.len() + 4)
        .sum::<usize>();
    let mut result = Vec::with_capacity(before.len() + header_capacity + after.len());
    result.extend_from_slice(before);
    let mut separator: &[u8] = b"Bcc: ";
    for address in &envelope.recipients {
        if recipients
            .remove(&address.to_lowercase())
            .is_some_and(|(visible, _)| !visible)
        {
            result.extend_from_slice(separator);
            result.extend_from_slice(address.as_bytes());
            separator = b",\r\n ";
        }
    }
    result.extend_from_slice(b"\r\n");
    result.extend_from_slice(after);
    Ok(Cow::Owned(result))
}

/// Sends `raw`; true when it replaced the draft `replaces`. Only
/// [`RemoteErrorKind::Unreachable`] leaves it open whether Gmail has the
/// message.
pub(crate) fn submit(
    http: &Http,
    raw: &[u8],
    envelope: &Envelope,
    replaces: Option<&str>,
) -> Result<bool, RemoteError> {
    if envelope.dsn.is_some() {
        return Err(unsupported(
            "Gmail submission cannot request delivery status notifications",
        ));
    }
    let raw = with_bcc(raw, envelope)?;
    let draft = match replaces {
        Some(replaces) => draft_index(http, [replaces])
            .map_err(nothing_sent)?
            .remove(replaces),
        None => None,
    };
    if let Some(draft) = draft
        && upload::<MessageId>(
            http,
            Method::POST,
            "/drafts/send",
            &json!({"id":draft.id,"message":draft_message(&draft)}),
            &raw,
        )?
        .is_some()
    {
        return Ok(true);
    }
    upload::<MessageId>(http, Method::POST, "/messages/send", &json!({}), &raw)?
        .ok_or_else(|| protocol("Gmail send upload endpoint was not found"))?;
    Ok(false)
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::RemoteErrorKind;

    use super::*;
    use crate::tests::{Wire, batch_wire, json_wire, serve, serve_checked, serve_wire, wire};

    fn media(
        method: &str,
        path: &str,
        metadata: serde_json::Value,
        raw: &'static [u8],
        status: u16,
        reply: serde_json::Value,
    ) -> Wire {
        wire(
            method,
            &format!(
                "/upload/gmail/v1/users/me{path}{}uploadType=multipart",
                if path.contains('?') { '&' } else { '?' }
            ),
            status,
            "Content-Type: application/json\r\n",
            reply.to_string(),
            move |headers, body| {
                assert!(headers.contains("multipart/related"));
                let (prefix, part) = std::str::from_utf8(body)
                    .unwrap()
                    .split_once("Content-Type: message/rfc822\r\n\r\n")
                    .unwrap();
                let actual: serde_json::Value =
                    serde_json::from_str(prefix.lines().nth(3).unwrap()).unwrap();
                assert_eq!(actual, metadata);
                assert!(part.as_bytes().starts_with(raw));
            },
        )
    }

    const RAW: &[u8] = b"From: me@example.org\r\nTo: team: Ann <ann@example.org>;\r\nCc: cc@example.org\r\nSubject: hi\r\n\r\nBcc: body content\r\n";

    fn envelope(recipients: &[&str]) -> Envelope {
        Envelope::new(
            "me@example.org",
            recipients.iter().map(|&r| r.to_owned()).collect(),
        )
    }

    #[test]
    fn merges_an_existing_folded_bcc_without_changing_other_headers_or_body() {
        let raw = b"From: me@example.org\r\nTo: Ann <ann@example.org>\r\nbCc: First\r\n <old@example.org>\r\nSubject: hi\r\n\r\nBcc: body content\r\n";
        let envelope = envelope(&[
            "ANN@example.org",
            "old@example.org",
            "new@example.org",
            "NEW@example.org",
        ]);
        let result = with_bcc(raw, &envelope).unwrap();
        assert_eq!(result.as_ref(), b"From: me@example.org\r\nTo: Ann <ann@example.org>\r\nBcc: old@example.org,\r\n new@example.org\r\nSubject: hi\r\n\r\nBcc: body content\r\n");
    }

    #[test]
    fn refuses_unsafe_or_unexpected_envelope_recipients() {
        for injection in [
            "p@example.org\r\nCc: evil@example.org",
            "p@example.org,evil@example.org",
            "p(wrong)@example.org",
        ] {
            assert!(
                with_bcc(
                    RAW,
                    &envelope(&["ann@example.org", "cc@example.org", injection])
                )
                .is_err()
            );
        }
        assert!(with_bcc(RAW, &envelope(&["ann@example.org"])).is_err());
    }

    #[test]
    fn submits_blind_recipient_once_when_google_response_is_ambiguous() {
        let expected = b"Bcc: blind@example.org\r\nFrom: me@example.org\r\nTo: team: Ann <ann@example.org>;\r\nCc: cc@example.org\r\nSubject: hi\r\n\r\nBcc: body content\r\n";
        let (http, server) = serve_wire(vec![media(
            "POST",
            "/messages/send",
            json!({}),
            expected,
            503,
            json!({}),
        )]);
        let error = submit(
            &http,
            RAW,
            &envelope(&["ann@example.org", "CC@example.org", "blind@example.org"]),
            None,
        )
        .unwrap_err();
        server.join().unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    }

    #[test]
    fn a_failed_draft_lookup_says_that_nothing_was_sent() {
        // The script ends after the lookup: a send would find no server.
        let (http, server) = serve_wire(vec![wire(
            "GET",
            "/drafts?maxResults=500",
            503,
            "Retry-After: 7\r\n",
            String::new(),
            |_, _| {},
        )]);
        let error = submit(
            &http,
            RAW,
            &envelope(&["ann@example.org", "cc@example.org"]),
            Some("m1"),
        )
        .unwrap_err();
        server.join().unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Deferred);
        assert_eq!(error.retry_after, Some(std::time::Duration::from_secs(7)));
    }

    #[test]
    fn a_draft_send_without_a_clear_answer_stays_unconfirmed() {
        let (http, server) = serve_wire(vec![
            json_wire(
                "GET",
                "/drafts?maxResults=500",
                200,
                json!({"drafts":[{"id":"d1","message":{"id":"m1","threadId":"t1"}}]}),
            ),
            media(
                "POST",
                "/drafts/send",
                json!({"id":"d1","message":{"threadId":"t1"}}),
                RAW,
                503,
                json!({}),
            ),
        ]);
        let error = submit(
            &http,
            RAW,
            &envelope(&["ann@example.org", "cc@example.org"]),
            Some("m1"),
        )
        .unwrap_err();
        server.join().unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    }

    #[test]
    fn archiving_removes_only_inbox_and_keeps_message_id() {
        let (http, server) = serve_checked(vec![
            (
                "GET",
                "/messages/m1?format=minimal",
                None,
                200,
                json!({"labelIds": ["INBOX", "IMPORTANT", "Label_1"]}),
            ),
            (
                "POST",
                "/messages/batchModify",
                Some(json!({"ids":["m1"],"addLabelIds": [], "removeLabelIds": ["INBOX"]})),
                204,
                json!({}),
            ),
        ]);
        let pairs = move_items(&http, &["m1".into()], "INBOX", ALL).unwrap();
        server.join().unwrap();
        assert_eq!(pairs, [("m1".to_owned(), "m1".to_owned())]);
    }

    #[test]
    fn marking_read_removes_only_unread_in_batches_of_a_thousand() {
        let ids: Vec<String> = (0..1001).map(|n| format!("m{n}")).collect();
        let (http, server) = serve_checked(vec![
            (
                "POST",
                "/messages/batchModify",
                Some(
                    json!({"ids": ids.get(..1000), "addLabelIds": [], "removeLabelIds": ["UNREAD"]}),
                ),
                204,
                json!({}),
            ),
            (
                "POST",
                "/messages/batchModify",
                Some(
                    json!({"ids": ids.get(1000..), "addLabelIds": [], "removeLabelIds": ["UNREAD"]}),
                ),
                204,
                json!({}),
            ),
        ]);
        mark_read(&http, &ids).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn updates_only_owned_keywords_and_flags_and_keeps_labels_not_explicitly_removed() {
        let (http, server) = serve_wire(vec![
            batch_wire(
                "GET",
                &[
                    (
                        "/messages/m1?format=minimal",
                        200,
                        json!({"labelIds":["UNREAD","INBOX","Label_1","IMPORTANT"]}),
                    ),
                    (
                        "/messages/m2?format=minimal",
                        200,
                        json!({"labelIds":["DRAFT"]}),
                    ),
                ],
            ),
            wire(
                "POST",
                "/messages/batchModify",
                204,
                "",
                String::new(),
                |_, body| {
                    assert_eq!(
                        serde_json::from_slice::<serde_json::Value>(body).unwrap(),
                        json!({"ids":["m1"],"addLabelIds":["STARRED","CATEGORY_PERSONAL"],"removeLabelIds":["UNREAD","IMPORTANT"]})
                    );
                },
            ),
        ]);
        let flags = MessageFlags {
            seen: true,
            flagged: true,
            ..MessageFlags::default()
        };
        let labels = set_flags(
            &http,
            &[
                edit(
                    "m1",
                    flags,
                    flags,
                    &["CATEGORY_PERSONAL", "SENT"],
                    &["IMPORTANT"],
                ),
                edit("m2", flags, flags, &[], &[]),
            ],
        )
        .unwrap();
        assert!(labels.is_none());
        server.join().unwrap();
    }

    fn edit(
        id: &str,
        flags: MessageFlags,
        edited: MessageFlags,
        added: &[&str],
        removed: &[&str],
    ) -> RemoteEdit {
        let words = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();
        RemoteEdit {
            id: id.to_owned(),
            flags,
            edits: fluxmail_engine::FlagEdits {
                flags: edited,
                added: words(added),
                removed: words(removed),
                unsure: false,
            },
        }
    }

    #[test]
    fn labels_changed_elsewhere_survive_an_edit_of_another_flag() {
        // Read and marked important in Gmail since the last sync; starred here.
        let (http, server) = serve_wire(vec![
            json_wire(
                "GET",
                "/messages/m1?format=minimal",
                200,
                json!({"labelIds":["INBOX","IMPORTANT","Label_1"]}),
            ),
            wire(
                "POST",
                "/messages/batchModify",
                204,
                "",
                String::new(),
                |_, body| {
                    assert_eq!(
                        serde_json::from_slice::<serde_json::Value>(body).unwrap(),
                        json!({"ids":["m1"],"addLabelIds":["STARRED"],"removeLabelIds":[]})
                    );
                },
            ),
        ]);
        let starred = MessageFlags {
            flagged: true,
            ..MessageFlags::default()
        };
        set_flags(&http, &[edit("m1", starred, starred, &[], &[])]).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn removes_only_explicitly_cleared_user_labels_and_never_mirrors_control_keywords() {
        let (http, server) = serve_wire(vec![
            json_wire(
                "GET",
                "/messages/m1?format=minimal",
                200,
                json!({"labelIds":["UNREAD","Label_1","Label_9"]}),
            ),
            json_wire(
                "GET",
                "/labels",
                200,
                json!({"labels":[
                    {"id":"Label_1","name":"Work","type":"user"},
                    {"id":"Label_9","name":"Other","type":"user"}
                ]}),
            ),
            wire(
                "POST",
                "/messages/batchModify",
                204,
                "",
                String::new(),
                |_, body| {
                    assert_eq!(
                        serde_json::from_slice::<serde_json::Value>(body).unwrap(),
                        json!({"ids":["m1"],"addLabelIds":["IMPORTANT","CATEGORY_PERSONAL"],"removeLabelIds":["Label_1"]})
                    );
                },
            ),
        ]);
        let labels = set_flags(
            &http,
            &[edit(
                "m1",
                MessageFlags::default(),
                MessageFlags::default(),
                &[
                    "CATEGORY_PERSONAL",
                    "$Junk",
                    "$NotJunk",
                    "$MDNSent",
                    "IMPORTANT",
                ],
                &["Work", "$Phishing"],
            )],
        )
        .unwrap();
        assert!(labels.is_some_and(|known| !known.is_empty()));
        server.join().unwrap();
    }

    #[test]
    fn reuses_a_user_label_created_concurrently_after_a_conflict() {
        let (http, server) = serve_wire(vec![
            json_wire(
                "GET",
                "/messages/m1?format=minimal",
                200,
                json!({"labelIds":["UNREAD","Label_1"]}),
            ),
            json_wire(
                "GET",
                "/labels",
                200,
                json!({"labels":[{"id":"Label_1","name":"Work","type":"user"}]}),
            ),
            wire("POST", "/labels", 409, "", String::new(), |_, body| {
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(body).unwrap(),
                    json!({"name":"Brand New"})
                );
            }),
            json_wire(
                "GET",
                "/labels",
                200,
                json!({"labels":[
                    {"id":"Label_1","name":"Work","type":"user"},
                    {"id":"Label_2","name":"Brand New","type":"user"}
                ]}),
            ),
            wire(
                "POST",
                "/messages/batchModify",
                204,
                "",
                String::new(),
                |_, body| {
                    assert_eq!(
                        serde_json::from_slice::<serde_json::Value>(body).unwrap(),
                        json!({"ids":["m1"],"addLabelIds":["CATEGORY_PERSONAL","Label_2"],"removeLabelIds":[]})
                    );
                },
            ),
        ]);
        let labels = set_flags(
            &http,
            &[edit(
                "m1",
                MessageFlags::default(),
                MessageFlags::default(),
                &["CATEGORY_PERSONAL", "Brand New"],
                &[],
            )],
        )
        .unwrap();
        assert_eq!(
            labels.unwrap().get("Label_2").map(String::as_str),
            Some("Brand New")
        );
        server.join().unwrap();
    }

    #[test]
    fn creates_replaces_sends_and_deletes_using_draft_resource_ids() {
        let draft = |message| json!({"id":"d1","message":{"id":message,"threadId":"t1"}});
        let list = |message| {
            json_wire(
                "GET",
                "/drafts?maxResults=500",
                200,
                json!({"drafts":[draft(message)]}),
            )
        };
        let update = |reply| {
            media(
                "PUT",
                "/drafts/d1",
                json!({"message":{"threadId":"t1"}}),
                RAW,
                200,
                reply,
            )
        };
        let (http, server) = serve_wire(vec![
            media(
                "POST",
                "/drafts",
                json!({"message":{}}),
                RAW,
                200,
                draft("m1"),
            ),
            list("m1"),
            update(draft("m2")),
            list("m2"),
            media(
                "POST",
                "/drafts/send",
                json!({"id":"d1","message":{"threadId":"t1"}}),
                RAW,
                200,
                json!({"id":"sent"}),
            ),
            json_wire(
                "GET",
                "/messages/other?format=minimal",
                200,
                json!({"labelIds":["DRAFT"]}),
            ),
            list("other"),
            json_wire("DELETE", "/drafts/d1", 204, json!(null)),
        ]);
        let flags = MessageFlags {
            seen: true,
            flagged: true,
            draft: true,
            ..MessageFlags::default()
        };
        let id = append(&http, DRAFT, RAW, flags, None).unwrap();
        let (id, replaced) = append_replacing(&http, DRAFT, RAW, flags, None, &id).unwrap();
        assert!(replaced);
        assert_eq!(id, "m2");
        assert!(
            submit(
                &http,
                RAW,
                &envelope(&["ann@example.org", "cc@example.org"]),
                Some(&id)
            )
            .unwrap()
        );
        destroy(&http, &["other".into()], DRAFT).unwrap();
        server.join().unwrap();
    }

    /// A request that sends `expected` and is answered without a body.
    fn posts(path: &str, expected: serde_json::Value) -> crate::tests::Wire {
        wire("POST", path, 204, "", String::new(), move |_, body| {
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(body).unwrap(),
                expected
            );
        })
    }

    fn no_drafts() -> crate::tests::Wire {
        json_wire("GET", "/drafts?maxResults=500", 200, json!({}))
    }

    #[test]
    fn a_message_is_deleted_only_from_the_last_folder_that_shows_it() {
        let labeled = |labels: serde_json::Value| {
            json_wire(
                "GET",
                "/messages/m1?format=minimal",
                200,
                json!({ "labelIds": labels }),
            )
        };
        let (http, server) = serve_wire(vec![
            // Copied to Label_1: it only leaves the inbox.
            labeled(json!(["INBOX", "UNREAD", "Label_1"])),
            posts(
                "/messages/batchModify",
                json!({"ids":["m1"],"addLabelIds":[],"removeLabelIds":["INBOX"]}),
            ),
            // Another client took it out of the inbox already.
            labeled(json!(["Label_1"])),
            // Sent is no label to take off.
            labeled(json!(["SENT", "Label_1"])),
            // Trash hides it from Label_1.
            labeled(json!(["TRASH", "Label_1"])),
            no_drafts(),
            posts("/messages/batchDelete", json!({"ids":["m1"]})),
            // No other folder has it.
            labeled(json!(["INBOX", "STARRED", "CATEGORY_UPDATES"])),
            no_drafts(),
            posts("/messages/batchDelete", json!({"ids":["m1"]})),
        ]);
        let ids = ["m1".to_owned()];
        assert_eq!(destroy(&http, &ids, "INBOX").unwrap(), ids);
        assert_eq!(destroy(&http, &ids, "INBOX").unwrap(), ids);
        assert!(destroy(&http, &ids, SENT).unwrap_err().is_refusal());
        assert!(destroy(&http, &ids, TRASH).unwrap().is_empty());
        assert!(destroy(&http, &ids, "INBOX").unwrap().is_empty());
        server.join().unwrap();
    }

    #[test]
    fn emptying_a_folder_spares_what_left_it_or_is_in_another() {
        let ids: Vec<String> = (0..=FEW).map(|n| format!("m{n:02}")).collect();
        let (moved, held) = ids.split_first().unwrap();
        let (shared, alone) = held.split_first().unwrap();
        let listed: Vec<_> = held
            .iter()
            .map(|id| json!({"id":id,"threadId":id}))
            .collect();
        let list = |folder: &str, hidden: bool| {
            json_wire(
                "GET",
                &format!("/messages?includeSpamTrash={hidden}&labelIds={folder}&maxResults=500"),
                200,
                json!({ "messages": listed }),
            )
        };
        let paths: Vec<_> = held
            .iter()
            .map(|id| format!("/messages/{id}?format=minimal"))
            .collect();
        let parts: Vec<_> = paths
            .iter()
            .enumerate()
            .map(|(index, path)| {
                let labels = if index == 0 {
                    json!(["Label_1", "INBOX"])
                } else {
                    json!(["Label_1"])
                };
                (path.as_str(), 200, json!({ "labelIds": labels }))
            })
            .collect();
        let (http, server) = serve_wire(vec![
            list("TRASH", true),
            no_drafts(),
            posts("/messages/batchDelete", json!({ "ids": held })),
            list("Label_1", false),
            batch_wire("GET", &parts),
            posts(
                "/messages/batchModify",
                json!({"ids":[shared],"addLabelIds":[],"removeLabelIds":["Label_1"]}),
            ),
            no_drafts(),
            posts("/messages/batchDelete", json!({ "ids": alone })),
        ]);
        assert_eq!(
            destroy(&http, &ids, TRASH).unwrap(),
            std::slice::from_ref(moved)
        );
        assert_eq!(
            destroy(&http, &ids, "Label_1").unwrap(),
            [moved.clone(), shared.clone()]
        );
        server.join().unwrap();
    }

    #[test]
    fn imported_mail_is_dated_by_its_header_and_kept_out_of_spam() {
        let labels = json!({"labelIds":["INBOX","UNREAD"]});
        let (http, server) = serve_wire(vec![
            media(
                "POST",
                "/messages/import?internalDateSource=dateHeader&neverMarkSpam=true",
                labels.clone(),
                RAW,
                200,
                json!({"id":"m9","labelIds":["INBOX","UNREAD"]}),
            ),
            media(
                "POST",
                "/messages/import?internalDateSource=receivedTime&neverMarkSpam=true",
                labels,
                RAW,
                200,
                json!({"id":"m10","labelIds":["INBOX","UNREAD"]}),
            ),
        ]);
        let came = append(
            &http,
            "INBOX",
            RAW,
            MessageFlags::default(),
            Some(1_700_000_000),
        );
        assert_eq!(came.unwrap(), "m9");
        let made = append(&http, "INBOX", RAW, MessageFlags::default(), None);
        assert_eq!(made.unwrap(), "m10");
        server.join().unwrap();
    }

    #[test]
    fn a_copy_for_sent_is_inserted_so_that_gmail_labels_it_sent() {
        let (http, server) = serve_wire(vec![
            send_as("me@example.org"),
            media(
                "POST",
                "/messages?internalDateSource=receivedTime",
                json!({"labelIds":[]}),
                RAW,
                200,
                json!({"id":"s1","labelIds":["SENT"]}),
            ),
        ]);
        let seen = MessageFlags {
            seen: true,
            ..MessageFlags::default()
        };
        assert_eq!(append(&http, SENT, RAW, seen, None).unwrap(), "s1");
        server.join().unwrap();
    }

    /// The request for the account's send-as addresses, of which it has one.
    fn send_as(address: &str) -> Wire {
        json_wire(
            "GET",
            "/settings/sendAs",
            200,
            json!({"sendAs":[{"sendAsEmail":address}]}),
        )
    }

    #[test]
    fn a_message_from_somebody_else_is_refused_for_sent_before_it_is_uploaded() {
        const FOREIGN: &[u8] = b"From: ann@example.org\r\nSubject: hi\r\n\r\nbody\r\n";
        // Nothing but the addresses is asked for.
        let (http, server) = serve_wire(vec![send_as("me@example.org")]);
        let error = append(
            &http,
            SENT,
            FOREIGN,
            MessageFlags::default(),
            Some(1_700_000_000),
        )
        .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        server.join().unwrap();
    }

    #[test]
    fn spellings_gmail_delivers_to_one_mailbox_are_one_sender() {
        assert!(may_be_same_sender(
            "A.da+list@googlemail.com",
            "ada@gmail.com"
        ));
        assert!(!may_be_same_sender("ann@gmail.com", "ada@gmail.com"));
        assert!(!may_be_same_sender("ada@example.org", "ada@gmail.com"));
    }

    #[test]
    fn a_message_sent_does_not_take_is_deleted_unless_gmail_had_it_before() {
        const FOREIGN: &[u8] =
            b"From: ann@example.org\r\nMessage-ID: <f1@example.org>\r\nSubject: hi\r\n\r\nbody\r\n";
        for (known, deletion) in [
            (json!({}), Some(204)),
            (json!({}), Some(503)),
            (json!({"messages":[{"id":"f1","threadId":"t1"}]}), None),
        ] {
            let mut steps = vec![
                // Gmail may still not take an address it lists for its own.
                send_as("ann@example.org"),
                json_wire(
                    "GET",
                    "/messages?includeSpamTrash=true&q=rfc822msgid%3Af1%40example.org&maxResults=1",
                    200,
                    known,
                ),
                media(
                    "POST",
                    "/messages?internalDateSource=dateHeader",
                    json!({"labelIds":[]}),
                    FOREIGN,
                    200,
                    json!({"id":"f1","labelIds":[]}),
                ),
            ];
            steps.extend(
                deletion.map(|status| json_wire("DELETE", "/messages/f1", status, json!({}))),
            );
            let (http, server) = serve_wire(steps);
            let seen = MessageFlags {
                seen: true,
                ..MessageFlags::default()
            };
            let error = append(&http, SENT, FOREIGN, seen, Some(1_700_000_000)).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol);
            server.join().unwrap();
        }
    }

    #[test]
    fn a_replacing_append_outside_drafts_imports_with_its_date() {
        // Only drafts are replaced in place: nothing is looked up.
        let (http, server) = serve_wire(vec![media(
            "POST",
            "/messages/import?internalDateSource=dateHeader&neverMarkSpam=true",
            json!({"labelIds":["INBOX"]}),
            RAW,
            200,
            json!({"id":"m11","labelIds":["INBOX"]}),
        )]);
        let seen = MessageFlags {
            seen: true,
            ..MessageFlags::default()
        };
        let (id, replaced) =
            append_replacing(&http, "INBOX", RAW, seen, Some(1_700_000_000), "m1").unwrap();
        assert_eq!((id.as_str(), replaced), ("m11", false));
        server.join().unwrap();
    }

    #[test]
    fn copies_under_a_second_label_without_removing_first_label() {
        let (http, server) = serve_checked(vec![
            (
                "GET",
                "/messages/m1?format=minimal",
                None,
                200,
                json!({"labelIds": ["Label_1", "STARRED"]}),
            ),
            (
                "POST",
                "/messages/batchModify",
                Some(json!({"ids":["m1"],"addLabelIds": ["Label_2"], "removeLabelIds": []})),
                204,
                json!({}),
            ),
        ]);
        assert_eq!(
            copy_items(&http, &["m1".into()], "Label_2").unwrap(),
            [("m1".to_owned(), "m1".to_owned())]
        );
        server.join().unwrap();
    }

    #[test]
    fn cannot_manually_add_the_sent_label() {
        let (http, server) = serve(vec![(
            "GET",
            "/messages/m1?format=minimal",
            200,
            json!({"labelIds": ["INBOX"]}),
        )]);
        let error = move_items(&http, &["m1".into()], "INBOX", SENT).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        server.join().unwrap();
    }
    #[test]
    fn sent_message_moves_to_trash_with_its_protected_label_intact() {
        let (http, server) = serve_wire(vec![
            json_wire(
                "GET",
                "/messages/m1?format=minimal",
                200,
                json!({"labelIds":["SENT","Label_7"]}),
            ),
            batch_wire("POST", &[("/messages/m1/trash", 200, json!({}))]),
            json_wire(
                "GET",
                "/messages/m1?format=minimal",
                200,
                json!({"labelIds":["TRASH","SENT","Label_7"]}),
            ),
            batch_wire("POST", &[("/messages/m1/untrash", 200, json!({}))]),
        ]);
        assert_eq!(
            move_items(&http, &["m1".into()], SENT, TRASH).unwrap(),
            [("m1".to_owned(), "m1".to_owned())],
        );
        assert_eq!(
            move_items(&http, &["m1".into()], TRASH, SENT).unwrap(),
            [("m1".into(), "m1".into())]
        );
        server.join().unwrap();
    }

    #[test]
    fn draft_moves_to_trash_and_back_but_not_to_spam() {
        let (http, server) = serve_wire(vec![
            json_wire(
                "GET",
                "/messages/m1?format=minimal",
                200,
                json!({"labelIds":["DRAFT"]}),
            ),
            batch_wire("POST", &[("/messages/m1/trash", 200, json!({}))]),
            json_wire(
                "GET",
                "/messages/m1?format=minimal",
                200,
                json!({"labelIds":["DRAFT","TRASH"]}),
            ),
            batch_wire("POST", &[("/messages/m1/untrash", 200, json!({}))]),
            json_wire(
                "GET",
                "/messages/m1?format=minimal",
                200,
                json!({"labelIds":["DRAFT"]}),
            ),
        ]);
        assert_eq!(
            move_items(&http, &["m1".into()], DRAFT, TRASH).unwrap(),
            [("m1".to_owned(), "m1".to_owned())],
        );
        assert_eq!(
            move_items(&http, &["m1".into()], TRASH, DRAFT).unwrap(),
            [("m1".to_owned(), "m1".to_owned())],
        );
        let error = move_items(&http, &["m1".into()], DRAFT, SPAM).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        server.join().unwrap();
    }
}
