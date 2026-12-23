//! Answering the engine's requests over an IMAP session: message content,
//! older mail, server-side search and quotas. What a request downloads is
//! kept and announced, so no server is asked twice for it.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use fluxmail_proto::SearchCriteria;
use fluxmail_proto::{Event, MailboxId, MessageBody, MessageId, MessageSummary, PartId, QuotaRoot};

use super::{structure, sync};
use crate::driver::{Reply, Request, text_of};
use crate::engine::keys;
use crate::shared::Ctx;
use crate::{
    BodyPart, Error, MailSession, MessageLocation, NewMessage, RemoteError, RemoteErrorKind,
    RemoteMessage, StoredMailbox, ThreadLinks, Uid, parse,
};

/// Answers `request` over `session`.
pub(super) fn answer(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    request: &Request,
) -> Result<Reply, Error> {
    match request {
        Request::Structure {
            id,
            location,
            generation,
        } => {
            enter_message(session, ctx, *id, location)?;
            if ctx.lock()?.attachment_generation(*id)? != Some(*generation) {
                return Err(Error::MessageGone(*id));
            }
            fetch_structure(session, ctx, *id, location, *generation).map(|_| Reply::Done)
        }
        Request::Body { id, location } => {
            body(session, ctx, *id, location).map(|found| Reply::Body(Box::new(found)))
        }
        Request::Source { id, location } => source(session, ctx, *id, location).map(Reply::Source),
        Request::Part { id, location, part } => {
            fetch_part(session, ctx, *id, location, part).map(Reply::Part)
        }
        Request::PartRange {
            id,
            location,
            part,
            offset,
            length,
        } => {
            fetch_part_range(session, ctx, *id, location, part, *offset, *length).map(Reply::Range)
        }
        Request::Older { mailbox, count } => {
            older(session, ctx, *mailbox, *count).map(|()| Reply::Done)
        }
        Request::Search {
            mailboxes,
            criteria,
            limit,
        } => search(session, ctx, mailboxes, criteria, *limit).map(Reply::Found),
        Request::Quota => quota_roots(session, ctx)
            .map(|roots| Reply::Quotas(roots.into_iter().flat_map(|root| root.quotas).collect())),
        Request::QuotaRoots => quota_roots(session, ctx).map(Reply::QuotaRoots),
        // The engine refuses these before they reach IMAP: rules are hosted
        // by Sieve scripts off this connection, or by the engine itself.
        Request::Rules | Request::SetRules(_) | Request::Vacation | Request::SetVacation(_) => {
            Err(unsupported("IMAP does not serve this request"))
        }
        // An IMAP account has no server identities to write to, and no
        // principals to read.
        Request::UpdateIdentity(_)
        | Request::CreateIdentity(_)
        | Request::DestroyIdentity { .. }
        | Request::Principals => Err(unsupported("IMAP does not serve this request")),
        // The engine refuses these before they reach IMAP (`driver::lacks`).
        Request::SetFocused { .. } | Request::KeywordColors | Request::SetKeywordColor { .. } => {
            Err(unsupported("IMAP does not serve this request"))
        }
        Request::Thread { links } => thread(session, ctx, links).map(|()| Reply::Done),
        Request::Acl { remote } => Ok(Reply::Acl(session.acl(remote)?)),
        Request::AclRights { remote, identifier } => {
            Ok(Reply::AclRights(session.list_rights(remote, identifier)?))
        }
        Request::SetAcl {
            remote,
            identifier,
            rights,
        } => session
            .set_acl(remote, identifier, rights)
            .map(|()| Reply::Done)
            .map_err(Error::from),
        Request::DeleteAcl { remote, identifier } => session
            .delete_acl(remote, identifier)
            .map(|()| Reply::Done)
            .map_err(Error::from),
        Request::SetQuota { root, limits } => session
            .set_quota(root, limits)
            .map(|()| Reply::Done)
            .map_err(Error::from),
    }
}

/// A server error that says the server refused what was asked.
fn protocol(message: impl Into<String>) -> Error {
    Error::Remote(RemoteError::new(RemoteErrorKind::Protocol, message))
}

