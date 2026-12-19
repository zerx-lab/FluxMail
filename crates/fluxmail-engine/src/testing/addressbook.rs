//! A scripted address book server: what its books hold is set by the test,
//! and what the engine did to it is shown back. It versions every change
//! like a CardDAV server with `sync-collection` does, or, switched to
//! [`legacy`](FakeAddressBook::legacy), like one that only has a change tag.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use super::engine::{
    AddressBookConnector, AddressBookSession, BookChanges, BookState, Condition, Credential, Login,
    RemoteAddressBook, RemoteCard, RemoteEntry, RemoteError, RemoteErrorKind, Removed,
    StoreConnector, StoreSession, Stored,
};
use super::locked;

struct Card {
    etag: String,
    vcard: String,
    revision: u64,
}

struct Book {
    href: String,
    name: String,
    revision: u64,
    cards: BTreeMap<String, Card>,
    /// The cards removed, and the revision that removed each.
    removed: Vec<(String, u64)>,
}

#[derive(Default)]
struct Data {
    books: Vec<Book>,
    /// The login the server accepts; any when `None`.
    login: Option<(String, String)>,
    legacy: bool,
    silent_puts: bool,
    assign_hrefs: bool,
    down: bool,
    /// What each call was, in order.
    log: Vec<String>,
    /// The `(url, username)` of every session opened.
    sessions: Vec<(String, String)>,
    /// URLs that refuse before the login check, and why.
    failures: BTreeMap<String, (RemoteErrorKind, String)>,
    during_fetch: Option<Box<dyn FnOnce() + Send>>,
}

/// Address books by URL. Clones share state.
#[derive(Clone, Default)]
pub(crate) struct FakeAddressBook(Arc<Mutex<Data>>);

impl FakeAddressBook {
    /// Adds an empty address book.
    pub(crate) fn add_book(&self, href: &str, name: &str) {
        locked(&self.0).books.push(Book {
            href: href.to_owned(),
            name: name.to_owned(),
            revision: 0,
            cards: BTreeMap::new(),
            removed: Vec::new(),
        });
    }

    /// Accepts only this login.
    pub(crate) fn require_login(&self, username: &str, password: &str) {
        locked(&self.0).login = Some((username.to_owned(), password.to_owned()));
    }

    /// Serves like a server without `sync-collection`: the change tag says
    /// whether anything changed, and a change is found by reading everything.
    pub(crate) fn legacy(&self) {
        locked(&self.0).legacy = true;
    }

    /// Does not say the new entity tag after an upload.
    pub(crate) fn silent_puts(&self) {
        locked(&self.0).silent_puts = true;
    }

    /// Names the cards it creates itself, as a server with its own ids
    /// does (JMAP, an API), and says where an upload put one.
    pub(crate) fn assign_hrefs(&self) {
        locked(&self.0).assign_hrefs = true;
    }

    /// Refuses every connection as an unreachable server does.
    pub(crate) fn set_down(&self, down: bool) {
        locked(&self.0).down = down;
    }

    /// Refuses connections to `url` with `kind` before checking the login.
    pub(crate) fn fail_url(&self, url: &str, kind: RemoteErrorKind, message: &str) {
        locked(&self.0)
            .failures
            .insert(url.to_owned(), (kind, message.to_owned()));
    }

    /// Somebody else writes the card; returns its entity tag.
    pub(crate) fn put(&self, book: &str, href: &str, vcard: &str) -> String {
        let mut data = locked(&self.0);
        let book = data.book_mut(book);
        book.write(href, vcard)
    }

    /// Somebody else removes the card.
    pub(crate) fn remove(&self, book: &str, href: &str) {
        let mut data = locked(&self.0);
        let book = data.book_mut(book);
        book.revision += 1;
        if book.cards.remove(href).is_some() {
            book.removed.push((href.to_owned(), book.revision));
        }
    }

    /// Runs an action during the next fetch, before the engine applies its cards.
    pub(crate) fn during_next_fetch(&self, action: impl FnOnce() + Send + 'static) {
        locked(&self.0).during_fetch = Some(Box::new(action));
    }

