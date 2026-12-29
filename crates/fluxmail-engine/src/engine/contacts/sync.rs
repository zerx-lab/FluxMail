//! Syncs an account's address books. The engine decides what to upload,
//! fetch and delete. The connector only speaks the protocol.
//!
//! A round uploads local changes, then pulls server changes. On a conflict
//! the account keeps the server's version, and local edits are kept in a
//! separate recovery card. A change the server refuses for good ends the
//! same way, so it neither holds up the other cards nor is sent again.

use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::slice;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;

use fluxmail_proto::{
    AccountId, CardDavSettings, Contact, ContactId, ContactSource, Event, ServerSettings,
};

use super::{
    MAX_TEXT, absorb_collected, adopt_uid, card_of, leave_groups, new_uid, normalize, rename_member,
};
use crate::driver::{self, credentials};
use crate::shared::{Control, Ctx, Locked, Shared, Signals};
use crate::{
    AddressBookSession, BookChanges, BookState, Condition, ContactLink, ContactState, Credential,
    Error, Fetched, Login, RemoteAddressBook, RemoteCard, RemoteEntry, RemoteError,
    RemoteErrorKind, Removed, SecretSlot, Storage, Stored, StoredAddressBook, StoredContact,
    vcard::{VCard, member_key},
};

/// How many cards one request asks for.
const MULTIGET: usize = 100;

/// The accounts whose address books are in use: being synced, or being
/// pointed at another server. Each account has its own claim, so a slow
/// server holds up no other account.
#[derive(Default)]
pub(crate) struct Claims {
    /// Whether the account's worker asked for a sync meanwhile.
    busy: Mutex<HashMap<AccountId, bool>>,
    freed: Condvar,
    /// The contacts whose upload the server failed at in the account's last
    /// sync, in the order to try them again.
    put_off: Mutex<HashMap<AccountId, Vec<ContactId>>>,
}

impl Claims {
    fn busy(&self) -> MutexGuard<'_, HashMap<AccountId, bool>> {
        self.busy.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn put_off(&self) -> MutexGuard<'_, HashMap<AccountId, Vec<ContactId>>> {
        self.put_off.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The address books of one account, until dropped. The account's worker is
/// then told to sync them if it asked to meanwhile. Drop it without holding
/// the storage.
pub(crate) struct Claim {
    shared: Arc<Shared>,
    account: AccountId,
}

impl Claim {
    /// Claims `account`'s address books once nobody else has them.
    pub(crate) fn wait(shared: &Arc<Shared>, account: AccountId) -> Self {
        let claims = &shared.contact_sync;
        claims
            .freed
            .wait_while(claims.busy(), |busy| busy.contains_key(&account))
            .unwrap_or_else(PoisonError::into_inner)
            .insert(account, false);
        Self {
            shared: Arc::clone(shared),
            account,
        }
    }

    /// [`wait`](Self::wait) for the account's worker, which does not wait:
    /// `None` while somebody else has them, whose claim then ends with a
    /// [`Control::SyncContacts`].
    fn or_later(shared: &Arc<Shared>, account: AccountId) -> Option<Self> {
        match shared.contact_sync.busy().entry(account) {
            Entry::Occupied(mut asked) => {
                asked.insert(true);
                return None;
            }
            Entry::Vacant(free) => {
                free.insert(false);
            }
        }
        Some(Self {
            shared: Arc::clone(shared),
            account,
        })
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let claims = &self.shared.contact_sync;
        let asked = claims.busy().remove(&self.account) == Some(true);
        claims.freed.notify_all();
        // The worker of now: the one that asked may have been replaced.
        if asked && !self.shared.send(self.account, Control::SyncContacts) {
            log::debug!(
                "account {}: no worker syncs its address books",
                self.account
            );
        }
    }
}

/// How an account reaches its address books.
#[derive(PartialEq)]
enum Server {
    CardDav(CardDavSettings),
    /// The server the mail is on keeps them next to it (JMAP Contacts).
    Mail(ServerSettings),
}

/// The server of `account`'s address books: its CardDAV server, else the
/// one its mail protocol keeps them on.
fn server(storage: &dyn Storage, account: AccountId) -> Result<Option<Server>, Error> {
    if let Some(settings) = storage.card_dav(account)? {
        return Ok(Some(Server::CardDav(settings)));
    }
    Ok(storage
        .account(account)?
        .and_then(|account| account.settings)
        .filter(driver::keeps_contacts)
        .map(Server::Mail))
}

/// Takes the storage for a sync with `server`. Refused once the account was
/// stopped, or its address books are on another server or none: what was
/// removed with the old one must not come back.
fn lock<'a>(ctx: &Ctx<'a>, server: &Server) -> Result<Locked<'a>, Error> {
    let storage = ctx.lock()?;
    if self::server(&*storage, ctx.account)?.as_ref() != Some(server) {
        return Err(Error::SyncStopped);
    }
    Ok(storage)
}

