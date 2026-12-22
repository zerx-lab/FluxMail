//! Message content, older mail, search and quota over an object store.

use std::collections::HashMap;

use fluxmail_proto::{MailboxId, MessageId, MessageSummary, PartId, SearchCriteria, SearchSnippet};

use super::{
    Protected, Reply, Request, announce_upserts, protocol,
    sync::{Reset, store_items},
    throttled, unsupported, usable,
};
use crate::driver::text_of;
use crate::shared::Ctx;
use crate::{BodyState, Error, MessageLocation, RemoteItem, StoreSession, ThreadLinks, parse};

pub(super) fn answer(
    session: &mut dyn StoreSession,
    ctx: &Ctx<'_>,
    request: &Request,
) -> Result<Reply, Error> {
    match request {
        Request::Body { id, location } => body(session, ctx, *id, location),
        Request::Source { id, location } => {
            let raw = download(session, *id, location)?;
            let body = parse::body(*id, &raw);
            save(ctx, *id, raw.clone(), &body)?;
            Ok(Reply::Source(raw))
        }
        Request::Part { id, location, part } => {
            part_bytes(session, ctx, *id, location, part).map(Reply::Part)
        }
        Request::PartRange {
            id,
            location,
            part,
            offset,
            length,
        } => part_range(session, ctx, *id, location, part, (*offset, *length)),
        Request::Older { mailbox, count } => {
            older(session, ctx, *mailbox, *count)?;
            Ok(Reply::Done)
        }
        Request::Search {
            mailboxes,
            criteria,
            limit,
        } => search(session, ctx, mailboxes, criteria, *limit)
            .map(|(found, snippets)| Reply::Hits { found, snippets }),
        Request::Quota if session.features().quota => Ok(Reply::Quotas(session.quota()?)),
        Request::Quota => Err(unsupported("the server does not report mail quotas")),
        Request::SetFocused { remote, focused } => {
            session.set_focused(remote, *focused)?;
            Ok(Reply::Done)
        }
        Request::KeywordColors => Ok(Reply::KeywordColors(session.keyword_colors()?)),
        Request::SetKeywordColor { keyword, color } => {
            session.set_keyword_color(keyword, *color)?;
            Ok(Reply::Done)
        }
        Request::Rules if session.features().rules => Ok(Reply::Rules(session.rules()?)),
        Request::SetRules(rules) if session.features().rules => {
            Ok(Reply::Rules(session.set_rules(rules)?))
        }
        Request::Rules | Request::SetRules(_) => {
            Err(unsupported("the server runs no filter rules"))
        }
        Request::Vacation if session.features().vacation => {
            Ok(Reply::Vacation(session.vacation()?))
        }
        Request::SetVacation(vacation) if session.features().vacation => {
            session.set_vacation(vacation)?;
            Ok(Reply::Vacation(session.vacation()?))
        }
        Request::Vacation | Request::SetVacation(_) => {
            Err(unsupported("the server sends no automatic replies"))
        }
        Request::UpdateIdentity(identity) => {
            session.update_identity(identity)?;
            Ok(Reply::Done)
        }
        Request::Thread { links } => {
            thread(session, ctx, links)?;
            Ok(Reply::Done)
        }
        Request::CreateIdentity(identity) => session
            .create_identity(identity)
            .map(Reply::Created)
            .map_err(Error::from),
        Request::DestroyIdentity { remote_id } => {
            session.destroy_identity(remote_id)?;
            Ok(Reply::Done)
        }
        Request::SessionAccounts => Ok(Reply::SessionAccounts(session.session_accounts()?)),
        Request::Principals if session.features().sharing => {
            Ok(Reply::Principals(session.principals()?))
        }
        Request::Acl { remote } if session.features().sharing => {
            Ok(Reply::Acl(session.folder_acl(remote)?))
        }
        Request::AclRights { remote, identifier } if session.features().sharing => Ok(
            Reply::AclRights(session.folder_acl_rights(remote, identifier)?),
        ),
        Request::SetAcl {
            remote,
            identifier,
            rights,
        } if session.features().sharing => {
            session.set_folder_acl(remote, identifier, rights)?;
            Ok(Reply::Done)
        }
        Request::DeleteAcl { remote, identifier } if session.features().sharing => {
            session.delete_folder_acl(remote, identifier)?;
            Ok(Reply::Done)
        }
        Request::Principals
        | Request::Acl { .. }
        | Request::AclRights { .. }
        | Request::SetAcl { .. }
        | Request::DeleteAcl { .. } => Err(unsupported(
            "the server has no access control lists on its mailboxes",
        )),
        Request::SetQuota { .. } => Err(unsupported("the server has no quota to set")),
    }
}

