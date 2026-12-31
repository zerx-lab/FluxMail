//! POP3 has no SEARCH command. Use TOP to rule out header mismatches
//! before downloading candidates, then keep only whole messages that match.

use fluxmail_proto::{
    Correspondent, MailboxId, MailboxRole, MessageSummary, SearchCriteria, SearchScope,
};

use super::download::{Download, date_of, message_text};
use super::{Transaction, is_refusal};
use crate::driver::SearchApproval;
use crate::parse::{self, Listing};
use crate::shared::Ctx;
use crate::{Error, MessageText, PopEntry, PopExpire};

const HEADER_BATCH: usize = 64;

impl Transaction<'_> {
    pub(super) fn search(
        &mut self,
        ctx: &Ctx<'_>,
        mailboxes: &[MailboxId],
        criteria: &SearchCriteria,
        limit: u32,
        approval: Option<&SearchApproval>,
    ) -> Result<Vec<MessageSummary>, Error> {
        let waiting = || approval.map_or(Ok(()), SearchApproval::check_waiting);
        let inbox = {
            let storage = ctx.lock()?;
            storage
                .mailboxes(Some(ctx.account))?
                .into_iter()
                .find_map(|row| {
                    (!row.local
                        && row.mailbox.role == MailboxRole::Inbox
                        && mailboxes.contains(&row.mailbox.id))
                    .then_some(row.mailbox.id)
                })
        };
        let Some(inbox) = inbox else {
            return Ok(Vec::new());
        };
        let query = Match::new(criteria);
        // New POP3 messages start unread, unflagged and untagged.
        if criteria.unread != Some(false)
            && criteria.flagged != Some(true)
            && criteria.keyword.is_none()
        {
            waiting()?;
            self.prepare_history(ctx, inbox)?;
            let count = self.listing()?.len();
            let mut top = self.session.features().top && query.can_test_headers();
            for start in (0..count).step_by(HEADER_BATCH) {
                let batch: Vec<PopEntry> = self
                    .entries
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .skip(start)
                    .take(HEADER_BATCH)
                    // A message whose download keeps ending the connection
                    // would end the search with it.
                    .filter(|entry| {
                        !self.downloaded.contains_key(&entry.uid) && !self.is_stalled(&entry.uid)
                    })
                    .cloned()
                    .collect();
                if batch.is_empty() {
                    continue;
                }
                if self.signals.is_stopped() {
                    return Err(Error::SyncStopped);
                }
                waiting()?;
                let headers = if top {
                    let numbers: Vec<_> = batch.iter().map(|entry| entry.number).collect();
                    match self.session.headers(&numbers) {
                        Ok(headers) if headers.iter().map(|(number, _)| *number).eq(numbers) => {
                            Some(headers)
                        }
                        Ok(_) => {
                            top = false;
                            None
                        }
                        Err(error) if error.is_refusal() => {
                            top = false;
                            None
                        }
                        Err(error) => return Err(error.into()),
                    }
                } else {
                    None
                };
                let mut headers = headers.into_iter().flatten();
                for entry in batch {
                    if let Some((_, header)) = headers.next() {
                        let listing = parse::listing(&header);
                        let date = date_of(&header, &listing, ctx.shared.clock.now());
                        if !query.headers_match(&listing, date) {
                            continue;
                        }
                    }
                    if self.signals.is_stopped() {
                        return Err(Error::SyncStopped);
                    }
                    // Finish saving an expiring RETR before honoring a stop.
                    waiting()?;
                    let number = entry.number;
                    match self.search_entry(ctx, inbox, &query, entry) {
                        // One message the server does not hand out must not
                        // hide the others: the search goes on without it.
                        Err(error) if is_refusal(&error) => log::warn!(
                            "search of account {} skips message {number}: {error}",
                            ctx.account
                        ),
                        outcome => outcome?,
                    }
                }
            }
            self.update_older(ctx, inbox)?;
        }
        let storage = ctx.lock()?;
        waiting()?;
        Ok(storage.search(SearchScope::Mailbox(inbox), criteria, None, limit)?)
    }

    fn search_entry(
        &mut self,
        ctx: &Ctx<'_>,
        inbox: MailboxId,
        query: &Match<'_>,
        entry: PopEntry,
    ) -> Result<(), Error> {
        if self.downloaded.contains_key(&entry.uid) {
            return Ok(());
        }
        let raw = self.session.retrieve(entry.number)?;
        let listing = parse::listing(&raw);
        // EXPIRE 0 can remove every retrieved message on QUIT, including
        // messages we retrieved only to test a search criterion.
        let expires = self.session.features().expire == Some(PopExpire::Days(0));
        let date = date_of(&raw, &listing, ctx.shared.clock.now());
        if expires || query.headers_match(&listing, date) {
            let text = message_text(&raw);
            if expires || query.whole_matches(&listing, &text) {
                // Mail that arrived since the last sync is news even when a
                // search is what downloads it: no sync will read it again.
                let announce = !self.is_historical(&entry.uid);
                self.take_in(
                    ctx,
                    inbox,
                    Download {
                        entry,
                        raw,
                        listing,
                        text,
                    },
                    announce,
                )?;
            }
        }
        Ok(())
    }
}

