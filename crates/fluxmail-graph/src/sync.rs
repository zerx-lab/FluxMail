//! Reading messages: delta sync, paging back in time, search and downloads.
//!
//! A folder's checkpoint contains Graph's own `@odata.nextLink` or
//! `@odata.deltaLink` without its origin, what that delta covers and the
//! history boundary. Graph builds the query options of the first delta
//! request into those links.
//!
//! A delta cannot expand extended properties, so the size, the reply state
//! and the threading headers of the messages it names are read in batches.
//!
//! A first sync cannot ask a delta for "the newest N": a delta walks the
//! whole folder, which for a large one is thousands of pages. Instead the
//! newest N are found by a plain listing of their timestamps, and the delta
//! is then limited to messages received at or after the oldest of them
//! (`$filter=receivedDateTime ge …`, which a delta supports). The delta link
//! of that round only covers such messages. Small folders and cutoff groups
//! larger than the filtered delta cap are synced whole, with no filter.
//!
//! Paging back past the cutoff loads messages that delta says nothing about,
//! and a delta's filter cannot be changed. So a second, wider delta is then
//! started and listed page by page beside the first, which it replaces once
//! it has been listed. It reaches back over twice as many messages as are
//! loaded, so that paging on does not start another one each time. As it
//! cannot say which messages are new, it only goes on when the first has told
//! all there is. Whatever
//! a delta says of a message beyond the history boundary is left out: that
//! message comes with its page of history. A message moved into the folder
//! that arrived before the boundary is thus not reported until then.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashSet};

use fluxmail_engine::{
    ArchivePage, ArchivedFiles, BackfillPage, Delta, Lookup, RemoteError, RemoteErrorKind,
    RemoteItem,
};
use fluxmail_proto::{MessageBody, MessageId, SearchCriteria};
use serde::{Deserialize, Serialize};

use crate::batch::{Answer, Call};
use crate::http::{Reply, protocol, segment, value};
use crate::search::{self, Plan};
use crate::session::GraphSession;
use crate::stamp;
use crate::wire::{
    Id, Page, WireAttachment, WireMessage, WireMessageBody, attachments_options, body_options,
    delta_options, detail_options, message_options,
};

/// Messages per page of a listing: full items are large, and Graph answers
/// pages of hundreds of them with a gateway timeout.
const ITEM_PAGE: u32 = 100;

/// Timestamps per page of the cutoff probe, which carries nothing else.
const PROBE_PAGE: u32 = 1000;

/// The most messages Graph returns for a delta with a `$filter`.
const FILTERED_DELTA_MAX: u32 = 5000;

const CHECKPOINT: &str = "graph:1:";

#[derive(Deserialize, Serialize)]
struct Checkpoint {
    delta: String,
    older: Option<History>,
    #[serde(default)]
    reach: Reach,
    /// The delta that is to replace `delta`, while it is being listed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wider: Option<Wider>,
}

/// Which messages of the folder a delta covers.
#[derive(Default, Deserialize, Serialize)]
enum Reach {
    /// The checkpoint is from before this was recorded, and history was
    /// paged since: the delta covers less than what is loaded.
    #[default]
    Unrecorded,
    /// Those received at or after this time.
    Since(String),
    All,
}

#[derive(Deserialize, Serialize)]
struct Wider {
    delta: String,
    reach: Reach,
    /// Whether its first round is over, and `delta` a delta link.
    listed: bool,
}

#[derive(Deserialize, Serialize)]
struct History {
    before: String,
    // IDs already returned at the boundary, not all IDs in the folder.
    // A timestamp alone cannot distinguish messages received at the same time.
    seen: BTreeSet<String>,
}

impl History {
    /// Whether `message` is on the loaded side of the boundary. Graph writes
    /// all receive times alike, so their text sorts as the times do.
    fn has_loaded(&self, message: &WireMessage) -> bool {
        message
            .received()
            .is_none_or(|received| match received.cmp(self.before.as_str()) {
                Ordering::Greater => true,
                Ordering::Equal => self.seen.is_empty() || self.seen.contains(&message.id),
                Ordering::Less => false,
            })
    }
}