fn remote(id: MessageId, location: &MessageLocation) -> Result<&str, Error> {
    location.remote_id.as_deref().ok_or(Error::MessageGone(id))
}

fn download(
    session: &mut dyn StoreSession,
    id: MessageId,
    location: &MessageLocation,
) -> Result<Vec<u8>, Error> {
    session
        .fetch_raw(remote(id, location)?)?
        .ok_or(Error::MessageGone(id))
}

fn size_of(ctx: &Ctx<'_>, id: MessageId) -> Result<u64, Error> {
    let summaries = ctx.lock()?.summaries(&[id])?;
    summaries
        .first()
        .map(|summary| u64::from(summary.size))
        .ok_or(Error::MessageGone(id))
}

fn body(
    session: &mut dyn StoreSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
) -> Result<Reply, Error> {
    let limit = u64::from(ctx.shared.options.whole_message_bytes);
    if size_of(ctx, id)? >= limit
        && let Some(body) = session.fetch_body(remote(id, location)?, id)?
    {
        save_text(ctx, id, &body)?;
        return Ok(Reply::Body(Box::new(body)));
    }
    let raw = download(session, id, location)?;
    let body = parse::body(id, &raw);
    save(ctx, id, raw, &body)?;
    Ok(Reply::Body(Box::new(body)))
}

fn save_text(
    ctx: &Ctx<'_>,
    id: MessageId,
    body: &fluxmail_proto::MessageBody,
) -> Result<(), Error> {
    let text = text_of(body);
    let mut storage = ctx.lock()?;
    let summary = storage
        .set_message_text(id, &text)?
        .ok_or(Error::MessageGone(id))?;
    announce_upserts(&storage, vec![summary]);
    Ok(())
}

fn save(
    ctx: &Ctx<'_>,
    id: MessageId,
    raw: Vec<u8>,
    body: &fluxmail_proto::MessageBody,
) -> Result<(), Error> {
    // Preserve raw MIME for cryptographic verification and use MIME section
    // numbers for the attachments the parser advertises.
    let text = text_of(body);
    let mut storage = ctx.lock()?;
    storage
        .set_message_body(id, raw, text.preview.clone())?
        .ok_or(Error::MessageGone(id))?;
    let summary = storage
        .set_message_text(id, &text)?
        .ok_or(Error::MessageGone(id))?;
    announce_upserts(&storage, vec![summary]);
    Ok(())
}

/// Whether `part` names a MIME section of the message (`1`, `2.1`), which
/// the message's own bytes hold, rather than a part the server issued an
/// identifier for.
fn is_mime_section(part: &PartId) -> bool {
    !part.0.is_empty()
        && part
            .0
            .split('.')
            .all(|node| node.parse::<usize>().is_ok_and(|number| number > 0))
}

enum LocalPart {
    Remote,
    Cached(Vec<u8>),
    DownloadMime,
}

fn classify_part(ctx: &Ctx<'_>, id: MessageId, part: &PartId) -> Result<LocalPart, Error> {
    if !is_mime_section(part) {
        return Ok(LocalPart::Remote);
    }
    let storage = ctx.lock()?;
    if let Some(raw) = storage.message_body(id)? {
        return Ok(LocalPart::Cached(raw));
    }
    if storage.body_state(id)? == Some(BodyState::Partial) {
        return Ok(LocalPart::Remote);
    }
    Ok(LocalPart::DownloadMime)
}

