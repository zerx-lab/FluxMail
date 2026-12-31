//! Filling the attachment index, newest first. The cursor belongs to the
//! scan, not to what it finds: a page of inaccessible messages still advances.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::{mem, slice};

use fluxmail_proto::{
    AccountId, AttachmentProgress, AttachmentRef, Event, MailboxId, MessageId, MessageSummary,
    ServerSettings,
};

use super::Engine;
use crate::driver::{Reply, Request, StructureOf, Structures, imap::structure};
use crate::{AttachmentListing, Error, MessageLocation, RemoteErrorKind, ops, parse};

mod archive;
mod compare;
mod leases;
pub(super) use leases::Leases;

/// Yield a continuation rather than monopolizing the sync worker once a page
/// has required this many network lookups. The worker answers other requests
/// between two of them. Each account whose server hung up on a message may
/// cost one more (see [`Engine::still_answers`]).
const REQUESTS_PER_PAGE: usize = 8;

/// How many messages of a mailbox one lookup asks for. Halving a failed
/// lookup down to its first message takes six, within `REQUESTS_PER_PAGE`:
/// every page is done with its first message, so the scan always advances.
const STRUCTURES_PER_REQUEST: usize = 32;

/// How many messages a page downloads whole. Between two pages the scan can
/// be stopped and tells how far it is.
const DOWNLOADS_PER_PAGE: usize = 4;

/// What a scan knows of an account whose server it may ask.
struct Asked {
    /// The server describes a message without sending it.
    describes: bool,
    /// The messages with operations still queued.
    busy: HashSet<MessageId>,
}

#[derive(Default)]
struct Scan {
    offline: HashSet<AccountId>,
    /// Mailboxes the server does not open or read from at present; their
    /// account is still there.
    unusable: HashSet<MailboxId>,
    /// Mailboxes with a message the server put off when asked for it alone.
    put_off: HashSet<MailboxId>,
    /// Accounts with a mailbox that is unusable for being put off.
    waiting: HashSet<AccountId>,
    /// The last message of each account that its server described.
    described: HashMap<AccountId, Wanted>,
    /// Messages the server hung up on when asked for each alone.
    dropped: Vec<Wanted>,
    /// The accounts whose servers may be asked.
    asked: HashMap<AccountId, Asked>,
}

impl Scan {
    /// Notes what a failed lookup says is not worth asking again. Fails
    /// itself when the failure is not the server's.
    fn give_up(&mut self, account: AccountId, error: Error) -> Result<(), Error> {
        match error {
            Error::Storage(_) | Error::Poisoned => return Err(error),
            Error::MailboxUnusable(mailbox) => {
                self.unusable.insert(mailbox);
            }
            Error::MessageGone(_) | Error::MessageNotFound(_) => {}
            // Connection, login and worker failures apply to the account.
            // Still list its stored messages and other accounts.
            _ => {
                self.offline.insert(account);
            }
        }
        Ok(())
    }
}

/// Whether a failed download may be for what the message is, and says
/// nothing of the others of its account.
fn concerns_message(error: &Error) -> bool {
    match error {
        Error::MessageBusy(_) => true,
        Error::Remote(error) => matches!(
            error.kind,
            RemoteErrorKind::Protocol
                | RemoteErrorKind::InvalidInput
                | RemoteErrorKind::Unsupported
        ),
        _ => false,
    }
}

/// A message only its server knows the files of.
struct Wanted {
    /// Its place among the page's candidates.
    position: usize,
    /// The server describes it; else it has to be downloaded.
    described: bool,
    id: MessageId,
    has_files: bool,
    location: MessageLocation,
    generation: u64,
    token: u64,
}

enum Local {
    Listed,
    /// Neither the message nor its structure is stored.
    Missing,
    /// The message changed meanwhile, or is gone.
    Changed,
}