impl Checkpoint {
    fn decode(state: &str) -> Result<Option<Self>, RemoteError> {
        let Some(encoded) = state.strip_prefix(CHECKPOINT) else {
            return Ok(None);
        };
        let mut checkpoint: Self = serde_json::from_str(encoded)
            .map_err(|error| protocol(format!("invalid Graph checkpoint: {error}")))?;
        if matches!(checkpoint.reach, Reach::Unrecorded) {
            checkpoint.reach = match &checkpoint.older {
                // Nothing was paged yet: the boundary is still the cutoff.
                Some(history) if history.seen.is_empty() => Reach::Since(history.before.clone()),
                Some(_) => Reach::Unrecorded,
                // Synced whole, or paged to the end. The checkpoint does not
                // tell, and most folders are the former.
                None => Reach::All,
            };
        }
        Ok(Some(checkpoint))
    }

    /// Whether the delta covers every message loaded so far.
    fn covers_loaded(&self) -> bool {
        match (&self.reach, &self.older) {
            (Reach::All, _) => true,
            (Reach::Since(cutoff), Some(history)) => history.before >= *cutoff,
            (Reach::Since(_), None) | (Reach::Unrecorded, _) => false,
        }
    }

    fn encode(&self) -> Result<String, RemoteError> {
        let encoded = serde_json::to_string(self)
            .map_err(|error| protocol(format!("cannot encode Graph checkpoint: {error}")))?;
        Ok(format!("{CHECKPOINT}{encoded}"))
    }
}

pub(crate) fn checkpoint_has_older(state: &str) -> Option<bool> {
    #[derive(Deserialize)]
    struct Availability {
        older: Option<serde::de::IgnoredAny>,
    }

    let encoded = state.strip_prefix(CHECKPOINT)?;
    let checkpoint: Availability = serde_json::from_str(encoded).ok()?;
    Some(checkpoint.older.is_some())
}

/// Whether the delta of `state` covers the whole folder, with no history
/// boundary beyond which changes are left out.
pub(crate) fn reports_whole_folder(state: &str) -> bool {
    matches!(
        Checkpoint::decode(state),
        Ok(Some(Checkpoint {
            older: None,
            reach: Reach::All,
            ..
        }))
    )
}

/// The page size to ask a delta for, given how many items the engine wants.
fn page_size(limit: u32) -> u32 {
    limit.clamp(25, ITEM_PAGE)
}

/// The messages a filtered delta is to cover.
#[derive(Clone, Copy)]
enum Extent<'a> {
    /// This many of the newest.
    Newest(u32),
    /// Those received at or after this time, and as many again.
    Loaded(&'a str),
}

/// One page of a delta round.
struct DeltaPage {
    messages: Vec<WireMessage>,
    /// How many of the first of `messages` a wider delta lists again: the
    /// folder held them before, so none of them arrived.
    relisted: usize,
    /// Where the round goes on, or the next one starts.
    state: String,
    more: bool,
}

/// The messages of a delta that could not be read in full: [`Delta::bare`]
/// and [`Delta::recheck`].
#[derive(Default)]
struct Unread {
    bare: Vec<String>,
    recheck: Vec<String>,
}

impl GraphSession {
    pub(crate) fn changes(
        &self,
        folder: &str,
        state: Option<&str>,
        limit: u32,
    ) -> Result<Delta, RemoteError> {
        let limit = limit.clamp(1, FILTERED_DELTA_MAX);
        let Some(state) = state else {
            return self.first_sync(folder, limit, false);
        };
        let Some(mut checkpoint) = Checkpoint::decode(state)? else {
            // A pre-checkpoint mailbox: the state is the link itself.
            return match self.next_page(state, limit)? {
                Some(page) => self.delta(folder, page, None),
                None => self.first_sync(folder, limit, true),
            };
        };
        self.widen(folder, &mut checkpoint)?;

        // The wider delta first: where both name a message, the page read
        // last is the one that counts.
        let mut again = None;
        if let Some(wider) = checkpoint.wider.as_ref().filter(|wider| !wider.listed) {
            let Some(page) = self.next_page(&wider.delta, limit)? else {
                return self.first_sync(folder, limit, true);
            };
            again = Some(page);
        }
        let Some(page) = self.next_page(&checkpoint.delta, limit)? else {
            return self.first_sync(folder, limit, true);
        };
        checkpoint.delta = page.state;
        let mut messages = page.messages;
        let mut relisted = 0;
        // While the narrow delta has more to tell, the wider page may hold
        // mail that it has yet to report as arrived. That page is read again
        // once it is through.
        if !page.more
            && let Some((again, wider)) = again.zip(checkpoint.wider.as_mut())
        {
            wider.delta = again.state;
            wider.listed = !again.more;
            relisted = again.messages.len();
            messages.splice(0..0, again.messages);
        }
        // The narrow delta has now told all there was up to the end of the
        // wider one's listing, and is of no more use.
        if !page.more
            && let Some(wider) = checkpoint.wider.take_if(|wider| wider.listed)
        {
            checkpoint.delta = wider.delta;
            checkpoint.reach = wider.reach;
        }
        let page = DeltaPage {
            messages,
            relisted,
            more: page.more || checkpoint.wider.is_some() || !checkpoint.covers_loaded(),
            state: checkpoint.encode()?,
        };
        self.delta(folder, page, checkpoint.older.as_ref())
    }

