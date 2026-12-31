//! Answering the engine's requests over an IMAP session: message content,
//! older mail, server-side search and quotas. What a request downloads is
//! kept and announced, so no server is asked twice for it.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use fluxmail_proto::SearchCriteria;
use fluxmail_proto::{Event, MailboxId, MessageBody, MessageId, MessageSummary, PartId, QuotaRoot};

use super::{archive, export, structure, sync};
use crate::driver::{Reply, Request, SearchApproval, StructureOf, Structures, keep_body, text_of};
use crate::engine::keys;
use crate::shared::{Ctx, Locked};
use crate::{
    BodyPart, Error, MailSession, MessageLocation, NewMessage, RemoteError, RemoteErrorKind,
    RemoteMessage, Storage, StoredMailbox, ThreadLinks, Uid, parse,
};

/// Answers `request` over `session`.
pub(super) fn answer(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    request: &Request,
) -> Result<Reply, Error> {
    match request {
        Request::Structures { remote, messages } => {
            structures(session, ctx, remote, messages).map(Reply::Structures)
        }
        Request::Body { id, location } => {
            body(session, ctx, *id, location).map(|found| Reply::Body(Box::new(found)))
        }
        Request::Source { id, location } => source(session, ctx, *id, location).map(Reply::Source),
        Request::Part {
            id,
            location,
            part,
            cache,
        } => fetch_part(session, ctx, *id, location, part, *cache).map(Reply::Part),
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
        Request::Archive { mailbox, count } => {
            archive::batch(session, ctx, *mailbox, *count).map(Reply::Archived)
        }
        Request::OpenArchived { mailbox, remote } => {
            open_archived(session, ctx, *mailbox, remote).map(Reply::Found)
        }
        Request::List {
            mailbox, criteria, ..
        } => export::list(session, ctx, *mailbox, criteria).map(|ids| Reply::Listed(ids, None)),
        Request::Heads { mailbox, ids } => {
            export::heads(session, ctx, *mailbox, ids).map(Reply::Heads)
        }
        Request::Raw { mailbox, id } => export::raw(session, ctx, *mailbox, id).map(Reply::Raw),
        Request::Search {
            mailboxes,
            criteria,
            limit,
            approval,
        } => search(session, ctx, mailboxes, criteria, *limit, approval.as_ref()).map(Reply::Found),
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
/// Returns the generation of the source that UID names.
pub(super) fn enter_message(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
) -> Result<u64, Error> {
    let uid_validity = session.enter(&location.remote)?;
    let storage = ctx.lock()?;
    if !is_at(&*storage, id, location, uid_validity)? {
        return Err(Error::MessageGone(id));
    }
    storage
        .attachment_generation(id)?
        .ok_or(Error::MessageGone(id))
}

/// Whether the uid of `location`, in the mailbox entered with
/// `uid_validity`, still names the message.
fn is_at(
    storage: &dyn Storage,
    id: MessageId,
    location: &MessageLocation,
    uid_validity: u32,
) -> Result<bool, Error> {
    Ok(storage
        .mailbox(location.mailbox)?
        .is_some_and(|mailbox| mailbox.uid_validity == Some(uid_validity))
        && storage.message_location(id)?.is_some_and(|current| {
            current.mailbox == location.mailbox
                && current.remote == location.remote
                && current.uid == location.uid
        }))
}

/// Caches the structures of those `messages` that are where they were when
/// they were asked for.
fn structures(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    remote: &str,
    messages: &[StructureOf],
) -> Result<Structures, Error> {
    let mut stored = false;
    let mut described = Vec::new();
    let mut omitted = Vec::new();
    let Some(first) = messages.first() else {
        return Ok(Structures::Answered {
            stored,
            described,
            omitted,
        });
    };
    let uid_validity = session.enter(remote).map_err(|error| {
        // Refusing the mailbox, for good or for now ([INUSE]), says nothing
        // of its messages' structures nor of the account's other mailboxes.
        if error.is_refusal() || error.kind == RemoteErrorKind::Deferred {
            Error::MailboxUnusable(first.location.mailbox)
        } else {
            error.into()
        }
    })?;
    let mut asked = Vec::with_capacity(messages.len());
    {
        let storage = ctx.lock()?;
        for message in messages {
            if message.location.remote == remote
                && is_at(&*storage, message.id, &message.location, uid_validity)?
                && storage.attachment_generation(message.id)? == Some(message.generation)
            {
                asked.push(message);
            }
        }
    }
    if asked.is_empty() {
        return Ok(Structures::Answered {
            stored,
            described,
            omitted,
        });
    }
    let uids: Vec<Uid> = asked.iter().map(|message| message.location.uid).collect();
    let found: HashMap<Uid, BodyPart> = match session.fetch_structures(&uids) {
        Ok(found) => found.into_iter().collect(),
        // Failures of the moment, Deferred ([SERVERBUG]) and OverQuota
        // ([LIMIT]), settle nothing about the messages.
        Err(error)
            if matches!(
                error.kind,
                RemoteErrorKind::Deferred | RemoteErrorKind::OverQuota
            ) =>
        {
            return Ok(Structures::PutOff);
        }
        Err(error) if error.is_refusal() => return Ok(Structures::Refused),
        Err(error) => return Err(error.into()),
    };
    let mut storage = ctx.lock()?;
    for message in asked {
        let Some(bytes) = found
            .get(&message.location.uid)
            .and_then(structure::encode)
            // One nested too deep to be read back tells nothing.
            .filter(|bytes| structure::decode(bytes).is_some())
        else {
            omitted.push(message.id);
            continue;
        };
        if storage.attachment_generation(message.id)? == Some(message.generation) {
            stored |= storage.set_message_structure(message.id, bytes)?;
            described.push(message.id);
        }
    }
    Ok(Structures::Answered {
        stored,
        described,
        omitted,
    })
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
        let generation = enter_message(session, ctx, id, location)?;
        return whole(session, ctx, id, location, generation);
    }
    let (root, generation) = structure_of(session, ctx, id, location)?;
    // One the server cannot describe is read whole; a message that is gone
    // then says so.
    let Some(root) = root else {
        return whole(session, ctx, id, location, generation);
    };
    if let Some((media, subtype)) = root.mime_type.split_once('/')
        && parse::protected_type(
            media,
            subtype,
            root.params
                .iter()
                .find_map(|(name, value)| (name == "protocol").then_some(value.as_str())),
        )
    {
        return whole(session, ctx, id, location, generation);
    }
    let shape = structure::structure(&root, &|_| false);
    let wanted = parse::body_sections(&shape);
    if structure::weight(&root, &wanted) < limit || parse::holds_container(&shape) {
        return whole(session, ctx, id, location, generation);
    }
    text_only(session, ctx, id, location, (&root, generation), &wanted)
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
        let generation = enter_message(session, ctx, id, location)?;
        whole(session, ctx, id, location, generation)?;
        return Ok(());
    }
    let (root, generation) = structure_of(session, ctx, id, location)?;
    let Some(root) = root.filter(|root| !root.parts.is_empty()) else {
        return Ok(());
    };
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
    text_only(session, ctx, id, location, (&root, generation), &wanted)?;
    Ok(())
}