/// A server error that says the server lacks what was asked for.
fn unsupported(message: impl Into<String>) -> Error {
    Error::Remote(RemoteError::new(RemoteErrorKind::Unsupported, message))
}

/// Selects the mailbox only for a UID that still belongs to this message.
pub(super) fn enter_message(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
) -> Result<(), Error> {
    let uid_validity = session.enter(&location.remote)?;
    let storage = ctx.lock()?;
    let mailbox = storage
        .mailbox(location.mailbox)?
        .ok_or(Error::MessageGone(id))?;
    if mailbox.uid_validity != Some(uid_validity)
        || !storage.message_location(id)?.is_some_and(|current| {
            current.mailbox == location.mailbox
                && current.remote == location.remote
                && current.uid == location.uid
        })
    {
        return Err(Error::MessageGone(id));
    }
    Ok(())
}

/// The message's content: downloaded whole when it is light or its files
/// are, or when text and files are inside a TNEF container, else only its
/// text, the files left on the server until asked for.
fn body(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
) -> Result<MessageBody, Error> {
    let limit = u64::from(ctx.shared.options.whole_message_bytes);
    if size_of(ctx, id)? < limit {
        enter_message(session, ctx, id, location)?;
        return whole(session, ctx, id, location);
    }
    let (root, _) = structure_of(session, ctx, id, location)?;
    if let Some((media, subtype)) = root.mime_type.split_once('/')
        && parse::protected_type(
            media,
            subtype,
            root.params
                .iter()
                .find_map(|(name, value)| (name == "protocol").then_some(value.as_str())),
        )
    {
        return whole(session, ctx, id, location);
    }
    let shape = structure::structure(&root, &|_| false);
    let wanted = parse::body_sections(&shape);
    if structure::weight(&root, &wanted) < limit || parse::holds_container(&shape) {
        return whole(session, ctx, id, location);
    }
    text_only(session, ctx, id, location, &root, &wanted)
}

/// Downloads a message's content for background prefetching within `max_bytes`.
/// Light messages are fetched whole; larger multipart messages fetch only their
/// text sections (skipping attachments) when those sections fit within
/// `max_bytes`. Oversized single-part or protected messages are skipped.
pub(super) fn prefetch_body(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
    max_bytes: u32,
) -> Result<(), Error> {
    let limit = u64::from(max_bytes);
    if size_of(ctx, id)? < limit {
        enter_message(session, ctx, id, location)?;
        whole(session, ctx, id, location)?;
        return Ok(());
    }
    let (root, _) = structure_of(session, ctx, id, location)?;
    if root.parts.is_empty() {
        return Ok(());
    }
    if let Some((media, subtype)) = root.mime_type.split_once('/')
        && parse::protected_type(
            media,
            subtype,
            root.params
                .iter()
                .find_map(|(name, value)| (name == "protocol").then_some(value.as_str())),
        )
    {
        return Ok(());
    }
    let wanted = parse::body_sections(&structure::structure(&root, &|_| false));
    if wanted.is_empty() || structure::weight(&root, &wanted) >= limit {
        return Ok(());
    }
    text_only(session, ctx, id, location, &root, &wanted)?;
    Ok(())
}

/// The message's raw bytes, kept as its body.
fn source(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
) -> Result<Vec<u8>, Error> {
    enter_message(session, ctx, id, location)?;
    let raw = download(session, id, location)?;
    keep(ctx, id, raw.clone())?;
    Ok(raw)
}

/// What the listing says the message weighs.
fn size_of(ctx: &Ctx<'_>, id: MessageId) -> Result<u64, Error> {
    let summaries = ctx.lock()?.summaries(&[id])?;
    summaries
        .first()
        .map(|summary| u64::from(summary.size))
        .ok_or(Error::MessageGone(id))
}

/// Downloads the whole message of the selected mailbox, keeps it with its
/// text and announces it.
pub(super) fn whole(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
) -> Result<MessageBody, Error> {
    let raw = download(session, id, location)?;
    keep(ctx, id, raw)
}