    /// Starts a wider delta when history was paged past what the current one
    /// covers and none is under way. Its first page is left for the rounds
    /// that follow, but for the newest message, which the current delta has
    /// reported or will.
    fn widen(&self, folder: &str, checkpoint: &mut Checkpoint) -> Result<(), RemoteError> {
        if checkpoint.wider.is_some() || checkpoint.covers_loaded() {
            return Ok(());
        }
        let cutoff = match &checkpoint.older {
            Some(history) => self.cutoff(folder, Extent::Loaded(&history.before))?,
            None => None,
        };
        let page = self.start_delta(folder, cutoff.as_deref(), 1)?;
        checkpoint.wider = Some(Wider {
            delta: page.state,
            reach: cutoff.map_or(Reach::All, Reach::Since),
            listed: !page.more,
        });
        Ok(())
    }

    /// The first page of a new delta of the messages received at or after
    /// `cutoff`, or of the whole folder.
    fn start_delta(
        &self,
        folder: &str,
        cutoff: Option<&str>,
        page: u32,
    ) -> Result<DeltaPage, RemoteError> {
        let mut target = self.http.under(&format!(
            "/mailFolders/{}/messages/delta?{}&$orderby={}",
            segment(folder),
            delta_options(),
            value("receivedDateTime desc"),
        ));
        if let Some(cutoff) = cutoff {
            target.push_str("&$filter=");
            target.push_str(&value(&format!("receivedDateTime ge {cutoff}")));
        }
        self.read_page(&self.http.get(&target, Some(page))?.ok()?)
    }

    /// The page of a delta at the stored `link`; `None` when Graph no longer
    /// knows it.
    fn next_page(&self, link: &str, limit: u32) -> Result<Option<DeltaPage>, RemoteError> {
        let reply = self
            .http
            .get_url(&self.http.link_of(link)?, Some(page_size(limit)))?;
        if reply.is_expired_delta() {
            return Ok(None);
        }
        self.read_page(&reply.ok()?).map(Some)
    }

    /// The newest `limit` messages and a delta link, as the first page of a
    /// delta; `reset` tells the engine the state it held was no good.
    fn first_sync(&self, folder: &str, limit: u32, reset: bool) -> Result<Delta, RemoteError> {
        let cutoff = self.cutoff(folder, Extent::Newest(limit))?;
        let mut page = self.start_delta(folder, cutoff.as_deref(), page_size(limit))?;
        page.state = Checkpoint {
            delta: page.state,
            reach: cutoff.clone().map_or(Reach::All, Reach::Since),
            older: cutoff.map(|before| History {
                before,
                seen: BTreeSet::new(),
            }),
            wider: None,
        }
        .encode()?;
        let mut delta = self.delta(folder, page, None)?;
        delta.reset = reset;
        Ok(delta)
    }