    /// The card and its entity tag as the server holds it.
    pub(crate) fn card(&self, book: &str, href: &str) -> Option<(String, String)> {
        let data = locked(&self.0);
        let book = data.books.iter().find(|candidate| candidate.href == book)?;
        let card = book.cards.get(href)?;
        Some((card.etag.clone(), card.vcard.clone()))
    }

    /// How many cards the book holds.
    pub(crate) fn count(&self, book: &str) -> usize {
        locked(&self.0)
            .books
            .iter()
            .find(|candidate| candidate.href == book)
            .map_or(0, |book| book.cards.len())
    }

    /// What the engine asked, in order: `put <href> create`,
    /// `put <href> match <etag>`, `delete <href> <etag>`, `changes <book>`,
    /// `fetch <href>`.
    pub(crate) fn log(&self) -> Vec<String> {
        locked(&self.0).log.clone()
    }

    pub(crate) fn clear_log(&self) {
        locked(&self.0).log.clear();
    }

    /// The `(url, username)` of every session opened.
    pub(crate) fn sessions(&self) -> Vec<(String, String)> {
        locked(&self.0).sessions.clone()
    }
}

impl Data {
    fn book_mut(&mut self, href: &str) -> &mut Book {
        let index = self
            .books
            .iter()
            .position(|book| book.href == href)
            .unwrap_or_else(|| panic!("the fake server has no address book {href}"));
        &mut self.books[index]
    }
}

impl Book {
    /// Stores the card and returns its entity tag.
    fn write(&mut self, href: &str, vcard: &str) -> String {
        self.revision += 1;
        let etag = format!("\"{}\"", self.revision);
        self.removed.retain(|(removed, _)| removed != href);
        self.cards.insert(
            href.to_owned(),
            Card {
                etag: etag.clone(),
                vcard: vcard.to_owned(),
                revision: self.revision,
            },
        );
        etag
    }

    fn state(&self, legacy: bool) -> BookState {
        BookState {
            ctag: Some(format!("c{}", self.revision)),
            sync_token: (!legacy).then(|| format!("t{}", self.revision)),
        }
    }

    fn entry(href: &str, card: &Card) -> RemoteEntry {
        RemoteEntry {
            href: href.to_owned(),
            etag: card.etag.clone(),
        }
    }
}

impl AddressBookConnector for FakeAddressBook {
    fn connect(
        &self,
        url: &str,
        login: &Login<'_>,
    ) -> Result<Box<dyn AddressBookSession>, RemoteError> {
        let mut data = locked(&self.0);
        if data.down {
            return Err(RemoteError::new(
                RemoteErrorKind::Unreachable,
                "the address book server is down",
            ));
        }
        if let Some((kind, message)) = data.failures.get(url) {
            return Err(RemoteError::new(*kind, message.clone()));
        }
        if let Some((username, password)) = &data.login {
            let ok = login.username == username
                && matches!(login.credential, Credential::Password(given) if given == password.as_str());
            if !ok {
                return Err(RemoteError::new(
                    RemoteErrorKind::Rejected,
                    "the address book server refused the login",
                ));
            }
        }
        data.sessions
            .push((url.to_owned(), login.username.to_owned()));
        Ok(Box::new(Session(Arc::clone(&self.0))))
    }
}

struct Session(Arc<Mutex<Data>>);

impl AddressBookSession for Session {
    fn address_books(&mut self) -> Result<Vec<RemoteAddressBook>, RemoteError> {
        Ok(locked(&self.0)
            .books
            .iter()
            .map(|book| RemoteAddressBook {
                href: book.href.clone(),
                name: book.name.clone(),
            })
            .collect())
    }

