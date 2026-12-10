//! Reading messages: delta sync, paging back in time, search and downloads.
//!
//! A folder's state is Graph's own `@odata.nextLink` or `@odata.deltaLink`
//! without its origin. Graph builds the query options of the first delta
//! request into those links, so the options are sent once and a later round
//! returns the same full items.
//!
//! A first sync cannot ask a delta for "the newest N": a delta walks the
//! whole folder, which for a large one is thousands of pages. Instead the
//! newest N are found by a plain listing of their timestamps, and the delta
//! is then limited to messages received at or after the oldest of them
//! (`$filter=receivedDateTime ge …`, which a delta supports). The delta link
//! of that round only covers such messages: a message moved into the folder
//! from elsewhere that arrived before the cutoff is not reported until the
//! next reset. A folder with fewer than N messages is synced whole, with no
//! filter.

use fluxmail_engine::{Delta, RemoteError, RemoteItem};
use fluxmail_proto::{MessageBody, MessageId, SearchCriteria};

use crate::http::{Reply, protocol, segment, value};
use crate::search::{self, Plan};
use crate::session::GraphSession;
use crate::stamp;
use crate::wire::{
    Id, Page, WireAttachment, WireMessage, WireMessageBody, attachments_options, body_options,
    message_options,
};

/// Messages per page of a listing: full items are large, and Graph answers
/// pages of hundreds of them with a gateway timeout.
const ITEM_PAGE: u32 = 100;

/// Timestamps per page of the cutoff probe, which carries nothing else.
const PROBE_PAGE: u32 = 1000;

/// The most messages Graph returns for a delta with a `$filter`; a larger
/// first sync would silently lose the rest, so `limit` is held to it.
const FILTERED_DELTA_MAX: u32 = 5000;

/// The page size to ask a delta for, given how many items the engine wants.
fn page_size(limit: u32) -> u32 {
    limit.clamp(25, ITEM_PAGE)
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
        let reply = self
            .http
            .get_url(&self.http.link_of(state)?, Some(page_size(limit)))?;
        if reply.is_expired_delta() {
            return self.first_sync(folder, limit, true);
        }
        self.delta_page(folder, &reply.ok()?)
    }

    /// The newest `limit` messages and a delta link, as the first page of a
    /// delta; `reset` tells the engine the state it held was no good.
    fn first_sync(&self, folder: &str, limit: u32, reset: bool) -> Result<Delta, RemoteError> {
        let mut target = self.http.under(&format!(
            "/mailFolders/{}/messages/delta?{}&$orderby={}",
            segment(folder),
            message_options(),
            value("receivedDateTime desc"),
        ));
        if let Some(cutoff) = self.cutoff(folder, limit)? {
            target.push_str("&$filter=");
            target.push_str(&value(&format!("receivedDateTime ge {cutoff}")));
        }
        let reply = self.http.get(&target, Some(page_size(limit)))?.ok()?;
        let mut delta = self.delta_page(folder, &reply)?;
        delta.reset = reset;
        Ok(delta)
    }

    /// The `receivedDateTime` of the `limit`-th newest message of the
    /// folder; `None` when the folder holds fewer.
    fn cutoff(&self, folder: &str, limit: u32) -> Result<Option<String>, RemoteError> {
        let target = self.http.under(&format!(
            "/mailFolders/{}/messages?$select=receivedDateTime&$orderby={}&$top={}",
            segment(folder),
            value("receivedDateTime desc"),
            limit.min(PROBE_PAGE),
        ));
        let mut reply = self.http.get(&target, None)?.ok()?;
        let mut seen = 0;
        loop {
            let Page { value, next, .. } = reply.json::<Page<WireMessage>>()?;
            for message in value {
                seen += 1;
                if seen == limit {
                    return Ok(message.received().map(str::to_owned));
                }
            }
            match next {
                Some(link) => reply = self.http.follow(&link, None)?.ok()?,
                None => return Ok(None),
            }
        }
    }

    /// One page of a delta round as a [`Delta`].
    fn delta_page(&self, folder: &str, reply: &Reply) -> Result<Delta, RemoteError> {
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
        let mut upserted = Vec::new();
        let mut removed = Vec::new();
        for message in page.value {
            if message.is_removed() {
                removed.push(message.id);
            } else {
                upserted.push(message.into_item(folder));
            }
        }
        Ok(Delta {
            upserted,
            removed,
            state,
            more,
            reset: false,
        })
    }

    pub(crate) fn older(
        &self,
        folder: &str,
        oldest: &str,
        count: u32,
    ) -> Result<Vec<RemoteItem>, RemoteError> {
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
        self.collect(&target, folder, count, &|_| true)
    }

    /// Every message of conversation `id`, each with the folder it is in.
    pub(crate) fn thread(&self, id: &str) -> Result<Vec<RemoteItem>, RemoteError> {
        let filter = format!("conversationId eq '{}'", id.replace('\'', "''"));
        let target = self.http.under(&format!(
            "/messages?$filter={}&{}",
            value(&filter),
            message_options()
        ));
        self.collect(&target, "", u32::MAX, &|_| true)
    }

    pub(crate) fn search(
        &self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        limit: u32,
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
                self.collect(&target, owner, limit, &|item| {
                    search::matches(item, criteria)
                })
            }
            Plan::Filter(filter) => {
                let target = format!(
                    "{scope}?$filter={}&$orderby={}&{options}",
                    value(&filter),
                    value("receivedDateTime desc"),
                );
                self.collect(&target, owner, limit, &|_| true)
            }
        }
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

    /// Up to `want` items of the listing at `target` that pass `keep`,
    /// following the pages. `target` carries a query; `$top` is added.
    fn collect(
        &self,
        target: &str,
        folder: &str,
        want: u32,
        keep: &dyn Fn(&RemoteItem) -> bool,
    ) -> Result<Vec<RemoteItem>, RemoteError> {
        let wanted = usize::try_from(want).unwrap_or(usize::MAX);
        if wanted == 0 {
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
                Some(link) => reply = self.http.follow(&link, None)?.ok()?,
                None => return Ok(items),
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
        if wire.has_protected_header() {
            return Ok(None);
        }
        let mut attachments = Vec::new();
        if wire.has_attachments == Some(true) {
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