impl Engine {
    pub(super) fn retry_attachments(&self, account: Option<AccountId>) -> Result<(), Error> {
        Ok(self.shared.lock()?.retry_attachments(account)?)
    }

    /// Lists the files of up to `limit` waiting messages. A message leaves
    /// the queue with its listing, even an empty or incomplete one; only a
    /// failure that may pass keeps it waiting. Only IMAP servers describe a
    /// message: those of other accounts wait for a body, which `download`
    /// asks for.
    pub(super) fn refresh_attachment_index(
        &self,
        account: Option<AccountId>,
        before: Option<MessageId>,
        limit: u32,
        cached_only: Vec<AccountId>,
        download: bool,
    ) -> Result<AttachmentProgress, Error> {
        if limit == 0 {
            return Ok(AttachmentProgress {
                cached_only,
                ..AttachmentProgress::default()
            });
        }
        let limit = limit.min(Self::MAX_PAGE_SIZE);
        let candidates = {
            let storage = self.shared.lock()?;
            if let Some(id) = before
                && !storage
                    .message_location(id)?
                    .is_some_and(|location| account.is_none_or(|a| a == location.account))
            {
                return Err(Error::MessageNotFound(id));
            }
            storage.attachment_pending(account, before, limit + 1)?
        };
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let mut scan = Scan {
            offline: cached_only.into_iter().collect(),
            ..Scan::default()
        };
        let mut failed = Vec::new();
        let mut wanted = Vec::new();
        let mut whole = Vec::new();
        let mut cut = None;
        for (position, message) in candidates.iter().take(limit).enumerate() {
            if whole.len() == DOWNLOADS_PER_PAGE {
                cut = Some(position);
                break;
            }
            match self.list_local(message.id, message.has_attachments == Some(true), None)? {
                Local::Listed => {}
                Local::Changed => failed.push(position),
                Local::Missing => match self.locate(position, message, download, &mut scan)? {
                    Some(message) if message.described => wanted.push(message),
                    Some(message) => whole.push(message),
                    None => failed.push(position),
                },
            }
        }
        let unasked = self.list_remote(batches(wanted), &mut scan, &mut failed)?;
        self.download(whole, &mut scan, &mut failed)?;
        // Messages from the first unasked one on are visited again.
        let unasked = unasked.into_iter().chain(cut).min();
        let end = unasked.unwrap_or(limit).min(candidates.len());
        let more = unasked.is_some() || candidates.len() > limit;
        let next = more
            .then(|| candidates.get(end.checked_sub(1)?).map(|last| last.id))
            .flatten();
        let unavailable = failed.iter().filter(|&&position| position < end).count();
        let mut cached_only: Vec<AccountId> = scan.offline.into_iter().collect();
        cached_only.sort_unstable();
        Ok(AttachmentProgress {
            next,
            unavailable: u32::try_from(unavailable).unwrap_or(u32::MAX),
            listed: u32::try_from(end.saturating_sub(unavailable)).unwrap_or(u32::MAX),
            cached_only,
        })
    }

    /// A workflow with a known message does not need an account-wide scan.
    /// Reuse the catalog's visibility, inline-part and opaque-envelope rules.
    pub(super) fn local_message_files(
        &self,
        account: AccountId,
        message: MessageId,
    ) -> Result<Option<fluxmail_proto::AttachmentMatch>, Error> {
        let location = {
            let storage = self.shared.lock()?;
            let location = storage
                .message_location(message)?
                .filter(|location| location.account == account)
                .ok_or(Error::MessageNotFound(message))?;
            if let Some(group) = storage.message_files(message)? {
                return Ok(Some(group));
            }
            location
        };
        if !matches!(
            self.list_local(message, location.has_attachments == Some(true), None)?,
            Local::Listed
        ) {
            return Ok(None);
        }
        let storage = self.shared.lock()?;
        Ok(storage.message_files(message)?.filter(|group| {
            group.group.message.id == message && group.group.message.account == account
        }))
    }