    fn changes(&mut self, book: &str, state: &BookState) -> Result<BookChanges, RemoteError> {
        let mut data = locked(&self.0);
        data.log.push(format!("changes {book}"));
        let legacy = data.legacy;
        let book = data.book_mut(book);
        let now = book.state(legacy);
        if state.ctag.is_some() && state.ctag == now.ctag {
            return Ok(BookChanges::Unchanged);
        }
        let since = state
            .sync_token
            .as_deref()
            .and_then(|token| token.strip_prefix('t'))
            .and_then(|revision| revision.parse::<u64>().ok())
            .filter(|_| !legacy);
        Ok(match since {
            Some(since) => BookChanges::Delta {
                state: now,
                changed: book
                    .cards
                    .iter()
                    .filter(|(_, card)| card.revision > since)
                    .map(|(href, card)| Book::entry(href, card))
                    .collect(),
                removed: book
                    .removed
                    .iter()
                    .filter(|(_, revision)| *revision > since)
                    .map(|(href, _)| href.clone())
                    .collect(),
            },
            None => BookChanges::Full {
                state: now,
                entries: book
                    .cards
                    .iter()
                    .map(|(href, card)| Book::entry(href, card))
                    .collect(),
            },
        })
    }

    fn fetch(&mut self, book: &str, hrefs: &[String]) -> Result<Vec<RemoteCard>, RemoteError> {
        let action = locked(&self.0).during_fetch.take();
        if let Some(action) = action {
            action();
        }
        let mut data = locked(&self.0);
        let mut found = Vec::new();
        for href in hrefs {
            data.log.push(format!("fetch {href}"));
            if let Some(card) = data.book_mut(book).cards.get(href) {
                found.push(RemoteCard {
                    href: href.clone(),
                    etag: card.etag.clone(),
                    vcard: card.vcard.clone(),
                });
            }
        }
        Ok(found)
    }

    fn put(
        &mut self,
        href: &str,
        vcard: &str,
        condition: &Condition,
    ) -> Result<Stored, RemoteError> {
        let mut data = locked(&self.0);
        let (silent, assign) = (data.silent_puts, data.assign_hrefs);
        data.log.push(match condition {
            Condition::Create => format!("put {href} create"),
            Condition::Match(etag) => format!("put {href} match {etag}"),
        });
        let Some(index) = data
            .books
            .iter()
            .position(|book| href.starts_with(&book.href))
        else {
            return Err(RemoteError::new(
                RemoteErrorKind::Protocol,
                "no address book holds that URL",
            ));
        };
        let book = &mut data.books[index];
        let held = book.cards.get(href).map(|card| card.etag.clone());
        let holds = match condition {
            Condition::Create => held.is_none(),
            Condition::Match(etag) => held.as_ref() == Some(etag),
        };
        if !holds {
            return Ok(Stored::Conflict);
        }
        let placed = (assign && matches!(condition, Condition::Create))
            .then(|| format!("{}srv{}", book.href, book.revision + 1));
        let etag = book.write(placed.as_deref().unwrap_or(href), vcard);
        Ok(Stored::Saved {
            href: placed,
            etag: (!silent).then_some(etag),
        })
    }

    fn delete(&mut self, href: &str, etag: &str) -> Result<Removed, RemoteError> {
        let mut data = locked(&self.0);
        data.log.push(format!("delete {href} {etag}"));
        let Some(index) = data
            .books
            .iter()
            .position(|book| href.starts_with(&book.href))
        else {
            return Ok(Removed::Missing);
        };
        let book = &mut data.books[index];
        match book.cards.get(href) {
            None => Ok(Removed::Missing),
            Some(card) if card.etag != etag => Ok(Removed::Conflict),
            Some(_) => {
                book.revision += 1;
                book.cards.remove(href);
                book.removed.push((href.to_owned(), book.revision));
                Ok(Removed::Removed)
            }
        }
    }
}

/// A mail server that keeps its address book next to the mail, with
/// [`FakeAddressBook`] for the address book. It opens no mail session.
pub(crate) struct MailBook(pub(crate) FakeAddressBook);

impl StoreConnector for MailBook {
    fn connect(
        &self,
        _endpoint: &str,
        _login: &Login<'_>,
    ) -> Result<Box<dyn StoreSession>, RemoteError> {
        Err(RemoteError::new(
            RemoteErrorKind::Unsupported,
            "the fake mail server opens no mail session",
        ))
    }

    fn address_book(
        &self,
        endpoint: &str,
        login: &Login<'_>,
    ) -> Result<Box<dyn AddressBookSession>, RemoteError> {
        self.0.connect(endpoint, login)
    }
}
