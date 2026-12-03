//! Syncing an account's address books with its CardDAV server. The engine
//! decides what to upload, fetch and delete; the connector only speaks the
//! protocol.
//!
//! A round first uploads what the person changed here (new contacts, edits,
//! removals), then reads what changed on the server. A card the server
//! changed since the version a local edit was made on is a conflict: the
//! server's version wins and the edit is dropped.

use std::collections::{HashMap, HashSet};
use std::slice;
use std::sync::PoisonError;

use fluxmail_proto::{AccountId, CardDavSettings, Contact, ContactSource, Event, ServerSettings};

use super::{absorb_collected, normalize};
use crate::driver::{self, credentials};
use crate::shared::Shared;
use crate::{
    AddressBookSession, BookChanges, BookState, Condition, ContactLink, ContactState, Credential,
    Error, Login, RemoteAddressBook, RemoteCard, RemoteEntry, RemoteErrorKind, Removed, SecretSlot,
    Stored, StoredAddressBook, StoredContact, vcard::VCard,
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
/// has neither. Returns whether any contact changed here.
pub(crate) fn sync_account(shared: &Shared, account: AccountId) -> Result<bool, Error> {
    let _serial = shared
        .contact_sync
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let Some(server) = server(shared, account)? else {
        return Ok(false);
    };
    let _scope = shared.network.enter(account);
    let mut session = match &server {
        Server::CardDav(settings) => open(shared, account, settings)?,
        Server::Mail(settings) => match driver::address_book(shared, account, settings) {
            Ok(Some(session)) => session,
            Ok(None) => return Ok(false),
            // A server without contacts is no failure.
            Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Unsupported => {
                return Ok(false);
            }
            Err(error) => return Err(error),
        },
    };
    let mut changed = false;
    let result = sync_books(shared, &mut *session, account, &mut changed);
    if changed {
        shared.lock()?.publish(Event::ContactsChanged);
    }
    result.map(|()| changed)
}

/// Signs in with the CardDAV password the account keeps, else with the
/// account's mail credentials.
fn open(
    shared: &Shared,
    account: AccountId,
    settings: &CardDavSettings,
) -> Result<Box<dyn AddressBookSession>, Error> {
    let mail = shared
        .lock()?
        .account(account)?
        .ok_or(Error::AccountNotFound(account))?;
    let own = shared.secrets.get(SecretSlot::CardDavPassword(account))?;
    let mail_login = |mail: &fluxmail_proto::Account| {
        mail.settings
            .as_ref()
            .and_then(ServerSettings::username)
            .map_or_else(|| mail.address.as_str().to_owned(), str::to_owned)
    };
    let username = settings
        .username
        .clone()
        .unwrap_or_else(|| mail_login(&mail));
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

fn sync_books(
    shared: &Shared,
    session: &mut dyn AddressBookSession,
    account: AccountId,
    changed: &mut bool,
) -> Result<(), Error> {
    let books = session.address_books()?;
    {
        let mut storage = shared.lock()?;
        let known = storage.address_books(account)?;
        for gone in known
            .iter()
            .filter(|book| !books.iter().any(|remote| remote.href == book.href))
        {
            storage.delete_address_book(account, &gone.href)?;
            *changed = true;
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
            changed: &mut *changed,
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
    changed: &'a mut bool,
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
            let mut pending = storage.book_contacts(self.account, &self.book.href)?;
            pending.retain(|stored| {
                matches!(stored.state, ContactState::Modified | ContactState::Deleted)
            });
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
                        }),
                );
            }
            pending
        };
        for stored in pending {
            self.push(stored)?;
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
                    Stored::Conflict => {
                        // A card of that name is there: ours, when an
                        // earlier upload went through and its answer was
                        // lost. Replace it with this version.
                        let Some(card) = self.fetch_one(&href)? else {
                            return Ok(());
                        };
                        stored.link = Some(self.link(&href, Some(card.etag)));
                        stored.state = ContactState::Modified;
                        self.push(stored)
                    }
                }
            }
            ContactState::Modified => {
                let Some(link) = stored.link.clone() else {
                    stored.state = ContactState::Created;
                    return self.push(stored);
                };
                let etag = match link.etag {
                    Some(etag) => etag,
                    None => match self.fetch_one(&link.href)? {
                        Some(card) => card.etag,
                        None => {
                            // Gone from the server: write it again.
                            stored.link = None;
                            stored.state = ContactState::Created;
                            return self.push(stored);
                        }
                    },
                };
                let text = card_text(&stored, now);
                match self
                    .session
                    .put(&link.href, &text, &Condition::Match(etag))?
                {
                    Stored::Saved { etag, .. } => self.saved(&stored, &text, &link.href, etag),
                    Stored::Conflict => self.server_wins(&stored, &link.href),
                }
            }
            ContactState::Deleted => {
                let Some(link) = stored.link.clone() else {
                    return self.forget(&stored);
                };
                let etag = match link.etag {
                    Some(etag) => etag,
                    None => match self.fetch_one(&link.href)? {
                        Some(card) => card.etag,
                        None => return self.forget(&stored),
                    },
                };
                match self.session.delete(&link.href, &etag)? {
                    Removed::Removed | Removed::Missing => self.forget(&stored),
                    Removed::Conflict => self.server_wins(&stored, &link.href),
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
            // Removed here while the card went up: take it off again.
            if let Some(etag) = etag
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
        *self.changed = true;
        Ok(())
    }

    /// The contact was removed on the server and here.
    fn forget(&mut self, stored: &StoredContact) -> Result<(), Error> {
        self.shared.lock()?.delete_contact(stored.contact.id)?;
        *self.changed = true;
        Ok(())
    }

    /// The card changed on the server after the version `stored` was made
    /// from: the server's version replaces the local one, edit or removal.
    fn server_wins(&mut self, stored: &StoredContact, href: &str) -> Result<(), Error> {
        log::info!(
            "account {}: the card {href} changed on the server; its version replaces the edit made here",
            self.account
        );
        match self.fetch_one(href)? {
            Some(card) => {
                let mut storage = self.shared.lock()?;
                let held = storage.contact(stored.contact.id)?;
                self.apply(&mut *storage, held, &card)?;
                Ok(())
            }
            None => {
                let mut storage = self.shared.lock()?;
                *self.changed = true;
                if stored.state == ContactState::Deleted {
                    storage.delete_contact(stored.contact.id)?;
                } else {
                    let mut stored = stored.clone();
                    stored.link = None;
                    stored.state = ContactState::Created;
                    storage.update_contact(&stored)?;
                }
                Ok(())
            }
        }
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
        let held: HashMap<String, StoredContact> = self
            .shared
            .lock()?
            .book_contacts(self.account, &self.book.href)?
            .into_iter()
            .filter_map(|stored| Some((stored.link.as_ref()?.href.clone(), stored)))
            .collect();
        {
            let mut storage = self.shared.lock()?;
            for href in removed {
                let Some(stored) = held.get(href) else {
                    continue;
                };
                match stored.state {
                    ContactState::Clean | ContactState::Deleted => {
                        storage.delete_contact(stored.contact.id)?;
                    }
                    // Edited here, removed there: the edit is kept, as a
                    // contact to write again.
                    ContactState::Modified | ContactState::Created => {
                        let mut stored = stored.clone();
                        stored.link = None;
                        stored.state = ContactState::Created;
                        storage.update_contact(&stored)?;
                    }
                }
                *self.changed = true;
            }
        }
        let wanted: Vec<String> = changed
            .iter()
            .filter(|entry| match held.get(&entry.href) {
                Some(stored) => {
                    stored.state == ContactState::Clean
                        && stored
                            .link
                            .as_ref()
                            .is_none_or(|link| link.etag.as_deref() != Some(entry.etag.as_str()))
                }
                None => true,
            })
            .map(|entry| entry.href.clone())
            .collect();
        for hrefs in wanted.chunks(MULTIGET) {
            let cards = self.session.fetch(&self.book.href, hrefs)?;
            let mut storage = self.shared.lock()?;
            for card in cards {
                let existing = held.get(&card.href).cloned();
                self.apply(&mut *storage, existing, &card)?;
            }
        }
        Ok(())
    }

    /// Keeps the card as the contact it is, replacing the contact `existing`
    /// that has its resource. A card that cannot be read is left out.
    fn apply(
        &mut self,
        storage: &mut dyn crate::Storage,
        existing: Option<StoredContact>,
        card: &RemoteCard,
    ) -> Result<(), Error> {
        let Some(parsed) = VCard::parse_all(&card.vcard)
            .ok()
            .and_then(|cards| cards.into_iter().next())
        else {
            log::warn!(
                "account {}: the card {} is not a readable vCard; skipped",
                self.account,
                card.href
            );
            return Ok(());
        };
        let fields = normalize(parsed.fields(), false)?;
        let uid = parsed.uid().unwrap_or_else(|| card.href.clone());
        let link = Some(self.link(&card.href, Some(card.etag.clone())));
        let (id, uses, last_used) = existing.as_ref().map_or((None, 0, None), |old| {
            (
                Some(old.contact.id),
                old.contact.uses,
                old.contact.last_used,
            )
        });
        let mut stored = StoredContact {
            contact: Contact {
                id: id.unwrap_or_else(|| fluxmail_proto::ContactId::new(0)),
                fields,
                uid,
                collected: false,
                uses,
                last_used,
                source: Some(self.source()),
            },
            link,
            vcard: Some(card.vcard.clone()),
            members: parsed.is_group().then(|| parsed.members()),
            state: ContactState::Clean,
        };
        absorb_collected(storage, &mut stored)?;
        if id.is_some() {
            storage.update_contact(&stored)?;
        } else {
            storage.insert_contact(&stored)?;
        }
        *self.changed = true;
        Ok(())
    }
}

/// The card to upload for `stored`: the one kept with it, which carries
/// the properties the address book does not model.
fn card_text(stored: &StoredContact, now: i64) -> String {
    match &stored.vcard {
        Some(text) => text.clone(),
        None => match &stored.members {
            Some(members) => VCard::new_group(
                &stored.contact.uid,
                &stored.contact.fields.name,
                members,
                now,
            ),
            None => VCard::new(&stored.contact.uid, &stored.contact.fields, now),
        }
        .serialize(),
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