/// The message's raw bytes, kept as its body.
fn source(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
) -> Result<Vec<u8>, Error> {
    let generation = enter_message(session, ctx, id, location)?;
    let raw = download(session, id, location)?;
    keep(ctx, id, generation, raw.clone())?;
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
fn whole(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
    generation: u64,
) -> Result<MessageBody, Error> {
    let raw = download(session, id, location)?;
    keep(ctx, id, generation, raw)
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

/// Keeps the message's raw bytes with its text and announces it, unless the
/// message has another source than `generation` by now; returns what the
/// bytes hold.
fn keep(ctx: &Ctx<'_>, id: MessageId, generation: u64, raw: Vec<u8>) -> Result<MessageBody, Error> {
    let (body, listing) = parse::body_and_listing(id, &raw);
    let text = text_of(&body);
    let mut storage = ctx.lock()?;
    let current = storage
        .attachment_generation(id)?
        .ok_or(Error::MessageGone(id))?;
    if current != generation {
        return Ok(body);
    }
    // The text and the files the structure really holds replace what the
    // listing guessed.
    let summary =
        keep_body(&mut storage, id, raw, &text, listing)?.ok_or(Error::MessageGone(id))?;
    storage.publish(Event::MessagesUpserted(vec![summary]));
    Ok(body)
}

/// Downloads a heavy message's text parts only, keeps their text and
/// announces it. The message's files stay on the server; each is fetched,
/// and cached, when asked for. `root` comes with the generation it is the
/// structure of: what was read of a source replaced since is not kept.
fn text_only(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
    (root, generation): (&BodyPart, u64),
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
    let current = storage
        .attachment_generation(id)?
        .ok_or(Error::MessageGone(id))?;
    if current != generation {
        return Ok(body);
    }
    // The text settles which files the HTML embeds. A whole message stored
    // meanwhile has said more.
    if fetched.len() == parts.len() && storage.body_len(id)?.is_none() {
        storage.index_attachments(id, None, parse::listing_from_parts(&shape, &body))?;
    }
    let summary = storage
        .set_message_text(id, &text_of(&body))?
        .ok_or(Error::MessageGone(id))?;
    storage.publish(Event::MessagesUpserted(vec![summary]));
    Ok(body)
}

/// Select the message and return its structure and matching generation.
/// Take the snapshot before SELECT, which can itself race a replacement.
/// No structure when the server gives none: the message is gone, or the
/// server cannot describe it.
fn structure_of(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
) -> Result<(Option<BodyPart>, u64), Error> {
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
        return Ok((Some(root), generation));
    }
    fetch_structure(session, ctx, id, location, generation)
}

/// Asks for the structure and caches it, unless the message has another
/// source by now: the answer is still right for the uid that was selected.
fn fetch_structure(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
    generation: u64,
) -> Result<(Option<BodyPart>, u64), Error> {
    let Some(root) = session.fetch_structure(location.uid)? else {
        return Ok((None, generation));
    };
    let bytes = structure::encode(&root);
    let mut storage = ctx.lock()?;
    if storage.attachment_generation(id)? != Some(generation) {
        return Ok((Some(root), generation));
    }
    if let Some(bytes) = bytes {
        storage.set_message_structure(id, bytes)?;
    }
    // Replacing a cached structure that could not be read changes it.
    let generation = storage.attachment_generation(id)?.unwrap_or(generation);
    Ok((Some(root), generation))
}

/// Cache a decoded part only if requested and its source is still current.
fn fetch_part(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    id: MessageId,
    location: &MessageLocation,
    part: &PartId,
    cache: bool,
) -> Result<Vec<u8>, Error> {
    let (root, generation) = structure_of(session, ctx, id, location)?;
    let root = root.ok_or(Error::MessageGone(id))?;
    let found = structure::find(&root, &part.0)
        .ok_or_else(|| protocol(format!("message {id} has no part {}", part.0)))?;
    let data = session
        .fetch_sections(location.uid, &[found])?
        .into_iter()
        .next()
        .flatten()
        .ok_or(Error::MessageGone(id))?;
    if cache {
        let mut storage = ctx.lock()?;
        if storage.attachment_generation(id)? == Some(generation) {
            storage.cache_part(id, part, &data)?;
        }
    }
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
    let root = root.ok_or(Error::MessageGone(id))?;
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
        if storage.set_mailbox_has_older(mailbox, from > 1)? {
            sync::announce_mailboxes(&storage, ctx.account)?;
        }
        if grown || from <= 1 {
            return Ok(());
        }
        last = from.saturating_sub(1);
        count = count.saturating_mul(2);
    }
}