    /// The receive time a delta's filter needs to cover `extent`; `None` for
    /// no filter. Probe past ties: a filtered delta silently truncates at
    /// 5,000 messages, so a larger group at the cutoff needs an unfiltered
    /// delta, and so do more loaded messages than that.
    fn cutoff(&self, folder: &str, extent: Extent<'_>) -> Result<Option<String>, RemoteError> {
        let (mut wanted, loaded, top) = match extent {
            Extent::Newest(count) => (Some(count), None, (count + 1).clamp(ITEM_PAGE, PROBE_PAGE)),
            Extent::Loaded(time) => (None, Some(time), PROBE_PAGE),
        };
        let target = self.http.under(&format!(
            "/mailFolders/{}/messages?$select=receivedDateTime&$orderby={}&$top={top}",
            segment(folder),
            value("receivedDateTime desc"),
        ));
        let mut reply = self.http.get(&target, None)?.ok()?;
        let mut seen: u32 = 0;
        let mut cutoff = None;
        loop {
            let Page { value, next, .. } = reply.json::<Page<WireMessage>>()?;
            for message in value {
                let received = message
                    .received()
                    .ok_or_else(|| protocol("Graph gave no receive time in the cutoff probe"))?;
                if wanted.is_none()
                    && let Some(time) = loaded.filter(|time| received < *time)
                {
                    if seen == FILTERED_DELTA_MAX {
                        return Ok(Some(time.to_owned()));
                    }
                    wanted = Some(seen.saturating_mul(2).clamp(ITEM_PAGE, FILTERED_DELTA_MAX));
                }
                seen += 1;
                if wanted == Some(seen) {
                    cutoff = Some(received.to_owned());
                } else if let Some(time) = &cutoff {
                    if received != time.as_str() {
                        return Ok(cutoff);
                    }
                    if seen > FILTERED_DELTA_MAX {
                        return Ok(loaded.map(str::to_owned));
                    }
                } else if wanted.is_none() && seen > FILTERED_DELTA_MAX {
                    return Ok(None);
                }
            }
            match next {
                Some(link) => reply = self.http.follow(&link, None)?.ok()?,
                None => return Ok(None),
            }
        }
    }

    fn read_page(&self, reply: &Reply) -> Result<DeltaPage, RemoteError> {
        let page: Page<WireMessage> = reply.json()?;
        let (state, more) = match (&page.next, &page.delta) {
            (Some(next), _) => (self.http.state_of(next)?, true),
            (None, Some(delta)) => (self.http.state_of(delta)?, false),
            (None, None) => {
                return Err(protocol(
                    "Graph's delta answer has neither a next link nor a delta link",
                ));
            }
        };
        Ok(DeltaPage {
            messages: page.value,
            relisted: 0,
            state,
            more,
        })
    }

    /// `page` as a [`Delta`], without the messages beyond the boundary of
    /// `history`.
    fn delta(
        &self,
        folder: &str,
        page: DeltaPage,
        history: Option<&History>,
    ) -> Result<Delta, RemoteError> {
        // An ID can occur more than once in a delta page, including as a
        // tombstone. Preserve only its last occurrence, since the engine
        // applies upserts before removals.
        let mut seen = HashSet::with_capacity(page.messages.len());
        let mut upserted = Vec::new();
        let mut removed = Vec::new();
        let mut stayed = HashSet::new();
        for (at, message) in page.messages.into_iter().enumerate().rev() {
            if !seen.insert(message.id.clone()) {
                continue;
            }
            if message.is_removed() {
                removed.push(message.id);
            } else {
                // Graph names a message that came to the folder with all its
                // properties, one that changed with those that did.
                if at < page.relisted || message.is_partial() {
                    stayed.insert(message.id.clone());
                }
                upserted.push(message);
            }
        }
        upserted.reverse();
        removed.reverse();
        let loaded =
            |message: &WireMessage| history.is_none_or(|history| history.has_loaded(message));
        // Before, to read nothing in vain; after, for the messages whose
        // receive time only that reading tells.
        upserted.retain(loaded);
        let Unread { bare, recheck } = self.complete(&mut upserted, &mut removed)?;
        upserted.retain(loaded);
        Ok(Delta {
            arrived: upserted
                .iter()
                .filter(|message| !stayed.contains(&message.id))
                .map(|message| message.id.clone())
                .collect(),
            upserted: upserted
                .into_iter()
                .map(|message| message.into_item(folder))
                .collect(),
            removed,
            bare,
            recheck,
            state: page.state,
            more: page.more,
            reset: false,
        })
    }