/// The raw bytes of the message of the selected mailbox, without marking
/// it seen.
fn download(
    session: &mut dyn MailSession,
    id: MessageId,
    location: &MessageLocation,
) -> Result<Vec<u8>, Error> {
    session
        .fetch_raw(location.uid)?
        .ok_or(Error::MessageGone(id))
}

/// Keeps the message's raw bytes with its text and announces it; returns
/// what the bytes hold.
fn keep(ctx: &Ctx<'_>, id: MessageId, raw: Vec<u8>) -> Result<MessageBody, Error> {
    let body = parse::body(id, &raw);
    let text = text_of(&body);
    let mut storage = ctx.lock()?;
    storage
        .set_message_body(id, raw, text.preview.clone())?
        .ok_or(Error::MessageGone(id))?;
    // The text and the files the structure really holds replace what the
    // listing guessed.
    if let Some(summary) = storage.set_message_text(id, &text)? {
        storage.publish(Event::MessagesUpserted(vec![summary]));
    }
    Ok(body)
}

/// Downloads a heavy message's text parts only, keeps their text and
/// announces it. The message's files stay on the server; each is fetched,
/// and cached, when asked for.
fn text_only(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
    root: &BodyPart,
    wanted: &[String],
) -> Result<MessageBody, Error> {
    let parts: Vec<&BodyPart> = wanted
        .iter()
        .filter_map(|section| structure::find(root, section))
        .collect();
    let contents = session.fetch_sections(location.uid, &parts)?;
    let fetched: HashMap<&str, Vec<u8>> = parts
        .iter()
        .zip(contents)
        .filter_map(|(part, content)| content.map(|content| (part.section.as_str(), content)))
        .collect();
    // The listing's header fields are all a message's text needs of its
    // header block besides the sender and recipients stored already.
    let header = session
        .fetch_uids(&[location.uid])?
        .into_iter()
        .next()
        .ok_or(Error::MessageGone(id))?
        .header;
    keys::received_headers(ctx.shared, ctx.account, &header)?;
    let shape = structure::structure(root, &|section| fetched.contains_key(section));
    let body = parse::body_from_structure(id, &header, &shape, |section| {
        fetched.get(section).map(Vec::as_slice)
    });
    let mut storage = ctx.lock()?;
    let summary = storage
        .set_message_text(id, &text_of(&body))?
        .ok_or(Error::MessageGone(id))?;
    storage.publish(Event::MessagesUpserted(vec![summary]));
    Ok(body)
}

/// Select the message and return its structure and matching generation.
/// Take the snapshot before SELECT, which can itself race a replacement.
fn structure_of(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
) -> Result<(BodyPart, u64), Error> {
    let (cached, generation) = {
        let storage = ctx.lock()?;
        (
            storage.message_structure(id)?,
            storage
                .attachment_generation(id)?
                .ok_or(Error::MessageGone(id))?,
        )
    };
    enter_message(session, ctx, id, location)?;
    if let Some(root) = cached.as_deref().and_then(structure::decode) {
        return Ok((root, generation));
    }
    fetch_structure(session, ctx, id, location, generation)
}

fn fetch_structure(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
    generation: u64,
) -> Result<(BodyPart, u64), Error> {
    let root = session
        .fetch_structure(location.uid)?
        .ok_or(Error::MessageGone(id))?;
    let bytes = structure::encode(&root);
    let mut storage = ctx.lock()?;
    if storage.attachment_generation(id)? != Some(generation) {
        return Err(Error::MessageGone(id));
    }
    let generation = if let Some(bytes) = bytes {
        storage.set_message_structure(id, bytes)?;
        storage
            .attachment_generation(id)?
            .ok_or(Error::MessageGone(id))?
    } else {
        generation
    };
    Ok((root, generation))
}

