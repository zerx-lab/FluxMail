//! Mailbox setup and whole-message downloads. POP3 files stay usable offline.

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use fluxmail_proto::{Event, MailboxId, MailboxRole, MessageId};
use mail_parser::{DateTime, MessageParser};
use sha2::{Digest, Sha256};

use super::super::{Between, Reply, Request, Scope};
use super::{Transaction, check_maildrop, protocol, unsupported};
use crate::driver::{keep_body, text_of, unread};
use crate::engine::senders::Admission;
use crate::engine::{notify, senders};
use crate::ops;
use crate::parse::{self, Listing};
use crate::pop::History;
use crate::shared::{Ctx, Locked};
use crate::{
    BodyState, Error, MailboxRecord, MessageLocation, MessageText, NewMessage, PopEntry,
    RemoteError, RemoteErrorKind, ThreadLinks,
};

pub(super) const INBOX: &str = "INBOX";

/// After this many downloads of one message in a row have ended the
/// connection, the others are taken without it.
const STALL_LIMIT: u32 = 3;

/// How long such a message waits (in seconds) for its next try.
const STALL_RETRY: i64 = 60 * 60;

impl History {
    fn is_historical(&self, uid: &str) -> bool {
        self.deferred.contains(uid) || self.initial.contains(uid)
    }

    /// Whether the sync goes on without the message `uid`.
    fn is_stalled(&self, uid: &str) -> bool {
        self.stalled
            .get(uid)
            .is_some_and(|stall| stall.failures >= STALL_LIMIT)
    }

    pub(super) fn save(&self, ctx: &Ctx<'_>, inbox: MailboxId) -> Result<(), Error> {
        let state = self.sync_state()?;
        let mut storage = ctx.lock()?;
        check_maildrop(&storage, ctx.account, &self.maildrop)?;
        storage.set_mailbox_sync_state(inbox, Some(&state))?;
        Ok(())
    }