    /// Reads what a delta leaves out of `messages`: the details of each, and
    /// all of one it names with only the properties that changed, as what is
    /// missing there is unchanged, not empty.
    ///
    /// One that Graph fails to give does not hold up its folder: it is kept
    /// as the delta tells it, or left out when that is only what changed, and
    /// the engine asks for it again. A partial one that is gone moves to
    /// `removed`. A whole one Graph says it does not know was named by the
    /// delta all the same (a new one can be unknown for a moment); a later
    /// delta tells when it is gone, so it is not asked for by id, which would
    /// take that answer for a removal.
    fn complete(
        &self,
        messages: &mut Vec<WireMessage>,
        removed: &mut Vec<String>,
    ) -> Result<Unread, RemoteError> {
        let mut unread = Unread::default();
        let (all, details) = (message_options(), detail_options());
        let calls: Vec<Call> = messages
            .iter()
            .map(|message| {
                let options = if message.is_partial() { &all } else { &details };
                Call::get(
                    self.http
                        .under(&format!("/messages/{}?{options}", segment(&message.id))),
                )
            })
            .collect();
        if calls.is_empty() {
            return Ok(unread);
        }
        let answers = self.http.batch_settled(&calls)?;
        // One broken message can fail at every try. When all of them do, the
        // server is what fails.
        let outage = answers.len() > 1 && answers.iter().all(Answer::may_be_its_own);
        if let Some(failed) = answers
            .iter()
            .find(|answer| answer.is_transient() && (outage || !answer.may_be_its_own()))
        {
            return Err(failed.error());
        }
        for (mut message, answer) in std::mem::take(messages).into_iter().zip(answers) {
            let partial = message.is_partial();
            let gone = answer.status == 404;
            match answer.ok().and_then(|answer| answer.json::<WireMessage>()) {
                Ok(read) if partial => messages.push(read),
                Ok(read) => {
                    message.add_details(read);
                    messages.push(message);
                }
                Err(_) if partial && gone => removed.push(message.id),
                Err(error) => {
                    log::warn!("a message of a Graph delta could not be read in full: {error}");
                    if !gone {
                        unread.recheck.push(message.id.clone());
                    }
                    if !partial {
                        unread.bare.push(message.id.clone());
                        messages.push(message);
                    }
                }
            }
        }
        Ok(unread)
    }

    pub(crate) fn older(
        &self,
        folder: &str,
        oldest: &str,
        count: u32,
    ) -> Result<BackfillPage, RemoteError> {
        if let Some(mut checkpoint) = Checkpoint::decode(oldest)? {
            let items = match checkpoint.older.take() {
                Some(mut history) if count != 0 => {
                    let (items, more) = self.older_history(folder, &mut history, count)?;
                    checkpoint.older = more.then_some(history);
                    // At once, not in the next round: what happens to these
                    // messages until then would go unreported.
                    self.widen(folder, &mut checkpoint)?;
                    items
                }
                history => {
                    checkpoint.older = history;
                    Vec::new()
                }
            };
            return Ok(BackfillPage {
                items,
                state: Some(checkpoint.encode()?),
            });
        }
        // A pre-checkpoint mailbox still uses a stored message ID.
        if count == 0 {
            return Ok(BackfillPage {
                items: Vec::new(),
                state: None,
            });
        }
        let reply = self.http.get(
            &self.http.under(&format!(
                "/messages/{}?$select=receivedDateTime",
                segment(oldest)
            )),
            None,
        )?;
        if reply.status == 404 {
            return Err(protocol(format!("the message {oldest} is gone")));
        }
        let received = reply
            .ok()?
            .json::<WireMessage>()?
            .received()
            .map(str::to_owned)
            .ok_or_else(|| protocol(format!("Graph gave no receive time for {oldest}")))?;

        // `lt`, not `le`: messages of the same second would come back
        // again and again, and a page of them would never get past.
        let target = self.http.under(&format!(
            "/mailFolders/{}/messages?$filter={}&$orderby={}&{}",
            segment(folder),
            value(&format!("receivedDateTime lt {received}")),
            value("receivedDateTime desc"),
            message_options(),
        ));
        Ok(BackfillPage {
            items: self.collect(&target, folder, count, &|| true, &|_| true)?,
            state: None,
        })
    }