/// One part of the message, decoded, kept in the part cache.
fn fetch_part(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
    part: &PartId,
) -> Result<Vec<u8>, Error> {
    let (root, generation) = structure_of(session, ctx, id, location)?;
    let found = structure::find(&root, &part.0)
        .ok_or_else(|| protocol(format!("message {id} has no part {}", part.0)))?;
    let data = session
        .fetch_sections(location.uid, &[found])?
        .into_iter()
        .next()
        .flatten()
        .ok_or(Error::MessageGone(id))?;
    let mut storage = ctx.lock()?;
    if storage.attachment_generation(id)? != Some(generation) {
        return Err(Error::MessageGone(id));
    }
    storage.set_message_part(id, part, data.clone())?;
    storage.prune_parts(ctx.shared.options.part_cache_bytes)?;
    Ok(data)
}

/// The bytes of a range of one part, decoded. The server cuts the range
/// itself where it can; nothing is cached, since only whole parts are.
fn fetch_part_range(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
    part: &PartId,
    offset: u64,
    length: u64,
) -> Result<Vec<u8>, Error> {
    let (root, _) = structure_of(session, ctx, id, location)?;
    let found = structure::find(&root, &part.0)
        .ok_or_else(|| protocol(format!("message {id} has no part {}", part.0)))?;
    session
        .fetch_section_range(location.uid, found, offset, length)?
        .ok_or(Error::MessageGone(id))
}

/// Stores the next `count` messages below where the mailbox's history
/// starts, and records where it starts then and whether still older ones may
/// wait. Messages of the page that are stored already (found by a search, or
/// for a conversation) are brought up to date instead; a page of nothing
/// else brings the person no older mail, so a longer one follows it.
///
/// What the server lists decides where a page ends and which messages are
/// gone. An answer to the `FETCH` can be missing, or unreadable, for a
/// message that is still there.
fn older(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    mailbox: MailboxId,
    count: u32,
) -> Result<(), Error> {
    let Some(stored) = ctx.lock()?.mailbox(mailbox)? else {
        return Err(Error::MailboxNotFound(mailbox));
    };
    let Some(before) = stored.history_from else {
        // Nothing read to go back from: the first sync reads the newest.
        return Ok(());
    };
    let uid_validity = session.enter(&stored.remote)?;
    if stored.uid_validity != Some(uid_validity) {
        // Renumbered: the next sync starts the mailbox over.
        return Ok(());
    }
    let keywords = !session.features().gmail;
    let mut count = usize::try_from(count.max(1)).unwrap_or(usize::MAX);
    let mut last = before.saturating_sub(1);
    let mut listed = session.search_uids(1..=last)?;
    loop {
        let page = listed.split_off(listed.len().saturating_sub(count));
        let from = page
            .first()
            .filter(|_| !listed.is_empty())
            .map_or(1, |oldest| *oldest);
        let fetched = session.fetch_uids(&page)?;
        let mut messages: Vec<NewMessage> = fetched.iter().map(parse::envelope).collect();
        let mut storage = ctx.lock()?;
        sync::follow_page(
            &mut storage,
            ctx.account,
            mailbox,
            from..=last,
            page,
            &fetched,
            keywords,
        )?;
        sync::keep_changes(&mut storage, ctx.account, mailbox, &mut messages)?;
        let inserted = storage.insert_messages(mailbox, messages)?;
        let grown = !inserted.added.is_empty();
        let announced: Vec<MessageSummary> = inserted
            .added
            .into_iter()
            .chain(inserted.rethreaded)
            .collect();
        if !announced.is_empty() {
            storage.publish(Event::MessagesUpserted(announced));
        }
        storage.set_mailbox_history_from(mailbox, from)?;
        storage.set_mailbox_has_older(mailbox, from > 1)?;
        if grown || from <= 1 {
            return Ok(());
        }
        last = from.saturating_sub(1);
        count = count.saturating_mul(2);
    }
}