/// The bytes `range` (offset, length) of a part: cut by the server when it
/// can and the part is not a local MIME section, else the whole part, which
/// the caller cuts.
fn part_range(
    session: &mut dyn StoreSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
    part: &PartId,
    range: (u64, u64),
) -> Result<Reply, Error> {
    if !session.features().part_ranges {
        return part_bytes(session, ctx, id, location, part).map(Reply::Part);
    }
    match classify_part(ctx, id, part)? {
        LocalPart::Remote => {
            let (offset, length) = range;
            session
                .fetch_part_range(remote(id, location)?, &part.0, offset, length)?
                .map(Reply::Range)
                .ok_or_else(|| protocol(format!("message {id} has no part {}", part.0)))
        }
        LocalPart::Cached(raw) => parse::part(&raw, part)
            .map(Reply::Part)
            .ok_or_else(|| protocol(format!("message {id} has no part {}", part.0))),
        LocalPart::DownloadMime => {
            download_mime_part(session, ctx, id, location, part).map(Reply::Part)
        }
    }
}

fn part_bytes(
    session: &mut dyn StoreSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
    part: &PartId,
) -> Result<Vec<u8>, Error> {
    match classify_part(ctx, id, part)? {
        LocalPart::Cached(raw) => parse::part(&raw, part)
            .ok_or_else(|| protocol(format!("message {id} has no part {}", part.0))),
        LocalPart::DownloadMime => download_mime_part(session, ctx, id, location, part),
        LocalPart::Remote => {
            let bytes = session
                .fetch_part(remote(id, location)?, &part.0)?
                .ok_or_else(|| protocol(format!("message {id} has no part {}", part.0)))?;
            let mut storage = ctx.lock()?;
            storage.set_message_part(id, part, bytes.clone())?;
            storage.prune_parts(ctx.shared.options.part_cache_bytes)?;
            Ok(bytes)
        }
    }
}

fn download_mime_part(
    session: &mut dyn StoreSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
    part: &PartId,
) -> Result<Vec<u8>, Error> {
    let raw = download(session, id, location)?;
    let body = parse::body(id, &raw);
    let data = parse::part(&raw, part)
        .ok_or_else(|| protocol(format!("message {id} has no part {}", part.0)))?;
    save(ctx, id, raw, &body)?;
    Ok(data)
}

fn older(
    session: &mut dyn StoreSession,
    ctx: &Ctx<'_>,
    mailbox: MailboxId,
    count: u32,
) -> Result<(), Error> {
    if count == 0 {
        return Ok(());
    }
    let storage = ctx.lock()?;
    let stored = storage
        .mailbox(mailbox)?
        .ok_or(Error::MailboxNotFound(mailbox))?;
    if !usable(&stored) || stored.mailbox.account != ctx.account {
        return Err(Error::MailboxUnusable(mailbox));
    }
    let mut reset = Reset::decode(stored.sync_state.as_deref())?;
    let state = reset
        .as_ref()
        .map(|reset| reset.state.as_str())
        .or(stored.sync_state.as_deref());
    let oldest;
    let boundary = match session.checkpoint_has_older(state) {
        Some(true) => state,
        Some(false) => return Ok(()),
        None => {
            oldest = storage.oldest_remote_id(mailbox)?;
            oldest.as_deref()
        }
    };
    drop(storage);
    let Some(boundary) = boundary else {
        return Ok(());
    };
    let page = session.older(&stored.remote, boundary, count)?;
    let page_error = session.take_sync_error();
    let has_older = session
        .checkpoint_has_older(page.state.as_deref())
        .unwrap_or_else(|| u32::try_from(page.items.len()).is_ok_and(|received| received >= count));
    let mut storage = ctx.lock()?;
    let protected = Protected::of(&*storage, &stored)?;
    if protected.emptying {
        return Ok(());
    }
    let stored_items = store_items(&mut storage, &stored, &protected, page.items)?;
    announce_upserts(&storage, stored_items.changed);
    storage.set_mailbox_has_older(mailbox, has_older)?;
    if let Some(rebuilding) = &mut reset {
        // A foreground page may rediscover old rows while a reset is paused.
        // Preserve both those rows and the unfinished background listing.
        rebuilding.keep(stored_items.hits);
        if let Some(state) = page.state {
            rebuilding.state = state;
        }
        rebuilding.save(&mut storage, mailbox)?;
    } else if let Some(state) = &page.state {
        storage.set_mailbox_sync_state(mailbox, Some(state))?;
    }
    page_error.map_or(Ok(()), |error| Err(error.into()))
}