    /// Backfill using the receive time rather than the locally oldest message
    /// (which is chosen by send time). Retain the exact boundary and the IDs
    /// seen there, since Graph cannot order or filter delta messages by ID.
    fn older_history(
        &self,
        folder: &str,
        history: &mut History,
        count: u32,
    ) -> Result<(Vec<RemoteItem>, bool), RemoteError> {
        // Graph compares the fractions of a second it leaves out of the times
        // it gives, so `le` would pass over the rest of the boundary's second.
        let before = if history.seen.is_empty() {
            history.before.clone()
        } else {
            let at = stamp::parse(&history.before)
                .ok_or_else(|| protocol("Graph gave an unknown form of receive time"))?;
            stamp::format(at.saturating_add(1))
        };
        let target = self.http.under(&format!(
            "/mailFolders/{}/messages?$filter={}&$orderby={}&{}&$top={}",
            segment(folder),
            value(&format!("receivedDateTime lt {before}")),
            value("receivedDateTime desc"),
            message_options(),
            count.min(ITEM_PAGE),
        ));
        let mut reply = self.http.get(&target, None)?.ok()?;
        let mut items = Vec::new();
        let wanted = usize::try_from(count).unwrap_or(usize::MAX);
        loop {
            let Page { value, next, .. } = reply.json::<Page<WireMessage>>()?;
            let page_len = value.len();
            for (index, message) in value.into_iter().enumerate() {
                let received = message
                    .received()
                    .ok_or_else(|| protocol("Graph gave no receive time in history"))?;
                if received == history.before && history.seen.contains(&message.id) {
                    continue;
                }
                if received != history.before {
                    history.before = received.to_owned();
                    history.seen.clear();
                }
                history.seen.insert(message.id.clone());
                items.push(message.into_item(folder));
                if items.len() == wanted {
                    return Ok((items, index + 1 < page_len || next.is_some()));
                }
            }
            match next {
                Some(link) => reply = self.http.follow(&link, None)?.ok()?,
                None => return Ok((items, false)),
            }
        }
    }

    /// Each of the messages `ids`, in their order, when `folder` holds it,
    /// as a listing gives it.
    pub(crate) fn items(&self, folder: &str, ids: &[&str]) -> Result<Vec<Lookup>, RemoteError> {
        let options = message_options();
        let calls: Vec<Call> = ids
            .iter()
            .map(|id| {
                Call::get(
                    self.http
                        .under(&format!("/messages/{}?{options}", segment(id))),
                )
            })
            .collect();
        Ok(self
            .http
            .batch_settled(&calls)?
            .into_iter()
            .map(|answer| {
                if answer.status == 404 {
                    return Ok(None);
                }
                let item = answer.ok()?.json::<WireMessage>()?.into_item(folder);
                Ok(item.folders.iter().any(|own| own == folder).then_some(item))
            })
            .collect())
    }

    /// Every message of conversation `id`, each with the folder it is in.
    pub(crate) fn thread(&self, id: &str) -> Result<Vec<RemoteItem>, RemoteError> {
        let filter = format!("conversationId eq '{}'", id.replace('\'', "''"));
        let target = self.http.under(&format!(
            "/messages?$filter={}&{}",
            value(&filter),
            message_options()
        ));
        self.collect(&target, "", u32::MAX, &|| true, &|_| true)
    }

    pub(crate) fn search(
        &self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        limit: u32,
    ) -> Result<Vec<RemoteItem>, RemoteError> {
        self.search_while(folder, criteria, limit, &|| true)
    }

    pub(crate) fn search_while(
        &self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        limit: u32,
        waiting: &dyn Fn() -> bool,
    ) -> Result<Vec<RemoteItem>, RemoteError> {
        let scope = match folder {
            Some(folder) => self
                .http
                .under(&format!("/mailFolders/{}/messages", segment(folder))),
            None => self.http.under("/messages"),
        };
        let options = message_options();
        let owner = folder.unwrap_or("");
        match search::plan(criteria) {
            Plan::Keywords(query) => {
                let target = format!(
                    "{scope}?$search={}&{options}",
                    value(&format!("\"{query}\""))
                );
                self.collect(&target, owner, limit, waiting, &|item| {
                    search::matches(item, criteria)
                })
            }
            Plan::Filter(filter) => {
                let target = format!(
                    "{scope}?$filter={}&$orderby={}&{options}",
                    value(&filter),
                    value("receivedDateTime desc"),
                );
                self.collect(&target, owner, limit, waiting, &|_| true)
            }
        }
    }