    pub(super) fn prune(
        &mut self,
        ctx: &Ctx<'_>,
        inbox: MailboxId,
        present: &HashSet<&str>,
        downloaded: &HashMap<String, i64>,
    ) -> Result<(), Error> {
        let before = self.deferred.len() + self.initial.len() + self.stalled.len();
        let outstanding =
            |uid: &String| present.contains(uid.as_str()) && !downloaded.contains_key(uid);
        self.deferred.retain(outstanding);
        self.initial.retain(outstanding);
        self.stalled.retain(|uid, _| outstanding(uid));
        if self.deferred.len() + self.initial.len() + self.stalled.len() != before {
            self.save(ctx, inbox)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Arrivals,
    History,
    Missing(usize),
}

const LOCAL_ROLES: [(MailboxRole, &str); 5] = [
    (MailboxRole::Drafts, "Drafts"),
    (MailboxRole::Sent, "Sent"),
    (MailboxRole::Archive, "Archive"),
    (MailboxRole::Junk, "Junk"),
    (MailboxRole::Trash, "Trash"),
];

/// Only INBOX pulls mail. Its counts and all other folders are local state.
pub(super) fn inbox(ctx: &Ctx<'_>, scope: &Scope) -> Result<Option<MailboxId>, Error> {
    let mut storage = ctx.lock()?;
    if let Scope::Only(mailboxes) = scope {
        for &mailbox in mailboxes {
            if storage.mailbox(mailbox)?.is_some_and(|row| {
                row.mailbox.account == ctx.account && !row.local && row.remote == INBOX
            }) {
                return Ok(Some(mailbox));
            }
        }
        return Ok(None);
    }

    let mut all = storage.mailboxes(Some(ctx.account))?;
    let existing = all.iter().find(|row| !row.local && row.remote == INBOX);
    let mut changed = false;
    let only_inbox = all.iter().filter(|row| !row.local).count() == 1;
    let inbox = if let Some(row) =
        existing.filter(|row| only_inbox && row.mailbox.role == MailboxRole::Inbox)
    {
        row.mailbox.id
    } else {
        let replaced = storage.replace_mailboxes(
            ctx.account,
            &[MailboxRecord {
                remote: INBOX.to_owned(),
                path: vec![INBOX.to_owned()],
                role: MailboxRole::Inbox,
                subscribed: true,
                selectable: true,
                parent_remote: None,
            }],
        )?;
        if !replaced.removed.is_empty() {
            storage.publish(Event::MessagesRemoved {
                ids: replaced.removed,
            });
        }
        let id = replaced.stored.first().map(|row| row.mailbox.id);
        all = storage.mailboxes(Some(ctx.account))?;
        changed = true;
        let Some(id) = id else { return Ok(None) };
        id
    };

    for (role, name) in LOCAL_ROLES {
        if all.iter().any(|row| row.local && row.mailbox.role == role) {
            continue;
        }
        let mut path = vec![name.to_owned()];
        let mut suffix = 2;
        while all.iter().any(|row| row.mailbox.path == path) {
            path = vec![format!("{name} ({suffix})")];
            suffix += 1;
        }
        all.push(storage.create_local_mailbox(ctx.account, path, role)?);
        changed = true;
    }
    if changed {
        storage.publish(Event::MailboxesChanged {
            account: ctx.account,
            mailboxes: all.into_iter().map(|row| row.mailbox).collect(),
        });
    }
    Ok(Some(inbox))
}

/// Requests that need no POP3 transaction after the cache was checked.
pub(super) fn local_reply(ctx: &Ctx<'_>, request: &Request) -> Result<Option<Reply>, Error> {
    match request {
        Request::Older { mailbox, count } => {
            let storage = ctx.lock()?;
            let row = storage
                .mailbox(*mailbox)?
                .ok_or(Error::MailboxNotFound(*mailbox))?;
            Ok((row.local || *count == 0).then_some(Reply::Done))
        }
        Request::Part { id, part, .. }
            if ctx.lock()?.body_state(*id)? == Some(BodyState::Complete) =>
        {
            Err(protocol(format!("message {id} has no part {}", part.0)))
        }
        Request::Search {
            mailboxes, limit, ..
        } if mailboxes.is_empty() || *limit == 0 => Ok(Some(Reply::Found(Vec::new()))),
        Request::Quota => Err(unsupported("POP3 does not report account quotas")),
        _ => Ok(None),
    }
}

/// A message retrieved from the maildrop, with what was read from it.
pub(super) struct Download {
    pub(super) entry: PopEntry,
    pub(super) raw: Vec<u8>,
    pub(super) listing: Listing,
    pub(super) text: MessageText,
}

impl Transaction<'_> {
    pub(super) fn download(
        &mut self,
        ctx: &Ctx<'_>,
        inbox: MailboxId,
        between: &mut Between<'_>,
    ) -> Result<ControlFlow<Option<RemoteError>, Option<RemoteError>>, Error> {
        self.fetch_page(
            ctx,
            inbox,
            ctx.shared.options.sync_window.max(1),
            false,
            between,
        )
    }

    pub(super) fn older(
        &mut self,
        ctx: &Ctx<'_>,
        inbox: MailboxId,
        count: u32,
    ) -> Result<(), Error> {
        match self.fetch_page(ctx, inbox, count, true, &mut |_| ControlFlow::Continue(()))? {
            ControlFlow::Continue(refusal) => refusal.map_or(Ok(()), |error| Err(error.into())),
            ControlFlow::Break(_) => Err(Error::SyncStopped),
        }
    }

    /// Downloads the next `count` messages. What it returns either way is the
    /// first refusal of one of them; it breaks when the round is over.
    fn fetch_page(
        &mut self,
        ctx: &Ctx<'_>,
        inbox: MailboxId,
        count: u32,
        older: bool,
        between: &mut Between<'_>,
    ) -> Result<ControlFlow<Option<RemoteError>, Option<RemoteError>>, Error> {
        self.prepare_history(ctx, inbox)?;
        let page = self.page_kind(older);
        let mut cursor = 0;
        let mut remaining = usize::try_from(count).unwrap_or(usize::MAX);
        let mut refusal = None;
        while remaining > 0 {
            let entries = self.candidates(remaining, page, &mut cursor);
            if entries.is_empty() {
                break;
            }
            for entry in entries {
                if between(self).is_break() || self.signals.is_stopped() {
                    return Ok(ControlFlow::Break(refusal));
                }
                let announce = !older && !self.is_historical(&entry.uid);
                match self.download_one(ctx, inbox, entry, announce) {
                    Ok(()) => remaining -= 1,
                    Err(Error::Remote(error)) if error.is_refusal() => {
                        refusal.get_or_insert(error);
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        let retried = if older {
            ControlFlow::Continue(())
        } else {
            self.retry_stalled(ctx, inbox, between, &mut refusal)?
        };
        self.update_older(ctx, inbox)?;
        Ok(match retried {
            ControlFlow::Continue(()) => ControlFlow::Continue(refusal),
            ControlFlow::Break(()) => ControlFlow::Break(refusal),
        })
    }

    /// Tries the messages the others were taken without, now that those are
    /// in: the one that has waited longest once its time has come and, when
    /// it comes through, the rest. Breaks when the round is over: `between`
    /// said so, or one of them ended the connection again, which is no news
    /// about the account. The next round then does without, or a message that
    /// always does so would keep the server from ever deleting anything.
    fn retry_stalled(
        &mut self,
        ctx: &Ctx<'_>,
        inbox: MailboxId,
        between: &mut Between<'_>,
        refusal: &mut Option<RemoteError>,
    ) -> Result<ControlFlow<()>, Error> {
        let Some((_, history)) = self
            .history
            .as_ref()
            .filter(|(_, history)| !history.stalled.is_empty() && !history.unsettled)
        else {
            return Ok(ControlFlow::Continue(()));
        };
        let mut waiting: Vec<(i64, PopEntry)> = self
            .entries
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter(|entry| {
                !self.downloaded.contains_key(&entry.uid) && history.is_stalled(&entry.uid)
            })
            .filter_map(|entry| Some((history.stalled.get(&entry.uid)?.at, entry.clone())))
            .collect();
        waiting.sort_by_key(|(at, _)| *at);
        let now = ctx.shared.clock.now();
        if waiting
            .first()
            .is_none_or(|(at, _)| now.saturating_sub(*at) < STALL_RETRY)
        {
            return Ok(ControlFlow::Continue(()));
        }
        for (_, entry) in waiting {
            if between(self).is_break() || self.signals.is_stopped() {
                return Ok(ControlFlow::Break(()));
            }
            let announce = !self.is_historical(&entry.uid);
            match self.download_one(ctx, inbox, entry, announce) {
                Ok(()) => {}
                Err(Error::Remote(error)) if error.is_refusal() => {
                    refusal.get_or_insert(error);
                }
                Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Unreachable => {
                    log::warn!(
                        "account {}: a message still cannot be downloaded: {error}",
                        ctx.account
                    );
                    if let Some((inbox, history)) = &mut self.history {
                        history.unsettled = true;
                        history.save(ctx, *inbox)?;
                    }
                    return Ok(ControlFlow::Break(()));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    pub(super) fn prepare_history(&mut self, ctx: &Ctx<'_>, inbox: MailboxId) -> Result<(), Error> {
        self.listing()?;
        if self.history.is_some() {
            return Ok(());
        }
        let state = ctx.lock()?.mailbox(inbox)?.and_then(|row| row.sync_state);
        if let Some(mut history) = History::read(state.as_deref())?
            && history.maildrop == self.prefix
        {
            // The server has taken the sign-in: earlier doubts are over.
            if history.refused_since.take().is_some() {
                history.save(ctx, inbox)?;
            }
            self.history = Some((inbox, history));
            return Ok(());
        }

        let entries = self.entries.as_deref().unwrap_or_default();
        let mut history = History {
            maildrop: self.prefix.clone(),
            deferred: HashSet::new(),
            initial: HashSet::new(),
            stalled: HashMap::new(),
            refused_since: None,
            refused_at: None,
            unsettled: false,
        };
        // Migrate the former "synced" marker using the old paging boundary.
        // With no surviving anchor, the next page is treated as history.
        let boundary = if state.as_deref() == Some("synced") {
            entries
                .iter()
                .position(|entry| self.downloaded.contains_key(&entry.uid))
        } else {
            None
        };
        let window = usize::try_from(ctx.shared.options.sync_window.max(1)).unwrap_or(usize::MAX);
        let deferred = boundary.unwrap_or_else(|| entries.len().saturating_sub(window));
        for (index, entry) in entries.iter().enumerate() {
            if !self.downloaded.contains_key(&entry.uid) {
                if index < deferred {
                    history.deferred.insert(entry.uid.clone());
                } else if boundary.is_none() {
                    history.initial.insert(entry.uid.clone());
                }
            }
        }
        history
            .deferred
            .retain(|uid| !history.initial.contains(uid));
        // Save before any RETR, so partial first downloads and searches do
        // not change which messages subsequent syncs consider historical.
        history.save(ctx, inbox)?;
        self.history = Some((inbox, history));
        Ok(())
    }

    pub(super) fn is_historical(&self, uid: &str) -> bool {
        self.history
            .as_ref()
            .is_some_and(|(_, history)| history.is_historical(uid))
    }

    fn newest_downloaded(&self) -> usize {
        self.entries
            .as_deref()
            .unwrap_or_default()
            .iter()
            .rposition(|entry| self.downloaded.contains_key(&entry.uid))
            .unwrap_or(0)
    }

    pub(super) fn is_stalled(&self, uid: &str) -> bool {
        self.history
            .as_ref()
            .is_some_and(|(_, history)| history.is_stalled(uid))
    }

    fn is_deferred(&self, uid: &str) -> bool {
        self.history
            .as_ref()
            .is_some_and(|(_, history)| history.deferred.contains(uid))
    }

    fn page_kind(&self, older: bool) -> Page {
        let entries = self.entries.as_deref().unwrap_or_default();
        if older {
            if entries.iter().any(|entry| {
                self.is_deferred(&entry.uid)
                    && !self.downloaded.contains_key(&entry.uid)
                    && !self.is_stalled(&entry.uid)
            }) {
                Page::History
            } else {
                Page::Missing(self.newest_downloaded())
            }
        } else if entries.iter().any(|entry| {
            self.downloaded.contains_key(&entry.uid)
                || !self.is_deferred(&entry.uid) && !self.is_stalled(&entry.uid)
        }) {
            Page::Arrivals
        } else {
            // Retention or remote deletion removed every downloaded message.
            // Continue through the original backlog, without announcing it.
            Page::History
        }
    }

    fn candidates(&self, limit: usize, kind: Page, cursor: &mut usize) -> Vec<PopEntry> {
        let entries = self.entries.as_deref().unwrap_or_default();
        let mut page = Vec::new();
        while page.len() < limit && *cursor < entries.len() {
            let index = if kind == Page::Arrivals {
                *cursor
            } else {
                entries.len() - *cursor - 1
            };
            *cursor += 1;
            let Some(entry) = entries.get(index) else {
                break;
            };
            if !self.downloaded.contains_key(&entry.uid)
                && !self.is_stalled(&entry.uid)
                && match kind {
                    Page::Arrivals => !self.is_deferred(&entry.uid),
                    Page::History => self.is_deferred(&entry.uid),
                    Page::Missing(newest) => index < newest || self.is_historical(&entry.uid),
                }
            {
                page.push(entry.clone());
            }
        }
        if kind != Page::Arrivals {
            page.reverse();
        }
        page
    }

    pub(super) fn update_older(&self, ctx: &Ctx<'_>, inbox: MailboxId) -> Result<(), Error> {
        let newest = self.newest_downloaded();
        let has_older = self
            .entries
            .as_deref()
            .unwrap_or_default()
            .iter()
            .enumerate()
            .any(|(index, entry)| {
                !self.downloaded.contains_key(&entry.uid)
                    && !self.is_stalled(&entry.uid)
                    && (index < newest || self.is_historical(&entry.uid))
            });
        let mut storage = ctx.lock()?;
        if storage.set_mailbox_has_older(inbox, has_older)? {
            announce_mailboxes(&storage, ctx)?;
        }
        Ok(())
    }

    fn download_one(
        &mut self,
        ctx: &Ctx<'_>,
        inbox: MailboxId,
        entry: PopEntry,
        announce: bool,
    ) -> Result<(), Error> {
        // A request served between sync steps may have downloaded this UIDL.
        if self.downloaded.contains_key(&entry.uid) {
            return Ok(());
        }
        let raw = match self.session.retrieve(entry.number) {
            Ok(raw) => raw,
            Err(error) => {
                // A download cut off by a stop says nothing about the
                // message.
                if error.kind == RemoteErrorKind::Unreachable && !self.signals.is_stopped() {
                    self.note_stall(ctx, entry.uid)?;
                }
                return Err(error.into());
            }
        };
        if let Some((inbox, history)) = &mut self.history
            && history.stalled.remove(&entry.uid).is_some()
        {
            history.save(ctx, *inbox)?;
        }
        let listing = parse::listing(&raw);
        let text = message_text(&raw);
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
        )
    }

    /// Counts a download of the message `uid` that ended the connection.
    fn note_stall(&mut self, ctx: &Ctx<'_>, uid: String) -> Result<(), Error> {
        let Some((inbox, history)) = &mut self.history else {
            return Ok(());
        };
        let stall = history.stalled.entry(uid).or_default();
        stall.failures = stall.failures.saturating_add(1);
        stall.at = ctx.shared.clock.now();
        if stall.failures == STALL_LIMIT {
            *self.incomplete = true;
        }
        history.save(ctx, *inbox)
    }

    /// Stores a downloaded message and, when it is one to `announce` (it
    /// arrived, rather than being read back from the history), screens it,
    /// notes it for the rules and announces it.
    pub(super) fn take_in(
        &mut self,
        ctx: &Ctx<'_>,
        inbox: MailboxId,
        download: Download,
        announce: bool,
    ) -> Result<(), Error> {
        let (news, admission) = self.store(ctx, inbox, download, announce)?;
        if announce {
            let mut storage = ctx.lock()?;
            let news = senders::settle(ctx.shared, &mut storage, ctx.account, admission, news);
            ctx.signals.note_arrivals(&news);
            if notify::announces_id(&*storage, inbox)? {
                storage.publish_new_mail(ctx.account, news);
            }
        }
        Ok(())
    }

    /// Stores a downloaded message in the inbox. Returns the ids of the
    /// unread messages that were stored (none when it was stored before),
    /// and, for one that `arrived` just now, what its sender made of it.
    fn store(
        &mut self,
        ctx: &Ctx<'_>,
        inbox: MailboxId,
        download: Download,
        arrived: bool,
    ) -> Result<(Vec<MessageId>, Admission), Error> {
        let Download {
            entry,
            raw,
            listing,
            text,
        } = download;
        let key = self.key(&entry.uid);
        // POP3 can reuse a UIDL once its old message leaves the maildrop.
        // Keep both local messages when that happens, even after moves.
        let remote_id = format!("{key} {:x}", Sha256::digest(&raw));
        let now = ctx.shared.clock.now();
        let date = date_of(&raw, &listing, now);
        // `LIST` did not say for every message.
        let size = match entry.size {
            0 => u32::try_from(raw.len()).unwrap_or(u32::MAX),
            size => size,
        };
        let mut storage = ctx.lock()?;
        // A removal being confirmed has counted the originals kept here: one
        // more would have it refused. The round ends as new settings end it.
        if storage.downloads_held(ctx.account) {
            return Err(Error::DownloadsHeld);
        }
        check_maildrop(&storage, ctx.account, &self.prefix)?;
        let mut inserted = storage.insert_messages(
            inbox,
            vec![NewMessage {
                remote_id: Some(remote_id),
                subject: listing.subject,
                unsubscribe_hint: listing.unsubscribe.as_ref().map(|list| list.hint()),
                from: listing.from,
                to: listing.to,
                cc: listing.cc,
                date,
                size,
                has_attachments: Some(text.has_attachments),
                links: ThreadLinks {
                    message_id: listing.message_id,
                    in_reply_to: listing.in_reply_to,
                    references: listing.references,
                    server_thread: None,
                },
                raw: Some(raw),
                preview: Some(text.preview.clone()),
                ..NewMessage::default()
            }],
        )?;
        let mut news = Vec::new();
        let mut admission = Admission::default();
        if let Some(summary) = inserted.added.first_mut() {
            if let Some(updated) = storage.set_message_text(summary.id, &text)? {
                *summary = updated;
            }
            ops::shift_counts(&mut *storage, inbox, 1, 1)?;
            news = unread(&inserted.added);
            if arrived {
                let added = inserted.added.iter().map(|added| added.id).collect();
                admission = senders::admit(&mut storage, inbox, &added, &mut inserted.added);
            }
            inserted.added.append(&mut inserted.rethreaded);
            storage.publish(Event::MessagesUpserted(inserted.added));
            announce_mailboxes(&storage, ctx)?;
        }
        // The whole message is durable before this UIDL becomes eligible for DELE.
        storage.mark_downloaded(ctx.account, &[key], now)?;
        self.downloaded.entry(entry.uid).or_insert(now);
        Ok((news, admission))
    }

    pub(super) fn content(
        &mut self,
        ctx: &Ctx<'_>,
        id: MessageId,
        location: &MessageLocation,
    ) -> Result<Vec<u8>, Error> {
        let (uid, fingerprint) = location
            .remote_id
            .as_deref()
            .and_then(|id| id.strip_prefix(self.prefix.as_str()))
            .and_then(|id| id.split_once(' '))
            .ok_or(Error::MessageGone(id))?;
        let number = self
            .listing()?
            .iter()
            .find(|entry| entry.uid == uid)
            .map(|entry| entry.number)
            .ok_or(Error::MessageGone(id))?;
        let raw = self.session.retrieve(number)?;
        if format!("{:x}", Sha256::digest(&raw)) != fingerprint {
            return Err(Error::MessageGone(id));
        }
        let (body, listing) = parse::body_and_listing(id, &raw);
        let text = text_of(&body);
        let mut storage = ctx.lock()?;
        check_maildrop(&storage, ctx.account, &self.prefix)?;
        let summary = keep_body(&mut storage, id, raw.clone(), &text, listing)?
            .ok_or(Error::MessageGone(id))?;
        storage.publish(Event::MessagesUpserted(vec![summary]));
        let now = ctx.shared.clock.now();
        storage.mark_downloaded(ctx.account, &[self.key(uid)], now)?;
        self.downloaded.entry(uid.to_owned()).or_insert(now);
        Ok(raw)
    }
}

/// When a message counts as sent: its `Date`, else when the last server on
/// its way took it, else `now`, when it is first seen here. POP3 has no
/// date of its own for a message, as IMAP's INTERNALDATE is.
pub(super) fn date_of(raw: &[u8], listing: &Listing, now: i64) -> i64 {
    listing.date.or_else(|| received_at(raw)).unwrap_or(now)
}

/// The time in the topmost `Received` that has one: each server adds its
/// own above the others.
fn received_at(raw: &[u8]) -> Option<i64> {
    let message = MessageParser::new().parse_headers(raw)?;
    message
        .all_received()
        .filter_map(|received| received.date())
        .find(DateTime::is_valid)
        .map(|date| date.to_timestamp())
}

pub(super) fn message_text(raw: &[u8]) -> MessageText {
    // The parser's id is carried by its response, not used to read MIME.
    text_of(&parse::body(MessageId::new(0), raw))
}

fn announce_mailboxes(storage: &Locked<'_>, ctx: &Ctx<'_>) -> Result<(), Error> {
    let mailboxes = storage
        .mailboxes(Some(ctx.account))?
        .into_iter()
        .map(|row| row.mailbox)
        .collect();
    storage.publish(Event::MailboxesChanged {
        account: ctx.account,
        mailboxes,
    });
    Ok(())
}