fn search(
    session: &mut dyn StoreSession,
    ctx: &Ctx<'_>,
    mailboxes: &[MailboxId],
    criteria: &SearchCriteria,
    limit: u32,
) -> Result<(Vec<MessageSummary>, Vec<SearchSnippet>), Error> {
    let mut found = Vec::new();
    let mut snippets = Vec::new();
    let mut refusal = None;
    if limit == 0 {
        return Ok((found, snippets));
    }
    for &mailbox in mailboxes {
        let Some(stored) = ctx.lock()?.mailbox(mailbox)? else {
            continue;
        };
        if !usable(&stored) || stored.mailbox.account != ctx.account {
            continue;
        }
        let hits = match session.search_hits(Some(&stored.remote), criteria, limit) {
            Ok(hits) => hits,
            Err(error) if error.is_refusal() => {
                refusal.get_or_insert(error);
                continue;
            }
            // The other folders would be held back as well.
            Err(error) if throttled(&error) && !found.is_empty() => break,
            Err(error) => return Err(error.into()),
        };
        let mut storage = ctx.lock()?;
        if storage.mailbox(mailbox)?.is_none() {
            continue;
        }
        let protected = Protected::of(&*storage, &stored)?;
        let stored_items = store_items(&mut storage, &stored, &protected, hits.items)?;
        announce_upserts(&storage, stored_items.changed);
        found.extend(
            storage
                .summaries(&stored_items.hits)?
                .into_iter()
                .filter(|item| {
                    criteria
                        .has_attachments
                        .is_none_or(|wanted| item.has_attachments == Some(wanted))
                }),
        );
        if !hits.snippets.is_empty() {
            let remote: Vec<String> = hits.snippets.iter().map(|(id, _)| id.clone()).collect();
            let ids: HashMap<String, MessageId> = storage
                .refs_by_remote(mailbox, &remote)?
                .into_iter()
                .filter_map(|entry| Some((entry.remote_id?, entry.id)))
                .collect();
            snippets.extend(hits.snippets.into_iter().filter_map(|(remote, text)| {
                Some(SearchSnippet {
                    message: *ids.get(&remote)?,
                    text,
                })
            }));
        }
    }
    if found.is_empty()
        && let Some(error) = refusal
    {
        return Err(error.into());
    }
    found.sort_unstable_by(|left, right| right.date.cmp(&left.date).then(right.id.cmp(&left.id)));
    found.dedup_by_key(|item| item.id);
    Ok((found, snippets))
}

/// Stores the members of the conversations the stored messages with these
/// `links` are part of, as the server lists them. A member goes into each
/// of its folders that is stored; one in none of them is left out.
fn thread(
    session: &mut dyn StoreSession,
    ctx: &Ctx<'_>,
    links: &[ThreadLinks],
) -> Result<(), Error> {
    let mut threads: Vec<&str> = links
        .iter()
        .filter_map(|link| link.server_thread.as_deref())
        .collect();
    threads.sort_unstable();
    threads.dedup();
    for id in threads {
        let items = session.thread(id)?;
        let mut storage = ctx.lock()?;
        for stored in storage.mailboxes(Some(ctx.account))? {
            if !usable(&stored) {
                continue;
            }
            let members: Vec<RemoteItem> = items
                .iter()
                .filter(|item| item.folders.contains(&stored.remote))
                .cloned()
                .collect();
            if members.is_empty() {
                continue;
            }
            let protected = Protected::of(&*storage, &stored)?;
            let stored_items = store_items(&mut storage, &stored, &protected, members)?;
            announce_upserts(&storage, stored_items.changed);
        }
    }
    Ok(())
}