    /// How many messages of `folder` have attachments, if Graph tells.
    pub(crate) fn count_with_files(&self, folder: &str) -> Result<Option<u32>, RemoteError> {
        #[derive(Deserialize)]
        struct Counted {
            #[serde(rename = "@odata.count")]
            count: Option<u32>,
        }
        let target = self.http.under(&format!(
            "/mailFolders/{}/messages?$filter={}&$select=id&$count=true&$top=1",
            segment(folder),
            value("hasAttachments eq true"),
        ));
        Ok(self.http.get(&target, None)?.ok()?.json::<Counted>()?.count)
    }

    /// A page of messages with attachments; each one's are listed without
    /// their content.
    pub(crate) fn files_page(
        &self,
        folder: &str,
        until: Option<i64>,
        skip: u32,
        count: u32,
    ) -> Result<ArchivePage, RemoteError> {
        let criteria = SearchCriteria {
            has_attachments: Some(true),
            before: until.map(|until| until.saturating_add(1)),
            ..SearchCriteria::default()
        };
        let wanted = skip.saturating_add(count);
        let mut items = self.search(Some(folder), &criteria, wanted)?;
        let more = u32::try_from(items.len()).is_ok_and(|read| read >= wanted);
        let skip = usize::try_from(skip).unwrap_or(usize::MAX).min(items.len());
        items.drain(..skip);
        let oldest = ArchivePage::oldest_of(items.iter().filter_map(|item| item.received));
        let calls: Vec<Call> = items
            .iter()
            .map(|item| {
                Call::get(self.http.under(&format!(
                    "/messages/{}/attachments?{}",
                    segment(&item.id),
                    attachments_options()
                )))
            })
            .collect();
        let answers = self.http.batch_settled(&calls)?;
        // As in a delta: one broken message can fail at every try, unlike a
        // server that fails at all of them.
        let outage = answers.len() > 1 && answers.iter().all(Answer::may_be_its_own);
        let messages = answers
            .into_iter()
            .zip(items)
            .map(|(answer, item)| {
                let own = !outage && answer.may_be_its_own();
                let listed = answer
                    .ok()
                    .and_then(|answer| answer.json::<Page<WireAttachment>>());
                match listed {
                    Ok(page) => Ok(Some(ArchivedFiles::of(
                        item,
                        page.value
                            .into_iter()
                            .filter_map(WireAttachment::listed)
                            .collect(),
                    ))),
                    // The whole page would fail the same way.
                    Err(error)
                        if !own
                            && matches!(
                                error.kind,
                                RemoteErrorKind::RateLimited
                                    | RemoteErrorKind::Paced
                                    | RemoteErrorKind::Unreachable
                                    | RemoteErrorKind::Rejected
                            ) =>
                    {
                        Err(error)
                    }
                    // Counted as missed.
                    Err(_) => Ok(None),
                }
            })
            .collect::<Result<_, _>>()?;
        Ok(ArchivePage {
            messages,
            more,
            oldest,
        })
    }

    /// The ids of the unread messages of `folder` received before `before`
    /// (Unix seconds), listed with nothing but their ids.
    pub(crate) fn unread_ids(&self, folder: &str, before: i64) -> Result<Vec<String>, RemoteError> {
        let filter = format!(
            "isRead eq false and receivedDateTime lt {}",
            stamp::format(before)
        );
        let target = self.http.under(&format!(
            "/mailFolders/{}/messages?$filter={}&$select=id&$top={PROBE_PAGE}",
            segment(folder),
            value(&filter),
        ));
        let mut reply = self.http.get(&target, None)?.ok()?;
        let mut ids = Vec::new();
        loop {
            let Page {
                value: page, next, ..
            } = reply.json::<Page<Id>>()?;
            ids.extend(page.into_iter().map(|message| message.id));
            match next {
                Some(link) => reply = self.http.follow(&link, None)?.ok()?,
                None => return Ok(ids),
            }
        }
    }

