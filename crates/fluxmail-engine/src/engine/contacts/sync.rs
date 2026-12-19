//! Syncs an account's address books. The engine decides what to upload,
//! fetch and delete. The connector only speaks the protocol.
//!
//! A round uploads local changes, then pulls server changes. On a conflict
//! the account keeps the server's version, and local edits are kept in a
//! separate recovery card.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::slice;
use std::sync::PoisonError;

use fluxmail_proto::{
    AccountId, CardDavSettings, Contact, ContactId, ContactSource, Event, ServerSettings,
};

use super::{MAX_TEXT, absorb_collected, card_of, leave_groups, new_uid, normalize};
use crate::driver::{self, credentials};
use crate::shared::Shared;
use crate::{
    AddressBookSession, BookChanges, BookState, Condition, ContactLink, ContactState, Credential,
    Error, Login, RemoteAddressBook, RemoteCard, RemoteEntry, RemoteErrorKind, Removed, SecretSlot,
    Storage, Stored, StoredAddressBook, StoredContact, vcard::VCard,
};

/// How many cards one request asks for.
const MULTIGET: usize = 100;

/// How an account reaches its address books.
enum Server {
    CardDav(CardDavSettings),
    /// The server the mail is on keeps them next to it (JMAP Contacts).
    Mail(ServerSettings),
}

/// The server of `account`'s address books: its CardDAV server, else the
/// one its mail protocol keeps them on.
fn server(shared: &Shared, account: AccountId) -> Result<Option<Server>, Error> {
    let storage = shared.lock()?;
    if let Some(settings) = storage.card_dav(account)? {
        return Ok(Some(Server::CardDav(settings)));
    }
    Ok(storage
        .account(account)?
        .and_then(|account| account.settings)
        .filter(driver::keeps_contacts)
        .map(Server::Mail))
}