/// Syncs the address books of `account`'s CardDAV server, or of the server
/// its mail is on when that keeps them; does nothing for an account that
/// has neither. Publishes all contact changes, including any recovery copies.
/// Waits for a sync of the same account that is under way. Fails with
/// [`Error::SyncStopped`] when the server is removed meanwhile.
pub(crate) fn sync_account(shared: &Arc<Shared>, account: AccountId) -> Result<Outcome, Error> {
    let _claim = Claim::wait(shared, account);
    let Some(server) = server(&*shared.lock()?, account)? else {
        return Ok(Outcome::default());
    };
    let signals = Signals::default();
    let ctx = Ctx {
        shared,
        account,
        signals: &signals,
    };
    sync_claimed(&ctx, &server)
}

/// [`sync_account`] on a thread of its own, for the account's worker, whose
/// mail must not wait for a server that does not answer. While somebody else
/// is at the address books, the worker is told to call this again once they
/// are done. Once `signals` stop, the thread stores nothing more, and ends
/// with the request under way.
pub(crate) fn start_sync(
    shared: &Arc<Shared>,
    account: AccountId,
    signals: &Arc<Signals>,
) -> Result<(), Error> {
    let Some(claim) = Claim::or_later(shared, account) else {
        return Ok(());
    };
    let Some(server) = server(&*shared.lock()?, account)? else {
        return Ok(());
    };
    let thread_shared = Arc::clone(shared);
    let thread_signals = Arc::clone(signals);
    let spawned = thread::Builder::new()
        .name(format!("fluxmail-contacts-{account}"))
        .spawn(move || {
            let _claim = claim;
            let ctx = Ctx {
                shared: &thread_shared,
                account,
                signals: &thread_signals,
            };
            match sync_claimed(&ctx, &server) {
                Ok(_) | Err(Error::SyncStopped) => {}
                Err(error) => {
                    log::warn!("account {account}: the address books did not sync: {error}");
                }
            }
        });
    if let Err(error) = spawned {
        log::error!("cannot start the address book thread of account {account}: {error}");
    }
    Ok(())
}

/// Syncs the address books the account has on `server`, which the caller has
/// claimed.
fn sync_claimed(ctx: &Ctx<'_>, server: &Server) -> Result<Outcome, Error> {
    let (shared, account) = (ctx.shared, ctx.account);
    let _scope = shared.network.enter(account);
    let mut session = match server {
        Server::CardDav(settings) => open(ctx, server, settings)?,
        Server::Mail(settings) => match driver::address_book(shared, account, settings) {
            Ok(Some(session)) => session,
            Ok(None) => return Ok(Outcome::default()),
            // A server without contacts is no failure.
            Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Unsupported => {
                return Ok(Outcome::default());
            }
            Err(error) => return Err(error),
        },
    };
    let mut outcome = Outcome::default();
    let mut uploads = Uploads::after(shared.contact_sync.put_off().remove(&account));
    let result = sync_books(ctx, server, &mut *session, &mut outcome, &mut uploads);
    outcome.put_off = uploads.failure.take();
    let again = uploads.again(result.is_ok());
    if !again.is_empty() {
        shared.contact_sync.put_off().insert(account, again);
    }
    if outcome.changed {
        // Also after a stop: the next sync finds these stored already and
        // would not announce them.
        shared.lock()?.publish(Event::ContactsChanged);
    }
    result.map(|()| outcome)
}

/// The login an account signs in with when its CardDAV settings name none:
/// its server settings' username, else its address.
pub(super) fn account_login(account: &fluxmail_proto::Account) -> String {
    account
        .settings
        .as_ref()
        .and_then(ServerSettings::username)
        .map_or_else(|| account.address.as_str().to_owned(), str::to_owned)
}