/// Searches the mailboxes on the server and stores the hits not stored
/// yet. Answers the newest `limit` hits of each mailbox, as stored, newest
/// first.
///
/// A server with MULTISEARCH answers for every mailbox in one command, and
/// only a mailbox with hits that are not stored yet is selected after it;
/// any other server is asked mailbox by mailbox.
fn search(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    mailboxes: &[MailboxId],
    criteria: &SearchCriteria,
    limit: u32,
) -> Result<Vec<MessageSummary>, Error> {
    let keep = usize::try_from(limit).unwrap_or(usize::MAX);
    // Ages are dates unless the server takes them as they are (WITHIN).
    let criteria = if session.features().within {
        Cow::Borrowed(criteria)
    } else {
        Cow::Owned(criteria.resolve_relative(ctx.shared.clock.now()))
    };
    let mut targets: Vec<(MailboxId, StoredMailbox)> = Vec::new();
    for &mailbox in mailboxes {
        if let Some(stored) = ctx.lock()?.mailbox(mailbox)?
            && stored.mailbox.selectable
        {
            targets.push((mailbox, stored));
        }
    }
    let mut found: Vec<MessageSummary> = Vec::new();
    let remotes: Vec<String> = targets
        .iter()
        .map(|(_, stored)| stored.remote.clone())
        .collect();
    let together = if remotes.len() > 1 {
        session.search_mailboxes(&remotes, &criteria, limit)?
    } else {
        None
    };
    for (mailbox, stored) in &targets {
        let hits = match &together {
            Some(answers) => {
                let Some(hit) = answers.iter().find(|hit| hit.remote == stored.remote) else {
                    continue;
                };
                Hits {
                    uid_validity: hit.uid_validity,
                    uids: hit.uids.clone(),
                    chained: None,
                    selected: false,
                }
            }
            None => {
                let uid_validity = session.enter(&stored.remote)?;
                if stored.uid_validity != Some(uid_validity) {
                    // Renumbered: what is stored cannot be matched with the
                    // server's uids until the next sync starts the mailbox
                    // over.
                    continue;
                }
                // The newest hits come without the server listing the
                // others, and where it can, with their envelopes in the same
                // round trip.
                let chained = session.search_fetch(&criteria, limit)?;
                let uids = match &chained {
                    Some(messages) => messages.iter().map(|message| message.uid).collect(),
                    None => session.search_newest(&criteria, limit)?,
                };
                Hits {
                    uid_validity,
                    uids,
                    chained,
                    selected: true,
                }
            }
        };
        if stored.uid_validity != Some(hits.uid_validity) {
            continue;
        }
        store_hits(session, ctx, *mailbox, stored, hits, &mut found)?;
    }
    found.sort_unstable_by(|a, b| b.date.cmp(&a.date).then(b.id.cmp(&a.id)));
    found.truncate(keep);
    Ok(found)
}

/// What a search found in one mailbox.
struct Hits {
    uid_validity: u32,
    /// The newest hits, uid ascending.
    uids: Vec<Uid>,
    /// Their envelopes, when the answer came with them.
    chained: Option<Vec<RemoteMessage>>,
    /// Whether the session has the mailbox selected.
    selected: bool,
}

/// Stores the hits of `mailbox` that are not stored yet and adds all of
/// them, as stored, to `found`.
fn store_hits(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    mailbox: MailboxId,
    stored: &StoredMailbox,
    hits: Hits,
    found: &mut Vec<MessageSummary>,
) -> Result<(), Error> {
    let Hits {
        uids,
        chained,
        selected,
        ..
    } = hits;
    let (Some(&lowest), Some(&highest)) = (uids.first(), uids.last()) else {
        return Ok(());
    };
    let known: HashMap<Uid, MessageId> = ctx
        .lock()?
        .refs_in(mailbox, lowest..=highest)?
        .into_iter()
        .map(|message| (message.uid, message.id))
        .collect();
    let known_ids: Vec<MessageId> = uids
        .iter()
        .filter_map(|uid| known.get(uid).copied())
        .collect();
    let fetched: Vec<NewMessage> = match chained {
        Some(messages) => messages
            .iter()
            .filter(|message| !known.contains_key(&message.uid))
            .map(parse::envelope)
            .collect(),
        None => {
            let missing: Vec<Uid> = uids
                .iter()
                .copied()
                .filter(|uid| !known.contains_key(uid))
                .collect();
            if missing.is_empty() {
                Vec::new()
            } else {
                if !selected {
                    session.enter(&stored.remote)?;
                }
                session
                    .fetch_uids(&missing)?
                    .iter()
                    .map(parse::envelope)
                    .collect()
            }
        }
    };
    let mut storage = ctx.lock()?;
    found.extend(storage.summaries(&known_ids)?);
    if !fetched.is_empty() {
        let inserted = storage.insert_messages(mailbox, fetched)?;
        let announced: Vec<MessageSummary> = inserted
            .added
            .iter()
            .cloned()
            .chain(inserted.rethreaded)
            .collect();
        if !announced.is_empty() {
            storage.publish(Event::MessagesUpserted(announced));
        }
        found.extend(inserted.added);
    }
    Ok(())
}