/// Syncs the address books of `account`'s CardDAV server, or of the server
/// its mail is on when that keeps them; does nothing for an account that
/// has neither. Publishes all contact changes, including any recovery copies.
pub(crate) fn sync_account(shared: &Shared, account: AccountId) -> Result<Outcome, Error> {
    let _serial = shared
        .contact_sync
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let Some(server) = server(shared, account)? else {
        return Ok(Outcome::default());
    };
    let _scope = shared.network.enter(account);
    let mut session = match &server {
        Server::CardDav(settings) => open(shared, account, settings)?,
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
    let result = sync_books(shared, &mut *session, account, &mut outcome);
    if outcome.changed {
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
    shared: &Shared,
    account: AccountId,
    settings: &CardDavSettings,
) -> Result<Box<dyn AddressBookSession>, Error> {
    let mail = {
        let storage = shared.lock()?;
        storage
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?
    };
    let own = shared.secrets.get(SecretSlot::CardDavPassword(account))?;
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
}

fn sync_books(
    shared: &Shared,
    session: &mut dyn AddressBookSession,
    account: AccountId,
    outcome: &mut Outcome,
) -> Result<(), Error> {
    let books = session.address_books()?;
    {
        let mut storage = shared.lock()?;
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
    for (index, book) in books.iter().enumerate() {
        let mut pass = Pass {
            shared,
            session: &mut *session,
            account,
            book,
            outcome: &mut *outcome,
        };
        pass.push_changes(index == 0)?;
        pass.pull()?;
    }
    Ok(())
}

/// One address book's sync.
struct Pass<'a> {
    shared: &'a Shared,
    session: &'a mut dyn AddressBookSession,
    account: AccountId,
    book: &'a RemoteAddressBook,
    outcome: &'a mut Outcome,
}

impl Pass<'_> {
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

    fn fetch_one(&mut self, href: &str) -> Result<Option<RemoteCard>, Error> {
        Ok(self
            .session
            .fetch(&self.book.href, slice::from_ref(&href.to_owned()))?
            .into_iter()
            .find(|card| card.href == href))
    }

    // ------------------------------------------------------------- upload

    /// Uploads what changed here. A contact made for the account without an
    /// address book goes to the first one (`first`).
    fn push_changes(&mut self, first: bool) -> Result<(), Error> {
        let pending = {
            let storage = self.shared.lock()?;
            let mut pending: Vec<ContactId> = storage
                .book_contacts(self.account, &self.book.href)?
                .into_iter()
                .filter(|stored| {
                    matches!(stored.state, ContactState::Modified | ContactState::Deleted)
                })
                .map(|stored| stored.contact.id)
                .collect();
            if first {
                pending.extend(
                    storage
                        .contacts(&[])?
                        .into_iter()
                        .chain(storage.contact_groups()?)
                        .filter(|stored| {
                            stored.state == ContactState::Created
                                && stored.link.is_none()
                                && stored
                                    .contact
                                    .source
                                    .as_ref()
                                    .is_some_and(|source| source.account == self.account)
                        })
                        .map(|stored| stored.contact.id),
                );
            }
            pending
        };
        for id in pending {
            // Group memberships and pending edits may have changed since the
            // start of the pass, including as a result of an earlier upload.
            let current = self.shared.lock()?.contact(id)?;
            if let Some(stored) = current {
                self.push(stored)?;
            }
        }
        Ok(())
    }

    fn push(&mut self, mut stored: StoredContact) -> Result<(), Error> {
        let now = self.shared.clock.now();
        match stored.state {
            ContactState::Clean => Ok(()),
            ContactState::Created => {
                let text = card_text(&stored, now);
                let href = card_href(&self.book.href, &stored.contact.uid);
                match self.session.put(&href, &text, &Condition::Create)? {
                    Stored::Saved { href: placed, etag } => {
                        let href = placed.unwrap_or(href);
                        self.saved(&stored, &text, &href, etag)
                    }
                    // A lost response can leave our own card at this URL.
                    // Read it back without replacing an intervening edit.
                    Stored::Conflict => self.server_wins(stored.contact.id, &href),
                }
            }
            ContactState::Modified => {
                let Some(link) = &stored.link else {
                    stored.state = ContactState::Created;
                    return self.push(stored);
                };
                let Some(etag) = link.etag.as_ref().filter(|etag| !etag.is_empty()) else {
                    return self.server_wins(stored.contact.id, &link.href);
                };
                let text = card_text(&stored, now);
                match self
                    .session
                    .put(&link.href, &text, &Condition::Match(etag.clone()))?
                {
                    Stored::Saved { etag, .. } => self.saved(&stored, &text, &link.href, etag),
                    Stored::Conflict => self.server_wins(stored.contact.id, &link.href),
                }
            }
            ContactState::Deleted => {
                let Some(link) = stored.link else {
                    return self.forget(stored.contact.id);
                };
                let Some(etag) = link.etag.filter(|etag| !etag.is_empty()) else {
                    return self.server_wins(stored.contact.id, &link.href);
                };
                match self.session.delete(&link.href, &etag)? {
                    Removed::Removed | Removed::Missing => self.forget(stored.contact.id),
                    Removed::Conflict => self.server_wins(stored.contact.id, &link.href),
                }
            }
        }
    }

    /// The server keeps `text` of `uploaded` at `href` as version `etag`.
    fn saved(
        &mut self,
        uploaded: &StoredContact,
        text: &str,
        href: &str,
        etag: Option<String>,
    ) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let Some(mut current) = storage.contact(uploaded.contact.id)? else {
            drop(storage);
            // A newly created card was removed here while its first upload
            // was in flight. Clean up only the exact version we wrote.
            if uploaded.state == ContactState::Created
                && let Some(etag) = etag.filter(|etag| !etag.is_empty())
                && let Err(error) = self.session.delete(href, &etag)
            {
                log::warn!("cannot remove the card of a contact removed meanwhile: {error}");
            }
            return Ok(());
        };
        current.link = Some(self.link(href, etag));
        current.contact.source = Some(self.source());
        if current.vcard.is_none() {
            current.vcard = Some(text.to_owned());
        }
        if current.state != ContactState::Deleted {
            // Edited again while it went up: that edit goes next time.
            current.state = if current.vcard.as_deref() == Some(text) {
                ContactState::Clean
            } else {
                ContactState::Modified
            };
        }
        storage.update_contact(&current)?;
        self.outcome.changed = true;
        Ok(())
    }

    /// The contact was removed both here and on the server.
    fn forget(&mut self, id: ContactId) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        if let Some(stored) = storage.contact(id)? {
            self.apply_removal(&mut *storage, stored)?;
        }
        Ok(())
    }

    /// Reads the server's version without accepting its new ETag as the
    /// basis for a write. A newer local edit may have arrived meanwhile.
    fn server_wins(&mut self, id: ContactId, href: &str) -> Result<(), Error> {
        let card = self.fetch_one(href)?;
        let mut storage = self.shared.lock()?;
        let Some(current) = storage.contact(id)? else {
            return Ok(());
        };
        match card {
            Some(card) => self.apply(&mut *storage, Some(current), card),
            None => self.apply_removal(&mut *storage, current),
        }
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

    /// Reads what changed on the server.
    fn pull(&mut self) -> Result<(), Error> {
        let known = self
            .shared
            .lock()?
            .address_books(self.account)?
            .into_iter()
            .find(|book| book.href == self.book.href)
            .map(|book| book.state)
            .unwrap_or_default();
        match self.session.changes(&self.book.href, &known)? {
            BookChanges::Unchanged => Ok(()),
            BookChanges::Delta {
                state,
                changed,
                removed,
            } => {
                self.receive(&changed, &removed)?;
                self.keep(state)
            }
            BookChanges::Full { state, entries } => {
                let listed: HashSet<&str> =
                    entries.iter().map(|entry| entry.href.as_str()).collect();
                let removed: Vec<String> = self
                    .shared
                    .lock()?
                    .book_contacts(self.account, &self.book.href)?
                    .into_iter()
                    .filter_map(|stored| stored.link)
                    .filter(|link| !listed.contains(link.href.as_str()))
                    .map(|link| link.href)
                    .collect();
                self.receive(&entries, &removed)?;
                self.keep(state)
            }
        }
    }

    fn keep(&mut self, state: BookState) -> Result<(), Error> {
        self.shared.lock()?.put_address_book(&StoredAddressBook {
            account: self.account,
            href: self.book.href.clone(),
            name: self.book.name.clone(),
            state,
        })?;
        Ok(())
    }

    /// Applies the cards of `changed` that differ from what is held, and the
    /// removal of the cards at `removed`.
    fn receive(&mut self, changed: &[RemoteEntry], removed: &[String]) -> Result<(), Error> {
        let held: HashMap<_, _> = self
            .shared
            .lock()?
            .book_contacts(self.account, &self.book.href)?
            .into_iter()
            .filter_map(|stored| {
                let link = stored.link?;
                Some((link.href, (stored.contact.id, stored.state, link.etag)))
            })
            .collect();
        {
            let mut storage = self.shared.lock()?;
            for href in removed {
                if let Some(&(id, _, _)) = held.get(href)
                    && let Some(current) = storage.contact(id)?
                {
                    self.apply_removal(&mut *storage, current)?;
                }
            }
        }
        let wanted: Vec<String> = changed
            .iter()
            .filter(|entry| match held.get(&entry.href) {
                Some((_, state, etag)) => {
                    *state == ContactState::Clean && etag.as_deref() != Some(entry.etag.as_str())
                }
                None => true,
            })
            .map(|entry| entry.href.clone())
            .collect();
        for hrefs in wanted.chunks(MULTIGET) {
            let cards = self.session.fetch(&self.book.href, hrefs)?;
            let mut storage = self.shared.lock()?;
            for card in cards {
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
                    None => None,
                };
                self.apply(&mut *storage, existing, card)?;
            }
        }
        Ok(())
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