struct Match<'a> {
    criteria: &'a SearchCriteria,
    text: Option<String>,
    from: Option<String>,
    to: Option<String>,
    subject: Option<String>,
    body: Option<String>,
}

impl<'a> Match<'a> {
    fn new(criteria: &'a SearchCriteria) -> Self {
        Self {
            criteria,
            text: needle(criteria.text.as_deref()),
            from: needle(criteria.from.as_deref()),
            to: needle(criteria.to.as_deref()),
            subject: needle(criteria.subject.as_deref()),
            body: needle(criteria.body.as_deref()),
        }
    }

    fn can_test_headers(&self) -> bool {
        self.from.is_some()
            || self.to.is_some()
            || self.subject.is_some()
            || self.criteria.since.is_some()
            || self.criteria.before.is_some()
            || self.criteria.saved_since.is_some()
            || self.criteria.saved_before.is_some()
    }

    fn headers_match(&self, listing: &Listing, date: i64) -> bool {
        // A POP3 server tells no save date: the message counts by its date.
        self.criteria.since.is_none_or(|since| date >= since)
            && self.criteria.before.is_none_or(|before| date < before)
            && self.criteria.saved_since.is_none_or(|since| date >= since)
            && self
                .criteria
                .saved_before
                .is_none_or(|before| date < before)
            && self
                .subject
                .as_deref()
                .is_none_or(|want| contains(&listing.subject, want))
            && self
                .from
                .as_deref()
                .is_none_or(|want| people_contain(listing.from.iter(), want))
            && self
                .to
                .as_deref()
                .is_none_or(|want| people_contain(listing.to.iter().chain(&listing.cc), want))
    }

    fn whole_matches(&self, listing: &Listing, text: &MessageText) -> bool {
        self.criteria
            .has_attachments
            .is_none_or(|wanted| wanted == text.has_attachments)
            && self
                .body
                .as_deref()
                .is_none_or(|wanted| contains(&text.text, wanted))
            && self.text.as_deref().is_none_or(|wanted| {
                contains(&listing.subject, wanted)
                    || contains(&text.text, wanted)
                    || people_contain(listing.from.iter(), wanted)
                    || people_contain(listing.to.iter().chain(&listing.cc), wanted)
            })
    }
}

fn needle(term: Option<&str>) -> Option<String> {
    let term = term?.trim();
    if term.is_empty() {
        return None;
    }
    Some(if term.chars().count() < 3 {
        term.to_ascii_lowercase()
    } else {
        term.to_lowercase()
    })
}

fn contains(value: &str, wanted: &str) -> bool {
    if wanted.chars().count() < 3 {
        value.to_ascii_lowercase().contains(wanted)
    } else {
        value.to_lowercase().contains(wanted)
    }
}

fn people_contain<'a>(people: impl Iterator<Item = &'a Correspondent>, wanted: &str) -> bool {
    let mut text = String::new();
    for person in people {
        if !text.is_empty() {
            text.push(' ');
        }
        if let Some(name) = person.name.as_deref().filter(|name| !name.is_empty()) {
            text.push_str(name);
            text.push(' ');
        }
        text.push_str(&person.address);
    }
    contains(&text, wanted)
}