    pub(super) fn record_attachment_use(&self, source: &AttachmentRef) -> Result<(), Error> {
        if source.part.0.starts_with(super::keys::PROTECTED_PART) {
            return Ok(());
        }
        let mut storage = self.shared.lock()?;
        if !storage.attachment_member(source)? {
            // Reader actions can precede the first scan. Never fetch from the
            // server or publish a listing for a non-attachment reader part.
            drop(storage);
            if !matches!(
                self.list_local(source.message, true, Some(source))?,
                Local::Listed
            ) {
                return Ok(());
            }
            storage = self.shared.lock()?;
            if !storage.attachment_member(source)? {
                return Ok(());
            }
        }
        storage.record_attachment_use(source.message, &source.part, source.generation)?;
        storage.publish(Event::AttachmentChanged {
            change: fluxmail_proto::AttachmentChange::RecentUsage,
        });
        Ok(())
    }

    /// Lists the files from what is stored of the message.
    fn list_local(
        &self,
        id: MessageId,
        has_files: bool,
        required: Option<&AttachmentRef>,
    ) -> Result<Local, Error> {
        let (token, raw, cached) = {
            let storage = self.shared.lock()?;
            if let Some(source) = required
                && storage.attachment_generation(id)? != Some(source.generation)
            {
                return Ok(Local::Changed);
            }
            let Some(token) = storage.attachment_token(id)? else {
                return Ok(Local::Changed);
            };
            let raw = storage.message_body(id)?;
            let cached = if raw.is_none() {
                storage.message_structure(id)?
            } else {
                None
            };
            (token, raw, cached)
        };
        let listing = if let Some(raw) = raw {
            parse::files_of(id, &raw)
        } else if let Some(root) = cached.as_deref().and_then(structure::decode) {
            parse::listing_from_structure(id, &structure::structure(&root, &|_| false), has_files)
        } else {
            return Ok(Local::Missing);
        };
        if required.is_some_and(|source| !listing.files.iter().any(|file| file.part == source.part))
        {
            return Ok(Local::Changed);
        }
        self.publish(id, token, listing)
    }

    fn publish(
        &self,
        id: MessageId,
        token: u64,
        listing: AttachmentListing,
    ) -> Result<Local, Error> {
        let published = self
            .shared
            .lock()?
            .index_attachments(id, Some(token), listing)?;
        // A stale parse is left for a later pass, never a negative hit.
        Ok(if published {
            Local::Listed
        } else {
            Local::Changed
        })
    }