/// Every quota root a mailbox names: the inbox's first (its refusal is the
/// answer), then each other stored mailbox's. A root several mailboxes
/// share is reported once.
fn quota_roots(session: &mut dyn MailSession, ctx: &Ctx<'_>) -> Result<Vec<QuotaRoot>, Error> {
    if !session.features().quota {
        return Err(unsupported("the server does not offer QUOTA"));
    }
    let mut roots = session.quota_roots("INBOX")?;
    let others: Vec<String> = ctx
        .lock()?
        .mailboxes(Some(ctx.account))?
        .into_iter()
        .filter(|stored| {
            stored.mailbox.selectable
                && !stored.local
                && !crate::ops::is_placeholder(&stored.remote)
                && !stored.remote.eq_ignore_ascii_case("INBOX")
        })
        .map(|stored| stored.remote)
        .collect();
    for remote in others {
        match session.quota_roots(&remote) {
            Ok(found) => {
                for root in found {
                    if !roots.iter().any(|known| known.root == root.root) {
                        roots.push(root);
                    }
                }
            }
            // A mailbox whose roots the server will not tell leaves the
            // others' answers standing; a lost connection ends the lot.
            Err(error) if error.kind != RemoteErrorKind::Unreachable => {
                log::debug!(
                    "account {}: no quota roots for {remote}: {error}",
                    ctx.account
                );
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(roots)
}

/// Finds the members of the conversation of the stored messages with these
/// `links` in every stored mailbox, by the `Message-ID`, `References` and
/// `In-Reply-To` headers, and stores those not stored yet.
fn thread(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    links: &[ThreadLinks],
) -> Result<(), Error> {
    let mut ids: Vec<String> = links
        .iter()
        .flat_map(|link| {
            link.message_id
                .iter()
                .chain(&link.in_reply_to)
                .chain(&link.references)
        })
        .cloned()
        .collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Ok(());
    }
    let mailboxes = ctx.lock()?.mailboxes(Some(ctx.account))?;
    for stored in mailboxes {
        let mailbox = stored.mailbox.id;
        if !stored.mailbox.selectable || stored.local || crate::ops::is_placeholder(&stored.remote)
        {
            continue;
        }
        let uid_validity = session.enter(&stored.remote)?;
        if stored.uid_validity != Some(uid_validity) {
            // Renumbered: the next sync starts the mailbox over.
            continue;
        }
        let uids = session.search_thread(&ids)?;
        let (Some(&lowest), Some(&highest)) = (uids.first(), uids.last()) else {
            continue;
        };
        let known: HashSet<Uid> = ctx
            .lock()?
            .refs_in(mailbox, lowest..=highest)?
            .into_iter()
            .map(|message| message.uid)
            .collect();
        let missing: Vec<Uid> = uids
            .into_iter()
            .filter(|uid| !known.contains(uid))
            .collect();
        if missing.is_empty() {
            continue;
        }
        let fetched: Vec<NewMessage> = session
            .fetch_uids(&missing)?
            .iter()
            .map(parse::envelope)
            .collect();
        let mut storage = ctx.lock()?;
        let inserted = storage.insert_messages(mailbox, fetched)?;
        let announced: Vec<MessageSummary> = inserted
            .added
            .into_iter()
            .chain(inserted.rethreaded)
            .collect();
        if !announced.is_empty() {
            storage.publish(Event::MessagesUpserted(announced));
        }
    }
    Ok(())
}