/// The account's mail password, for CardDAV discovery when no password was
/// given. Only a password login has one; OAuth, token and certificate
/// accounts have none here.
pub(super) fn mail_password(
    shared: &Shared,
    account: &fluxmail_proto::Account,
) -> Result<Option<String>, Error> {
    let Some(server) = account.settings.as_ref() else {
        return Ok(None);
    };
    if server.auth() != fluxmail_proto::Auth::Password {
        return Ok(None);
    }
    match credentials::resolve(shared, account.id, &server.auth(), None) {
        Ok(credentials::Secret::Password(password)) => Ok(Some(password.into_owned())),
        Ok(_) => Ok(None),
        Err(Error::PasswordMissing(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Signs in with the CardDAV password the account keeps, else with the
/// account's mail credentials.
fn open(
    ctx: &Ctx<'_>,
    server: &Server,
    settings: &CardDavSettings,
) -> Result<Box<dyn AddressBookSession>, Error> {
    let (shared, account) = (ctx.shared, ctx.account);
    // Before the settings are looked at again: removing the server takes the
    // password last, and a server without one gets the mail credentials.
    let own = shared.secrets.get(SecretSlot::CardDavPassword(account))?;
    let mail = lock(ctx, server)?
        .account(account)?
        .ok_or(Error::AccountNotFound(account))?;
    let username = settings
        .username
        .clone()
        .unwrap_or_else(|| account_login(&mail));
    let session = match own {
        Some(password) => shared.addressbook.connect(
            &settings.url,
            &Login {
                username: &username,
                credential: Credential::Password(&password),
            },
        ),
        None => {
            let server = mail
                .settings
                .as_ref()
                .ok_or(Error::AccountNotConfigured(account))?;
            let secret = credentials::resolve(shared, account, &server.auth(), None)?;
            shared.addressbook.connect(
                &settings.url,
                &Login {
                    username: &username,
                    credential: secret.credential(),
                },
            )
        }
    };
    Ok(session?)
}

#[derive(Default)]
pub(crate) struct Outcome {
    changed: bool,
    pub(super) conflicted: bool,
    /// Why uploads the server failed at wait for the next sync, which is all
    /// that is wrong with this one.
    pub(super) put_off: Option<RemoteError>,
}

fn sync_books(
    ctx: &Ctx<'_>,
    server: &Server,
    session: &mut dyn AddressBookSession,
    outcome: &mut Outcome,
    uploads: &mut Uploads,
) -> Result<(), Error> {
    let (shared, account) = (ctx.shared, ctx.account);
    let books = session.address_books()?;
    {
        let mut storage = lock(ctx, server)?;
        let known = storage.address_books(account)?;
        for gone in known
            .iter()
            .filter(|book| !books.iter().any(|remote| remote.href == book.href))
        {
            for stored in storage.book_contacts(account, &gone.href)? {
                if stored.state == ContactState::Modified {
                    let local = recovery_copy(stored, shared.clock.now())?;
                    storage.update_contact(&local)?;
                    outcome.changed = true;
                    outcome.conflicted = true;
                }
            }
            storage.delete_address_book(account, &gone.href)?;
            outcome.changed = true;
        }
        for remote in &books {
            let state = match known.iter().find(|book| book.href == remote.href) {
                Some(book) if book.name == remote.name => continue,
                Some(book) => book.state.clone(),
                None => BookState::default(),
            };
            storage.put_address_book(&StoredAddressBook {
                account,
                href: remote.href.clone(),
                name: remote.name.clone(),
                state,
            })?;
        }
    }
    let mut failure = Ok(());
    for (index, book) in books.iter().enumerate() {
        let mut pass = Pass {
            ctx,
            server,
            shared,
            session: &mut *session,
            account,
            book,
            outcome: &mut *outcome,
            uploads: &mut *uploads,
            refused: Vec::new(),
            unread_conflicts: Vec::new(),
        };
        pass.push_changes(index == 0)?;
        if pass.pull()? {
            pass.keep_refused()?;
        } else {
            // The server may be refusing everything, the uploads above
            // too, so what it refused keeps waiting. The other books are
            // still synced.
            failure = Err(Error::Remote(RemoteError::new(
                RemoteErrorKind::Protocol,
                "the address book server gave none of the cards asked for",
            )));
        }
    }
    failure
}

/// The uploads the server may fail at, one after the other, before the rest
/// wait for the next sync: by then it is likely the server, not the cards.
const FAILED_UPLOADS: u32 = 5;

/// The uploads of a sync that the server failed at. Their changes keep
/// waiting, and the sync says so at its end. Those it failed at last time
/// already go after the others and are counted apart, or a few cards that
/// always fail would keep every other from being uploaded.
#[derive(Default)]
struct Uploads {
    failure: Option<RemoteError>,
    /// How many failed since the server last answered one.
    failed: u32,
    /// The same of those that failed last time, in the uploads of one kind
    /// to one book: each has its own order of turns.
    failed_again: u32,
    /// Those that failed last time, and their turn.
    before: HashMap<ContactId, usize>,
    /// Those of them not tried yet, by turn.
    untried: Vec<ContactId>,
    /// Those of them left out this time.
    skipped: Vec<ContactId>,
    failing: Vec<ContactId>,
}

impl Uploads {
    /// The uploads after a sync in which those of `before` failed.
    fn after(before: Option<Vec<ContactId>>) -> Self {
        let untried = before.unwrap_or_default();
        Self {
            before: untried
                .iter()
                .enumerate()
                .map(|(turn, id)| (*id, turn))
                .collect(),
            untried,
            ..Self::default()
        }
    }

    /// Whether to try the upload of `id` in this sync.
    fn takes(&mut self, id: ContactId) -> bool {
        if !self.before.contains_key(&id) {
            return self.failed < FAILED_UPLOADS;
        }
        let takes = self.failed_again < FAILED_UPLOADS;
        if takes {
            self.untried.retain(|untried| *untried != id);
        } else {
            self.skipped.push(id);
        }
        takes
    }

    /// The server took an upload or refused it.
    fn answered(&mut self) {
        self.failed = 0;
        self.failed_again = 0;
    }

    /// The server failed at the upload of `id`.
    fn fail(&mut self, id: ContactId, error: RemoteError) {
        let count = if self.before.contains_key(&id) {
            &mut self.failed_again
        } else {
            &mut self.failed
        };
        *count = count.saturating_add(1);
        self.failing.push(id);
        self.failure.get_or_insert(error);
    }

    /// What the next sync tries last, those this one did not get to first.
    /// One that did not come to its end leaves all it had not tried.
    fn again(self, finished: bool) -> Vec<ContactId> {
        let mut again = if finished { self.skipped } else { self.untried };
        again.extend(self.failing);
        again
    }
}

/// What came of reading the cards wanted from a book.
#[derive(PartialEq)]
enum Reading {
    All,
    Some,
    /// Several were asked for and the server gave none of them, nor one that
    /// it gave before: it is not single cards that fail.
    Nothing,
}

/// The contacts made here that wait for their upload. A card of theirs on
/// the server is from an upload it took and then failed: the next upload
/// finds it and takes it over, and reading it as another card would make a
/// second contact.
#[derive(Default)]
struct Waiting {
    /// Where they go on a server that lets the client name the cards.
    hrefs: HashSet<String>,
    /// Their UIDs as [`member_key`] has them: all that tells a card whose
    /// name the server chose.
    uids: HashSet<String>,
}

impl Waiting {
    fn is_of(&self, card: &RemoteCard) -> bool {
        !self.uids.is_empty()
            && parse_card(&card.vcard)
                .and_then(|parsed| parsed.uid())
                .is_some_and(|uid| self.uids.contains(&member_key(&uid)))
    }
}

/// One address book's sync.
struct Pass<'a> {
    ctx: &'a Ctx<'a>,
    server: &'a Server,
    shared: &'a Shared,
    session: &'a mut dyn AddressBookSession,
    account: AccountId,
    book: &'a RemoteAddressBook,
    outcome: &'a mut Outcome,
    uploads: &'a mut Uploads,
    /// The contacts made here that the server refused to take.
    refused: Vec<ContactId>,
    /// The contacts whose upload found a card the server then did not give.
    unread_conflicts: Vec<ContactId>,
}

impl<'a> Pass<'a> {
    /// The storage, for as long as this sync may still use it (see [`lock`]).
    fn lock(&self) -> Result<Locked<'a>, Error> {
        lock(self.ctx, self.server)
    }
    fn link(&self, href: &str, etag: Option<String>) -> ContactLink {
        ContactLink {
            book: self.book.href.clone(),
            href: href.to_owned(),
            etag,
        }
    }

    fn source(&self) -> ContactSource {
        ContactSource {
            account: self.account,
            addressbook: self.book.name.clone(),
        }
    }

    fn fetch_one(&mut self, href: &str) -> Result<Fetched, Error> {
        Ok(self
            .session
            .fetch(&self.book.href, slice::from_ref(&href.to_owned()))?)
    }

    // ------------------------------------------------------------- upload

    /// Uploads what changed here. A contact made for the account goes to the
    /// address book of the group it was made in, else to the first one
    /// (`first`).
    fn push_changes(&mut self, first: bool) -> Result<(), Error> {
        let mut people = Vec::new();
        let mut groups = Vec::new();
        {
            let mut storage = self.lock()?;
            for stored in self.book_contacts(&mut *storage)? {
                match (stored.state, stored.members.is_some()) {
                    (ContactState::Modified | ContactState::Deleted, false) => {
                        people.push(stored.contact.id);
                    }
                    (ContactState::Deleted, true) => groups.push(stored.contact.id),
                    _ => {}
                }
            }
            people.extend(self.made_for_book(&*storage, first)?);
        }
        self.push_each(people)?;
        // Listed only now: a server may have named the contacts uploaded
        // above, which changes the groups that list them.
        groups.extend(
            self.lock()?
                .contact_groups()?
                .into_iter()
                .filter(|stored| match &stored.link {
                    Some(link) => {
                        stored.state == ContactState::Modified
                            && link.book == self.book.href
                            && self.of_account(stored)
                    }
                    None => first && self.made_here(stored),
                })
                .map(|stored| stored.contact.id),
        );
        self.push_each(groups)
    }

    /// What is held of the book. A card whose server names it carries that
    /// name as its UID, which is how the server's groups list it; one
    /// uploaded with a UID made here is brought to it first.
    fn book_contacts(&mut self, storage: &mut dyn Storage) -> Result<Vec<StoredContact>, Error> {
        let held = storage.book_contacts(self.account, &self.book.href)?;
        let renames: Vec<(ContactId, String)> = held
            .iter()
            .filter_map(|stored| {
                let uid = self.session.uid_of(&stored.link.as_ref()?.href)?;
                (uid != stored.contact.uid).then_some((stored.contact.id, uid))
            })
            .collect();
        if renames.is_empty() {
            return Ok(held);
        }
        for (id, uid) in renames {
            // Read again: an earlier rename may have changed this group.
            if let Some(mut stored) = storage.contact(id)? {
                adopt_uid(storage, &mut stored, uid, self.shared.clock.now())?;
                storage.update_contact(&stored)?;
            }
        }
        self.outcome.changed = true;
        Ok(storage.book_contacts(self.account, &self.book.href)?)
    }

    fn of_account(&self, stored: &StoredContact) -> bool {
        stored
            .contact
            .source
            .as_ref()
            .is_some_and(|source| source.account == self.account)
    }

    /// The contacts made here that go to this address book. A server's group
    /// lists only contacts of its own book, so one that such a group lists
    /// goes there; any other goes to the first book.
    fn made_for_book(&self, storage: &dyn Storage, first: bool) -> Result<Vec<ContactId>, Error> {
        let mut homes = HashMap::new();
        for group in storage.contact_groups()? {
            if !self.of_account(&group) {
                continue;
            }
            if let Some(link) = group.link {
                for key in group.members.into_iter().flatten() {
                    homes.entry(key).or_insert_with(|| link.book.clone());
                }
            }
        }
        if !first && !homes.values().any(|book| *book == self.book.href) {
            return Ok(Vec::new());
        }
        Ok(storage
            .contacts(&[])?
            .into_iter()
            .filter(|stored| {
                self.made_here(stored)
                    && homes
                        .get(&member_key(&stored.contact.uid))
                        .map_or(first, |book| *book == self.book.href)
            })
            .map(|stored| stored.contact.id)
            .collect())
    }

    /// Whether `stored` was made here for the account and not uploaded yet.
    fn made_here(&self, stored: &StoredContact) -> bool {
        stored.state == ContactState::Created && stored.link.is_none() && self.of_account(stored)
    }

    fn push_each(&mut self, mut pending: Vec<ContactId>) -> Result<(), Error> {
        pending.sort_by_key(|id| self.uploads.before.get(id).copied());
        self.uploads.failed_again = 0;
        for id in pending {
            if !self.uploads.takes(id) {
                continue;
            }
            // Group memberships and pending edits may have changed since the
            // start of the pass, including as a result of an earlier upload.
            let current = self.lock()?.contact(id)?;
            if let Some(stored) = current {
                self.push(stored)?;
            }
        }
        Ok(())
    }

    fn push(&mut self, stored: StoredContact) -> Result<(), Error> {
        match stored.state {
            ContactState::Clean => Ok(()),
            ContactState::Created | ContactState::Modified => {
                if self.awaits_member(&stored)? {
                    return Ok(());
                }
                self.upload(&stored)
            }
            ContactState::Deleted => {
                let Some(link) = &stored.link else {
                    return self.forget(stored.contact.id);
                };
                let Some(etag) = link.etag.as_ref().filter(|etag| !etag.is_empty()) else {
                    return self.server_wins(stored.contact.id, &link.href);
                };
                match self.session.delete(&link.href, etag) {
                    Ok(removed) => {
                        self.uploads.answered();
                        match removed {
                            Removed::Removed | Removed::Missing => self.forget(stored.contact.id),
                            Removed::Conflict => self.server_wins(stored.contact.id, &link.href),
                        }
                    }
                    Err(error) => self.refused(&stored, error),
                }
            }
        }
    }

    /// Whether `group` lists a contact made here that the server does not
    /// have yet. A server that looks its members up (JMAP) refuses such a
    /// group, so it waits for them. That ends: a member the server refuses
    /// for good is kept on this device instead (`keep_refused`), and one
    /// whose card it holds already but does not give is not waited for.
    fn awaits_member(&mut self, group: &StoredContact) -> Result<bool, Error> {
        let Some(members) = &group.members else {
            return Ok(false);
        };
        let held = self.lock()?.contacts(&[])?;
        Ok(held.iter().any(|stored| {
            self.made_here(stored)
                && !self.unread_conflicts.contains(&stored.contact.id)
                && members.contains(&member_key(&stored.contact.uid))
        }))
    }

    fn upload(&mut self, stored: &StoredContact) -> Result<(), Error> {
        let id = stored.contact.id;
        let (href, condition) = match &stored.link {
            None => (
                card_href(&self.book.href, &stored.contact.uid),
                Condition::Create,
            ),
            Some(link) => match link.etag.as_ref().filter(|etag| !etag.is_empty()) {
                Some(etag) => (link.href.clone(), Condition::Match(etag.clone())),
                None => return self.server_wins(id, &link.href),
            },
        };
        let text = card_text(stored, self.shared.clock.now());
        let sent = self.session.put(&href, &text, &condition);
        if sent.is_ok() {
            self.uploads.answered();
        }
        match sent {
            Ok(Stored::Saved { href: placed, etag }) => {
                self.saved(stored, &text, &placed.unwrap_or(href), etag, true)
            }
            Ok(Stored::Partial {
                href: placed,
                etag,
                error,
            }) => {
                self.saved(stored, &text, &placed.unwrap_or(href), etag, false)?;
                if !error.is_refusal() {
                    return self.put_off(id, error);
                }
                // The next sync uploads the rest alone. Refused again, it
                // ends in `refused`.
                log::warn!(
                    "account {}: contact {id} was uploaded in part: {error}",
                    self.account
                );
                Ok(())
            }
            // A lost response can leave our own card on the server. Read it
            // back without replacing an intervening edit.
            Ok(Stored::Conflict { href: held }) => self.server_wins(id, &held.unwrap_or(href)),
            Err(error) => self.refused(stored, error),
        }
    }

    /// `error` ended the upload or the removal of `stored`. The connection,
    /// the login or a rate limit failing ends the sync. A refusal is about
    /// this card alone, and sending it again would not help: the server's
    /// version comes back and an edit made here is kept beside it.
    fn refused(&mut self, stored: &StoredContact, error: RemoteError) -> Result<(), Error> {
        let id = stored.contact.id;
        if !error.is_refusal() {
            return self.put_off(id, error);
        }
        self.uploads.answered();
        log::warn!(
            "account {}: the server refused the change to contact {id}: {error}",
            self.account
        );
        match &stored.link {
            Some(link) => self.server_wins(id, &link.href),
            None => {
                self.refused.push(id);
                Ok(())
            }
        }
    }

    /// Goes on with the sync when the server failed at this one upload, whose
    /// change keeps waiting; any other `error` ends it.
    fn put_off(&mut self, id: ContactId, error: RemoteError) -> Result<(), Error> {
        if !error.is_put_off() {
            return Err(error.into());
        }
        log::warn!(
            "account {}: the change to contact {id} waits: {error}",
            self.account
        );
        self.uploads.fail(id, error);
        Ok(())
    }

    /// Keeps the contacts the server refused to take as recovery copies on
    /// this device. Runs once the book was read: a server that refuses
    /// everything (a login without the right to contacts) fails there, and
    /// what was made here then keeps waiting for it.
    fn keep_refused(&mut self) -> Result<(), Error> {
        for id in std::mem::take(&mut self.refused) {
            let now = self.shared.clock.now();
            let mut storage = self.lock()?;
            let Some(stored) = storage.contact(id)? else {
                continue;
            };
            let uid = stored.contact.uid.clone();
            let local = recovery_copy(stored, now)?;
            storage.update_contact(&local)?;
            // Only this device's groups can list a contact of this device.
            rename_member(&mut *storage, &None, &uid, &local.contact.uid, now)?;
            self.outcome.changed = true;
            self.outcome.conflicted = true;
        }
        Ok(())
    }

    /// The server keeps `text` of `uploaded` at `href` as version `etag`;
    /// all of it when `complete`, else the rest is still to upload.
    fn saved(
        &mut self,
        uploaded: &StoredContact,
        text: &str,
        href: &str,
        etag: Option<String>,
        complete: bool,
    ) -> Result<(), Error> {
        let mut storage = self.lock()?;
        let Some(mut current) = storage.contact(uploaded.contact.id)? else {
            drop(storage);
            // A newly created card was removed here while its first upload
            // was in flight. Clean up only the exact version we wrote.
            if uploaded.link.is_none()
                && let Some(etag) = etag.filter(|etag| !etag.is_empty())
                && let Err(error) = self.session.delete(href, &etag)
            {
                log::warn!("cannot remove the card of a contact removed meanwhile: {error}");
            }
            return Ok(());
        };
        current.link = Some(self.link(href, etag));
        if current.vcard.is_none() {
            current.vcard = Some(text.to_owned());
        }
        if current.state != ContactState::Deleted {
            // Edited again while it went up: that edit goes next time.
            current.state = if complete && current.vcard.as_deref() == Some(text) {
                ContactState::Clean
            } else {
                ContactState::Modified
            };
        }
        if let Some(uid) = self.session.uid_of(href) {
            adopt_uid(&mut *storage, &mut current, uid, self.shared.clock.now())?;
        }
        current.contact.source = Some(self.source());
        storage.update_contact(&current)?;
        self.outcome.changed = true;
        Ok(())
    }

    /// The contact was removed both here and on the server.
    fn forget(&mut self, id: ContactId) -> Result<(), Error> {
        let mut storage = self.lock()?;
        if let Some(stored) = storage.contact(id)? {
            self.apply_removal(&mut *storage, stored)?;
        }
        Ok(())
    }

    /// Reads the server's version without accepting its new ETag as the
    /// basis for a write. A newer local edit may have arrived meanwhile.
    fn server_wins(&mut self, id: ContactId, href: &str) -> Result<(), Error> {
        let fetched = self.fetch_one(href)?;
        // Not gone, only not to be had now: the contact stays as it is, an
        // edit made here included, and the next sync tries again.
        if fetched.unread.iter().any(|unread| unread == href) {
            self.warn_unread(href);
            self.unread_conflicts.push(id);
            return Ok(());
        }
        let card = fetched.cards.into_iter().find(|card| card.href == href);
        let mut storage = self.lock()?;
        let Some(current) = storage.contact(id)? else {
            return Ok(());
        };
        match card {
            Some(card) => self.apply(&mut *storage, Some(current), card),
            None => self.apply_removal(&mut *storage, current),
        }
    }

    fn warn_unread(&self, href: &str) {
        log::warn!(
            "account {}: the server did not give the card {href}; kept as it is",
            self.account
        );
    }

    fn apply_removal(
        &mut self,
        storage: &mut dyn Storage,
        mut current: StoredContact,
    ) -> Result<(), Error> {
        match current.state {
            ContactState::Deleted => {
                if current.members.is_none() {
                    leave_groups(storage, &current.contact, self.shared.clock.now())?;
                }
                storage.delete_contact(current.contact.id)?;
            }
            ContactState::Clean => {
                storage.delete_contact(current.contact.id)?;
            }
            ContactState::Created => return Ok(()),
            ContactState::Modified => {
                // Edited here, removed there: keep the edit and upload it
                // again as a new remote card.
                current.link = None;
                current.state = ContactState::Created;
                storage.update_contact(&current)?;
            }
        }
        self.outcome.changed = true;
        Ok(())
    }

    // ----------------------------------------------------------- download

    /// Reads what changed on the server. `false` when that came to
    /// [`Reading::Nothing`].
    fn pull(&mut self) -> Result<bool, Error> {
        let known = self
            .lock()?
            .address_books(self.account)?
            .into_iter()
            .find(|book| book.href == self.book.href)
            .map(|book| book.state)
            .unwrap_or_default();
        match self.session.changes(&self.book.href, &known)? {
            BookChanges::Unchanged => Ok(true),
            BookChanges::Delta {
                state,
                changed,
                removed,
            } => self.receive_to(state, &changed, &removed),
            BookChanges::Full { state, entries } => {
                let listed: HashSet<&str> =
                    entries.iter().map(|entry| entry.href.as_str()).collect();
                let removed: Vec<String> = self
                    .lock()?
                    .book_contacts(self.account, &self.book.href)?
                    .into_iter()
                    .filter_map(|stored| stored.link)
                    .filter(|link| !listed.contains(link.href.as_str()))
                    .map(|link| link.href)
                    .collect();
                self.receive_to(state, &entries, &removed)
            }
        }
    }

    /// [`receive`](Self::receive), and the book is at `state` once every card
    /// wanted was read.
    fn receive_to(
        &mut self,
        state: BookState,
        changed: &[RemoteEntry],
        removed: &[String],
    ) -> Result<bool, Error> {
        let reading = self.receive(changed, removed)?;
        if reading == Reading::All {
            self.keep(state)?;
        }
        Ok(reading != Reading::Nothing)
    }

    fn keep(&mut self, state: BookState) -> Result<(), Error> {
        self.lock()?.put_address_book(&StoredAddressBook {
            account: self.account,
            href: self.book.href.clone(),
            name: self.book.name.clone(),
            state,
        })?;
        Ok(())
    }

    /// Applies the cards of `changed` that differ from what is held, and the
    /// removal of the cards at `removed`. Says how many of the cards wanted
    /// were read: while one is not, the book keeps its state, so that the
    /// next sync is told of it again.
    fn receive(&mut self, changed: &[RemoteEntry], removed: &[String]) -> Result<Reading, Error> {
        let held: HashMap<_, _> = self
            .lock()?
            .book_contacts(self.account, &self.book.href)?
            .into_iter()
            .filter_map(|stored| {
                let link = stored.link?;
                Some((link.href, (stored.contact.id, stored.state, link.etag)))
            })
            .collect();
        {
            let mut storage = self.lock()?;
            for href in removed {
                if let Some(&(id, _, _)) = held.get(href)
                    && let Some(current) = storage.contact(id)?
                {
                    self.apply_removal(&mut *storage, current)?;
                }
            }
        }
        let waiting = if changed.iter().any(|entry| !held.contains_key(&entry.href)) {
            self.waiting()?
        } else {
            Waiting::default()
        };
        // Whether a card listed is left unread for an upload to settle.
        let mut left = false;
        let wanted: Vec<String> = changed
            .iter()
            .filter(|entry| match held.get(&entry.href) {
                // An entry without an entity tag is of a version unknown.
                Some((_, state, etag)) => {
                    *state == ContactState::Clean
                        && (entry.etag.is_empty() || etag.as_deref() != Some(entry.etag.as_str()))
                }
                None => {
                    let new = !waiting.hrefs.contains(&entry.href);
                    left |= !new;
                    new
                }
            })
            .map(|entry| entry.href.clone())
            .collect();
        // A card held here that has not changed, to tell a server that gives
        // nothing from the few cards it cannot give: once the others are
        // read, those are all that is asked for.
        let control = {
            let asked: HashSet<&String> = wanted.iter().chain(removed).collect();
            held.iter()
                .find(|(href, (_, state, _))| {
                    *state == ContactState::Clean && !asked.contains(href)
                })
                .map(|(href, _)| href.clone())
        };
        let (mut gives, mut unread) = (false, 0_usize);
        for hrefs in wanted.chunks(MULTIGET) {
            let fetched = self.session.fetch(&self.book.href, hrefs)?;
            gives |= !fetched.cards.is_empty();
            unread = unread.saturating_add(fetched.unread.len());
            for href in &fetched.unread {
                self.warn_unread(href);
            }
            if !gives && unread > 1 {
                gives = match &control {
                    Some(href) => self
                        .session
                        .fetch(&self.book.href, slice::from_ref(href))?
                        .unread
                        .is_empty(),
                    None => false,
                };
                if !gives {
                    return Ok(Reading::Nothing);
                }
            }
            let mut storage = self.lock()?;
            for card in fetched.cards {
                let existing = match held.get(&card.href) {
                    Some(&(id, _, _)) => {
                        let Some(current) = storage.contact(id)? else {
                            continue;
                        };
                        if current.state != ContactState::Clean
                            && current.link.as_ref().and_then(|link| link.etag.as_deref())
                                == Some(card.etag.as_str())
                        {
                            continue;
                        }
                        Some(current)
                    }
                    None if waiting.is_of(&card) => {
                        left = true;
                        continue;
                    }
                    None => None,
                };
                self.apply(&mut *storage, existing, card)?;
            }
        }
        Ok(if unread == 0 && !left {
            Reading::All
        } else {
            Reading::Some
        })
    }

    /// The contacts made here that are not uploaded yet.
    fn waiting(&self) -> Result<Waiting, Error> {
        let storage = self.lock()?;
        let mut waiting = Waiting::default();
        for stored in storage
            .contacts(&[])?
            .iter()
            .chain(&storage.contact_groups()?)
            .filter(|stored| self.made_here(stored))
        {
            let uid = &stored.contact.uid;
            waiting.hrefs.insert(card_href(&self.book.href, uid));
            waiting.uids.insert(member_key(uid));
        }
        Ok(waiting)
    }

    /// Keeps the server's card and saves any conflicting local edit.
    fn apply(
        &mut self,
        storage: &mut dyn Storage,
        existing: Option<StoredContact>,
        card: RemoteCard,
    ) -> Result<(), Error> {
        let Some(parsed) = parse_card(&card.vcard) else {
            log::warn!(
                "account {}: the card {} is not a readable vCard; skipped",
                self.account,
                card.href
            );
            if let Some(existing) = existing
                && existing.state != ContactState::Clean
            {
                // The replacement cannot be displayed. Detach the retained
                // card so retries cannot overwrite or delete the server card.
                let local = recovery_copy(existing, self.shared.clock.now())?;
                storage.update_contact(&local)?;
                self.outcome.changed = true;
                self.outcome.conflicted = true;
            }
            return Ok(());
        };
        let fields = normalize(parsed.fields(), false)?;
        let uid = parsed.uid().unwrap_or_else(|| card.href.clone());
        let link = Some(self.link(&card.href, Some(card.etag)));
        let (id, uses, last_used) = existing.as_ref().map_or((None, 0, None), |old| {
            (
                Some(old.contact.id),
                old.contact.uses,
                old.contact.last_used,
            )
        });
        let conflicted = existing.as_ref().is_some_and(|old| match old.state {
            ContactState::Clean => false,
            ContactState::Created | ContactState::Modified => {
                old.vcard.as_deref().and_then(parse_card).as_ref() != Some(&parsed)
            }
            ContactState::Deleted => true,
        });
        let mut stored = StoredContact {
            contact: Contact {
                id: id.unwrap_or_else(|| ContactId::new(0)),
                fields,
                uid,
                collected: false,
                uses,
                last_used,
                source: Some(self.source()),
            },
            link,
            vcard: Some(card.vcard),
            members: parsed.is_group().then(|| parsed.members()),
            state: ContactState::Clean,
        };
        absorb_collected(storage, &mut stored)?;
        // The server's own groups come with its names for their members;
        // the groups of this device have to follow.
        if let Some(old) = &existing {
            rename_member(
                storage,
                &None,
                &old.contact.uid,
                &stored.contact.uid,
                self.shared.clock.now(),
            )?;
        }
        match existing {
            Some(old) if conflicted && old.state != ContactState::Deleted => {
                let mut copy = recovery_copy(old, self.shared.clock.now())?;
                copy.contact.uses = 0;
                copy.contact.last_used = None;
                storage.replace_contact_with_recovery(&stored, &copy)?;
            }
            Some(_) => {
                storage.update_contact(&stored)?;
            }
            None => {
                storage.insert_contact(&stored)?;
            }
        }
        self.outcome.changed = true;
        self.outcome.conflicted |= conflicted;
        Ok(())
    }
}

fn parse_card(text: &str) -> Option<VCard> {
    VCard::parse_all(text).ok()?.into_iter().next()
}

/// Makes the person's version recognizable in the address book, keeping
/// the original formatted name in the vCard even if the label needs to
/// be shortened. The copy has no server to write to.
fn recovery_copy(mut stored: StoredContact, now: i64) -> Result<StoredContact, Error> {
    const LABEL: &str = "Sync conflict: ";
    let mut card = card_of(&stored, now);
    let contact = &mut stored.contact;
    let original = &contact.fields.name;
    let display = if original.is_empty() {
        contact
            .fields
            .emails
            .first()
            .map_or("", |email| email.address.as_str())
    } else {
        original.as_str()
    };
    let mut name = LABEL.to_owned();
    name.extend(display.chars().take(MAX_TEXT - LABEL.len()));
    name.truncate(name.trim_end().len());
    let uid = new_uid()?;
    card.mark_sync_conflict(&uid, &name, original);
    contact.uid = uid;
    contact.fields.name = name;
    contact.collected = false;
    contact.source = None;
    stored.link = None;
    stored.state = ContactState::Clean;
    stored.vcard = Some(card.serialize());
    Ok(stored)
}

/// The card to upload for `stored`: the one kept with it, which carries
/// the properties the address book does not model.
fn card_text(stored: &StoredContact, now: i64) -> Cow<'_, str> {
    match &stored.vcard {
        Some(text) => Cow::Borrowed(text),
        None => Cow::Owned(card_of(stored, now).serialize()),
    }
}

/// The URL of the card of the contact with `uid` in the book at `book`.
fn card_href(book: &str, uid: &str) -> String {
    let name: String = uid
        .strip_prefix("urn:uuid:")
        .unwrap_or(uid)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name = if name.is_empty() { "card" } else { &name };
    format!("{book}{name}.vcf")
}