    /// Where to ask for the structure of `message`, or for the whole of it
    /// if its server tells no structure and `download` allows it; `None`
    /// when there is no asking at present.
    fn locate(
        &self,
        position: usize,
        message: &MessageSummary,
        download: bool,
        scan: &mut Scan,
    ) -> Result<Option<Wanted>, Error> {
        let (id, account) = (message.id, message.account);
        if scan.offline.contains(&account) {
            return Ok(None);
        }
        let storage = self.shared.lock()?;
        let asked = match scan.asked.entry(account) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(unknown) => {
                let settings = storage
                    .account(account)?
                    .and_then(|account| account.settings);
                let describes = matches!(settings, Some(ServerSettings::Imap(_)));
                if !describes && !(download && settings.is_some()) {
                    scan.offline.insert(account);
                    return Ok(None);
                }
                unknown.insert(Asked {
                    describes,
                    busy: ops::busy(&*storage, account)?,
                })
            }
        };
        let (Some(location), Some(generation), Some(token)) = (
            storage.message_location(id)?,
            storage.attachment_generation(id)?,
            storage.attachment_token(id)?,
        ) else {
            return Ok(None);
        };
        // A body stored since says more than the server's description.
        if location.local
            || location.account != account
            || asked.busy.contains(&id)
            || storage.body_len(id)?.is_some()
        {
            return Ok(None);
        }
        Ok(Some(Wanted {
            position,
            described: asked.describes,
            id,
            has_files: message.has_attachments == Some(true),
            location,
            generation,
            token,
        }))
    }

    /// Downloads `messages`, which lists their files. One that fails for
    /// what it is does not keep the others waiting; a second one in a row
    /// says that it is the account's server.
    fn download(
        &self,
        messages: Vec<Wanted>,
        scan: &mut Scan,
        failed: &mut Vec<usize>,
    ) -> Result<(), Error> {
        let mut faltering = HashSet::new();
        for message in messages {
            let account = message.location.account;
            if scan.offline.contains(&account) {
                failed.push(message.position);
                continue;
            }
            let request = Request::Body {
                id: message.id,
                location: message.location,
            };
            let Err(error) = self.shared.ask(account, request) else {
                faltering.remove(&account);
                continue;
            };
            failed.push(message.position);
            if !concerns_message(&error) || !faltering.insert(account) {
                scan.give_up(account, error)?;
            }
        }
        Ok(())
    }

    /// Asks the server for the structures of `messages`, all of the mailbox
    /// `location` is in.
    fn look_up(
        &self,
        location: &MessageLocation,
        messages: &[Wanted],
    ) -> Result<Structures, Error> {
        let request = Request::Structures {
            remote: location.remote.clone(),
            messages: messages
                .iter()
                .map(|message| StructureOf {
                    id: message.id,
                    location: message.location.clone(),
                    generation: message.generation,
                })
                .collect(),
        };
        self.shared
            .ask(location.account, request)
            .and_then(Reply::structures)
    }

    /// Whether the server of `account` still describes a message it
    /// described earlier in the scan. An answer from before it hung up on
    /// another one does not tell that message from an outage.
    fn still_answers(&self, account: AccountId, scan: &mut Scan) -> Result<bool, Error> {
        if scan.offline.contains(&account) {
            return Ok(false);
        }
        let Some(mut known) = scan.described.remove(&account) else {
            // It takes logins and hangs up on every lookup, as a proxy whose
            // backend is down: going on would log in for each message left.
            // The cost: messages that each crash the server, when a page
            // starts with several, end the scan of their account.
            scan.offline.insert(account);
            return Ok(false);
        };
        {
            // Listing its files may have given it another generation.
            let storage = self.shared.lock()?;
            let (Some(location), Some(generation)) = (
                storage.message_location(known.id)?,
                storage.attachment_generation(known.id)?,
            ) else {
                return Ok(false);
            };
            if location.local || location.account != account {
                return Ok(false);
            }
            known.location = location;
            known.generation = generation;
        }
        match self.look_up(&known.location, slice::from_ref(&known)) {
            Ok(Structures::Answered { described, .. }) => Ok(described.contains(&known.id)),
            Ok(Structures::Refused | Structures::PutOff | Structures::Dropped) => Ok(false),
            Err(error) => {
                scan.give_up(account, error)?;
                Ok(false)
            }
        }
    }

    /// Asks for the structures of `batches` and lists their files. Returns
    /// the place of the first message there was no lookup left for.
    fn list_remote(
        &self,
        mut batches: VecDeque<Vec<Wanted>>,
        scan: &mut Scan,
        failed: &mut Vec<usize>,
    ) -> Result<Option<usize>, Error> {
        let mut requests = 0;
        // How many messages of an account were refused when asked for alone.
        let mut refused: HashMap<AccountId, usize> = HashMap::new();
        while requests < REQUESTS_PER_PAGE
            && let Some(mut batch) = batches.pop_front()
        {
            let Some(first) = batch.first() else {
                continue;
            };
            let (account, mailbox) = (first.location.account, first.location.mailbox);
            if scan.offline.contains(&account) || scan.unusable.contains(&mailbox) {
                failed.extend(batch.iter().map(|message| message.position));
                continue;
            }
            requests += 1;
            let answer = self.look_up(&first.location, &batch);
            // A second mailbox is put off: the server is failing, not the
            // mailbox. The next pages know only of accounts, and would find
            // that out anew for every few messages.
            if matches!(answer, Ok(Structures::PutOff)) && scan.waiting.contains(&account) {
                scan.offline.insert(account);
                failed.extend(batch.iter().map(|message| message.position));
                continue;
            }
            // One message can spoil the answer for all: find it.
            if batch.len() > 1
                && matches!(
                    answer,
                    Ok(Structures::Refused | Structures::PutOff | Structures::Dropped)
                )
            {
                let rest = batch.split_off(batch.len() / 2);
                batches.push_front(rest);
                batches.push_front(batch);
                continue;
            }
            let (described, omitted) = match answer {
                Ok(Structures::Answered {
                    described, omitted, ..
                }) => (described, omitted),
                Ok(Structures::Refused) => {
                    *refused.entry(account).or_default() += 1;
                    (Vec::new(), batch.iter().map(|message| message.id).collect())
                }
                Ok(Structures::PutOff) => {
                    // [SERVERBUG] or [LIMIT] may be about this message alone;
                    // over a second one, it is the mailbox that has to wait.
                    if !scan.put_off.insert(mailbox) {
                        scan.unusable.insert(mailbox);
                        scan.waiting.insert(account);
                    }
                    failed.extend(batch.iter().map(|message| message.position));
                    continue;
                }
                Ok(Structures::Dropped) => {
                    scan.dropped.append(&mut batch);
                    continue;
                }
                Err(error) => {
                    scan.give_up(account, error)?;
                    failed.extend(batch.iter().map(|message| message.position));
                    continue;
                }
            };
            for message in batch {
                let listed = if omitted.contains(&message.id) {
                    self.publish(message.id, message.token, AttachmentListing::refused())?
                } else {
                    self.list_local(message.id, message.has_files, None)?
                };
                if !matches!(listed, Local::Listed) {
                    failed.push(message.position);
                } else if described.contains(&message.id) {
                    scan.described.insert(account, message);
                }
            }
        }
        // Two messages refused, each alone, and not one described: the server
        // may refuse every FETCH, and the next pages would ask for nearly
        // every message alone. What was refused is settled, so a later scan
        // starts behind it. A refused SELECT says nothing of the account's
        // other mailboxes and is not counted: it costs no login, and at most
        // one request per refused mailbox and page.
        for (account, messages) in refused {
            if messages > 1 && !scan.described.contains_key(&account) {
                scan.offline.insert(account);
            }
        }
        // A server that still describes another message of the account fails
        // on these for what they are; any other may just be going down.
        let mut answering = HashMap::new();
        for message in mem::take(&mut scan.dropped) {
            let account = message.location.account;
            let answers = match answering.entry(account) {
                Entry::Occupied(known) => *known.get(),
                Entry::Vacant(unknown) => *unknown.insert(self.still_answers(account, scan)?),
            };
            let settled = answers
                && matches!(
                    self.publish(message.id, message.token, AttachmentListing::refused())?,
                    Local::Listed
                );
            if !settled {
                failed.push(message.position);
            }
        }
        Ok(batches
            .iter()
            .flatten()
            .map(|message| message.position)
            .min())
    }
}

/// Groups the messages by mailbox, keeping the order of the first of each.
fn batches(wanted: Vec<Wanted>) -> VecDeque<Vec<Wanted>> {
    let mut batches: VecDeque<Vec<Wanted>> = VecDeque::new();
    for message in wanted {
        let open = batches.iter_mut().find(|batch| {
            batch.len() < STRUCTURES_PER_REQUEST
                && batch
                    .first()
                    .is_some_and(|first| first.location.mailbox == message.location.mailbox)
        });
        match open {
            Some(batch) => batch.push(message),
            None => batches.push_back(vec![message]),
        }
    }
    batches
}
