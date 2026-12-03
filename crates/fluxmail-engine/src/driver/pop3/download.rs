//! Mailbox setup and whole-message downloads. POP3 files stay usable offline.

use std::ops::ControlFlow;

use fluxmail_proto::{Event, MailboxId, MailboxRole, MessageId};
use sha2::{Digest, Sha256};

use super::super::{Between, Reply, Request, Scope};
use super::{Transaction, is_refusal, protocol, unsupported};
use crate::driver::unread;
use crate::engine::junk;
use crate::ops;
use crate::parse::{self, Listing};
use crate::shared::{Ctx, Locked};
use crate::{
    BodyState, Error, MailboxRecord, MessageLocation, MessageText, NewMessage, PopEntry,
    ThreadLinks,
};

const INBOX: &str = "INBOX";
/// Kept as the inbox's sync state once its first download is done: mail that
/// arrives after that is news.
const SYNCED: &str = "synced";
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
        Request::Receipt { .. } => Err(unsupported("POP3 cannot parse read receipts")),
        _ => Ok(None),
    }
}

impl Transaction<'_> {
    pub(super) fn download(
        &mut self,
        ctx: &Ctx<'_>,
        inbox: MailboxId,
        between: &mut Between<'_>,
    ) -> Result<ControlFlow<(), Option<Error>>, Error> {
        self.listing()?;
        let announce = ctx
            .lock()?
            .mailbox(inbox)?
            .is_some_and(|stored| stored.sync_state.is_some());
        let mut refusal = None;
        let entries = self.candidates(ctx.shared.options.sync_window.max(1), false);
        for entry in entries {
            if between(self).is_break() || self.signals.is_stopped() {
                return Ok(ControlFlow::Break(()));
            }
            if let Err(error) = self.download_one(ctx, inbox, entry, announce) {
                if !is_refusal(&error) {
                    return Err(error);
                }
                refusal.get_or_insert(error);
            }
        }
        self.update_older(ctx, inbox)?;
        if !announce {
            ctx.lock()?.set_mailbox_sync_state(inbox, Some(SYNCED))?;
        }
        Ok(ControlFlow::Continue(refusal))
    }

    pub(super) fn older(
        &mut self,
        ctx: &Ctx<'_>,
        inbox: MailboxId,
        count: u32,
    ) -> Result<(), Error> {
        self.listing()?;
        let entries = self.candidates(count, true);
        for entry in entries {
            self.download_one(ctx, inbox, entry, false)?;
        }
        self.update_older(ctx, inbox)
    }

    fn candidates(&self, limit: u32, older: bool) -> Vec<PopEntry> {
        let entries = self.entries.as_deref().unwrap_or_default();
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let oldest = entries
            .iter()
            .position(|entry| self.downloaded.contains_key(&entry.uid));
        if !older && let Some(index) = oldest {
            return entries
                .iter()
                .skip(index + 1)
                .filter(|entry| !self.downloaded.contains_key(&entry.uid))
                .take(limit)
                .cloned()
                .collect();
        }
        // The first sync, or a listing after QUIT removed all the downloaded
        // mail, and older pages all start at the newest unseen candidate.
        let mut page: Vec<_> = entries
            .iter()
            .take(oldest.unwrap_or(entries.len()))
            .rev()
            .take(limit)
            .cloned()
            .collect();
        page.reverse();
        page
    }

    pub(super) fn update_older(&self, ctx: &Ctx<'_>, inbox: MailboxId) -> Result<(), Error> {
        let has_older = self
            .entries
            .as_deref()
            .unwrap_or_default()
            .first()
            .is_some_and(|entry| !self.downloaded.contains_key(&entry.uid));
        ctx.lock()?.set_mailbox_has_older(inbox, has_older)?;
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
        let raw = self.session.retrieve(entry.number)?;
        let listing = parse::listing(&raw);
        let text = message_text(&raw);
        let news = self.store(ctx, inbox, entry, raw, listing, text)?;
        if announce {
            let mut storage = ctx.lock()?;
            let news = junk::screen(ctx.shared, &mut storage, ctx.account, news);
            storage.publish_new_mail(ctx.account, news);
        }
        Ok(())
    }

    /// Stores a downloaded message in the inbox. Returns the ids of the
    /// unread messages that were stored (none when it was stored before).
    pub(super) fn store(
        &mut self,
        ctx: &Ctx<'_>,
        inbox: MailboxId,
        entry: PopEntry,
        raw: Vec<u8>,
        listing: Listing,
        text: MessageText,
    ) -> Result<Vec<MessageId>, Error> {
        let key = self.key(&entry.uid);
        // POP3 can reuse a UIDL once its old message leaves the maildrop.
        // Keep both local messages when that happens, even after moves.
        let remote_id = format!("{key} {:x}", Sha256::digest(&raw));
        let mut storage = ctx.lock()?;
        let mut inserted = storage.insert_messages(
            inbox,
            vec![NewMessage {
                remote_id: Some(remote_id),
                subject: listing.subject,
                from: listing.from,
                to: listing.to,
                cc: listing.cc,
                date: listing.date.unwrap_or(0),
                size: entry.size,
                has_attachments: text.has_attachments,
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
        if let Some(summary) = inserted.added.first_mut() {
            if let Some(updated) = storage.set_message_text(summary.id, &text)? {
                *summary = updated;
            }
            ops::shift_counts(&mut *storage, inbox, 1, 1)?;
            news = unread(&inserted.added);
            inserted.added.append(&mut inserted.rethreaded);
            storage.publish(Event::MessagesUpserted(inserted.added));
            announce_mailboxes(&storage, ctx)?;
        }
        // The whole message is durable before this UIDL becomes eligible for DELE.
        let now = ctx.shared.clock.now();
        storage.mark_downloaded(ctx.account, &[key], now)?;
        self.downloaded.entry(entry.uid).or_insert(now);
        Ok(news)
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
        let text = message_text(&raw);
        let mut storage = ctx.lock()?;
        storage
            .set_message_body(id, raw.clone(), text.preview.clone())?
            .ok_or(Error::MessageGone(id))?;
        if let Some(summary) = storage.set_message_text(id, &text)? {
            storage.publish(Event::MessagesUpserted(vec![summary]));
        }
        let now = ctx.shared.clock.now();
        storage.mark_downloaded(ctx.account, &[self.key(uid)], now)?;
        self.downloaded.entry(uid.to_owned()).or_insert(now);
        Ok(raw)
    }
}

pub(super) fn message_text(raw: &[u8]) -> MessageText {
    // The parser's id is carried by its response, not used to read MIME.
    let body = parse::body(MessageId::new(0), raw);
    let text = body.text.unwrap_or_default();
    MessageText {
        preview: parse::preview(&text),
        text,
        has_attachments: parse::has_files(&body.attachments),
    }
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