    /// A page of the ids of the messages of `folder` that match `criteria`,
    /// with the link to the next one. Text criteria take the whole search in
    /// one page: Graph filters by none of them.
    pub(crate) fn list_ids(
        &self,
        folder: &str,
        criteria: &SearchCriteria,
        page: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), RemoteError> {
        let reply = match (page, search::plan(criteria)) {
            (Some(link), _) => self.http.follow(link, None)?,
            (None, Plan::Filter(filter)) => {
                let target = self.http.under(&format!(
                    "/mailFolders/{}/messages?$filter={}&$select=id&$top={PROBE_PAGE}",
                    segment(folder),
                    value(&filter),
                ));
                self.http.get(&target, None)?
            }
            (None, Plan::Keywords(_)) => {
                let found = self.search(Some(folder), criteria, u32::MAX)?;
                return Ok((found.into_iter().map(|item| item.id).collect(), None));
            }
        };
        let Page { value, next, .. } = reply.ok()?.json::<Page<Id>>()?;
        Ok((value.into_iter().map(|message| message.id).collect(), next))
    }

    /// Up to `want` items of the listing at `target` that pass `keep`,
    /// following the pages. `target` carries a query; `$top` is added.
    fn collect(
        &self,
        target: &str,
        folder: &str,
        want: u32,
        waiting: &dyn Fn() -> bool,
        keep: &dyn Fn(&RemoteItem) -> bool,
    ) -> Result<Vec<RemoteItem>, RemoteError> {
        let wanted = usize::try_from(want).unwrap_or(usize::MAX);
        if wanted == 0 || !waiting() {
            return Ok(Vec::new());
        }
        let top = want.clamp(1, ITEM_PAGE);
        let mut reply = self.http.get(&format!("{target}&$top={top}"), None)?.ok()?;
        let mut items = Vec::new();
        loop {
            let Page { value, next, .. } = reply.json::<Page<WireMessage>>()?;
            for message in value {
                let item = message.into_item(folder);
                if keep(&item) {
                    items.push(item);
                    if items.len() >= wanted {
                        return Ok(items);
                    }
                }
            }
            match next {
                Some(link) if waiting() => reply = self.http.follow(&link, None)?.ok()?,
                _ => return Ok(items),
            }
        }
    }

    pub(crate) fn fetch_raw(&self, id: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        let reply = self.http.get(
            &self
                .http
                .under(&format!("/messages/{}/$value", segment(id))),
            None,
        )?;
        if reply.status == 404 {
            return Ok(None);
        }
        Ok(Some(reply.ok()?.body))
    }

    pub(crate) fn fetch_body(
        &self,
        id: &str,
        message: MessageId,
    ) -> Result<Option<MessageBody>, RemoteError> {
        let reply = self.http.get(
            &self
                .http
                .under(&format!("/messages/{}?{}", segment(id), body_options())),
            None,
        )?;
        if reply.status == 404 {
            return Ok(None);
        }
        let wire = reply.ok()?.json::<WireMessageBody>()?;
        if !wire.id.is_empty() && wire.id != id {
            return Err(protocol("Graph returned body for a different message"));
        }
        // An invitation's calendar part is in none of the properties read
        // here, only in the raw message.
        if wire.has_protected_header() || wire.is_event() {
            return Ok(None);
        }
        let mut attachments = Vec::new();
        if wire.has_files() {
            let mut att_reply = self.http.get(
                &self.http.under(&format!(
                    "/messages/{}/attachments?{}",
                    segment(id),
                    attachments_options()
                )),
                None,
            )?;
            loop {
                if att_reply.status == 404 {
                    return Ok(None);
                }
                let Page { value, next, .. } = att_reply.ok()?.json::<Page<WireAttachment>>()?;
                if value
                    .iter()
                    .any(WireAttachment::is_unsupported_or_protected)
                {
                    return Ok(None);
                }
                attachments.extend(value);
                match next {
                    Some(link) => att_reply = self.http.follow(&link, None)?,
                    None => break,
                }
            }
        }
        Ok(wire.into_body(message, attachments))
    }

    pub(crate) fn fetch_part(&self, id: &str, part: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        let reply = self.http.get(
            &self.http.under(&format!(
                "/messages/{}/attachments/{}/$value",
                segment(id),
                segment(part)
            )),
            None,
        )?;
        // A part id Graph does not know is gone, not a failure of the call.
        let gone = reply.status == 404
            || (reply.status == 400
                && reply
                    .error_code()
                    .is_some_and(|code| code == "errorinvalididmalformed"));
        if gone {
            return Ok(None);
        }
        Ok(Some(reply.ok()?.body))
    }
}