/// Whether the account may read `stored`, as far as its server tells.
fn readable(stored: &StoredMailbox) -> bool {
    stored.mailbox.selectable && stored.mailbox.rights.is_none_or(|rights| rights.read)
}

/// Selects one of several mailboxes to search and returns its UIDVALIDITY.
/// `None` when the server refuses it or puts it off, which keeps nobody
/// from searching the others; the first such answer is left in `refused`.
fn enter_one(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    remote: &str,
    refused: &mut Option<RemoteError>,
) -> Result<Option<u32>, Error> {
    match session.enter(remote) {
        Ok(uid_validity) => Ok(Some(uid_validity)),
        Err(error) if error.is_refusal() || error.kind == RemoteErrorKind::Deferred => {
            log::warn!(
                "account {}: not searching {remote}, which the server refused: {error}",
                ctx.account
            );
            refused.get_or_insert(error);
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

/// Searches the mailboxes on the server and stores the hits not stored
/// yet. Answers the newest `limit` hits of each mailbox, as stored, newest
/// first.
///
/// A server with MULTISEARCH answers for every mailbox in one command, and
/// only a mailbox with hits that are not stored yet is selected after it;
/// any other server is asked mailbox by mailbox. One it does not open is
/// left out, unless it opens none.
fn search(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    mailboxes: &[MailboxId],
    criteria: &SearchCriteria,
    limit: u32,
    approval: Option<&SearchApproval>,
) -> Result<Vec<MessageSummary>, Error> {
    let confirm = || approval.map_or(Ok(()), |approval| approval.check(ctx));
    let keep = usize::try_from(limit).unwrap_or(usize::MAX);
    // Ages are dates unless the server takes them as they are (WITHIN).
    let criteria = if session.features().within {
        Cow::Borrowed(criteria)
    } else {
        Cow::Owned(criteria.resolve_relative(ctx.shared.clock.now()))
    };
    let mut targets: Vec<StoredMailbox> = Vec::new();
    for &mailbox in mailboxes {
        if let Some(stored) = ctx.lock()?.mailbox(mailbox)?
            && readable(&stored)
        {
            targets.push(stored);
        }
    }
    let mut found: Vec<MessageSummary> = Vec::new();
    let remotes: Vec<String> = targets.iter().map(|stored| stored.remote.clone()).collect();
    let together = if remotes.len() > 1 {
        confirm()?;
        session.search_mailboxes(&remotes, &criteria, limit)?
    } else {
        None
    };
    let mut searched = together.is_some();
    let mut refused = None;
    for stored in &targets {
        confirm()?;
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
                let Some(uid_validity) = enter_one(session, ctx, &stored.remote, &mut refused)?
                else {
                    continue;
                };
                searched = true;
                if stored.uid_validity != Some(uid_validity) {
                    // Renumbered: what is stored cannot be matched with the
                    // server's uids until the next sync starts the mailbox
                    // over.
                    continue;
                }
                // SELECT just crossed the network. Check again before
                // sending any search criteria for the selected mailbox.
                confirm()?;
                // A server that supports chaining returns the newest hits
                // with their envelopes in the same round trip.
                let chained = session.search_fetch(&criteria, limit)?;
                let uids = match &chained {
                    Some(messages) => messages.iter().map(|message| message.uid).collect(),
                    None => {
                        confirm()?;
                        session.search_newest_while(&criteria, limit, &|| {
                            approval.is_none_or(|approval| approval.check_waiting().is_ok())
                        })?
                    }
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
        store_hits(
            session,
            ctx,
            stored,
            hits,
            &mut found,
            &mut refused,
            approval,
        )?;
    }
    if let Some(refused) = refused
        && !searched
    {
        return Err(refused.into());
    }
    found.sort_unstable_by(|a, b| b.date.cmp(&a.date).then(b.id.cmp(&a.id)));
    found.truncate(keep);
    Ok(found)
}

/// Stores the message an archive batch found under the uid `remote`.
fn open_archived(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    mailbox: MailboxId,
    remote: &str,
) -> Result<Vec<MessageSummary>, Error> {
    let (stored, coverage) = {
        let storage = ctx.lock()?;
        let Some(stored) = storage.mailbox(mailbox)? else {
            return Err(Error::MailboxNotFound(mailbox));
        };
        (stored, storage.archive_coverage(mailbox)?)
    };
    let uid_validity = session.enter(&stored.remote)?;
    let numbered = |epoch: Option<String>| epoch == Some(uid_validity.to_string());
    let mut found = Vec::new();
    // Under another numbering the uid names another message, or none.
    if stored.uid_validity != Some(uid_validity) || !numbered(coverage.map(|known| known.epoch)) {
        return Ok(found);
    }
    let uid = remote
        .parse()
        .map_err(|_| protocol(format!("{remote} is no uid")))?;
    let hits = Hits {
        uid_validity,
        uids: vec![uid],
        chained: None,
        selected: true,
    };
    store_hits(session, ctx, &stored, hits, &mut found, &mut None, None)?;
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

/// Stores the hits of the mailbox `stored` that are not stored yet and adds
/// all of them, as stored, to `found`. Only those stored already where the
/// server does not open the mailbox (see [`enter_one`]).
fn store_hits(
    session: &mut dyn MailSession,
    ctx: &Ctx<'_>,
    stored: &StoredMailbox,
    hits: Hits,
    found: &mut Vec<MessageSummary>,
    refused: &mut Option<RemoteError>,
    approval: Option<&SearchApproval>,
) -> Result<(), Error> {
    let mailbox = stored.mailbox.id;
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
            if missing.is_empty()
                || !(selected || enter_one(session, ctx, &stored.remote, refused)?.is_some())
            {
                Vec::new()
            } else {
                if let Some(approval) = approval {
                    approval.check(ctx)?;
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
    if let Some(approval) = approval {
        approval.check_in(ctx, &*storage)?;
    }
    found.extend(storage.summaries(&known_ids)?);
    if !fetched.is_empty() {
        let uids = arrived_since(stored, &fetched);
        let inserted = storage.insert_messages(mailbox, fetched)?;
        note_ahead(ctx, &storage, stored, &uids)?;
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

/// The uids of those of `fetched` that arrived after what the last sync of
/// `stored` read. A mailbox never synced has no news.
fn arrived_since(stored: &StoredMailbox, fetched: &[NewMessage]) -> Vec<Uid> {
    let Some(status) = stored.status else {
        return Vec::new();
    };
    let from = status.uid_next.unwrap_or(1);
    fetched
        .iter()
        .map(|message| message.uid)
        .filter(|&uid| uid >= from)
        .collect()
}

/// Notes the messages just stored at `uids` of `stored`, which the round that
/// reads them is to treat as news all the same.
fn note_ahead(
    ctx: &Ctx<'_>,
    storage: &Locked<'_>,
    stored: &StoredMailbox,
    uids: &[Uid],
) -> Result<(), Error> {
    let (Some(&lowest), Some(&highest)) = (uids.iter().min(), uids.iter().max()) else {
        return Ok(());
    };
    let noted: Vec<(MessageId, u64)> = storage
        .refs_in(stored.mailbox.id, lowest..=highest)?
        .into_iter()
        .filter(|message| uids.contains(&message.uid))
        .map(|message| (message.id, u64::from(message.uid)))
        .collect();
    ctx.signals.ahead.note_numbered(stored.mailbox.id, noted);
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
/// `In-Reply-To` headers, and stores those not stored yet. A mailbox the
/// server does not open is left out, unless it opens none.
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
    let mut searched = false;
    let mut refused = None;
    for stored in mailboxes {
        let mailbox = stored.mailbox.id;
        if !readable(&stored) || stored.local || crate::ops::is_placeholder(&stored.remote) {
            continue;
        }
        let Some(uid_validity) = enter_one(session, ctx, &stored.remote, &mut refused)? else {
            continue;
        };
        searched = true;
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
        let uids = arrived_since(&stored, &fetched);
        let mut storage = ctx.lock()?;
        let inserted = storage.insert_messages(mailbox, fetched)?;
        note_ahead(ctx, &storage, &stored, &uids)?;
        let announced: Vec<MessageSummary> = inserted
            .added
            .into_iter()
            .chain(inserted.rethreaded)
            .collect();
        if !announced.is_empty() {
            storage.publish(Event::MessagesUpserted(announced));
        }
    }
    match refused {
        Some(refused) if !searched => Err(refused.into()),
        _ => Ok(()),
    }
}
