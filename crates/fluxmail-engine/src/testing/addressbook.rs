//! A scripted address book server: what its books hold is set by the test,
//! and what the engine did to it is shown back. It versions every change
//! like a CardDAV server with `sync-collection` does, or, switched to
//! [`legacy`](FakeAddressBook::legacy), like one that only has a change tag.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use super::engine::{
    AddressBookConnector, AddressBookSession, BookChanges, BookState, Condition, Credential,
    Fetched, Login, RemoteAddressBook, RemoteCard, RemoteEntry, RemoteError, RemoteErrorKind,
    Removed, StoreConnector, StoreSession, Stored,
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
    names_uids: bool,
    /// Changes to a card that holds the text fail with the kind.
    refusals: Vec<(String, RemoteErrorKind)>,
    /// The next upload is saved in part, for a reason of this kind.
    cut_short: Option<RemoteErrorKind>,
    down: bool,
    listing_down: bool,
    /// What each call was, in order.
    log: Vec<String>,
    /// The `(url, username)` of every session opened.
    sessions: Vec<(String, String)>,
    /// URLs that refuse before the login check, and why.
    failures: BTreeMap<String, (RemoteErrorKind, String)>,
    during_fetch: Option<Box<dyn FnOnce() + Send>>,
    /// Cards the server has and cannot give.
    unreadable: BTreeSet<String>,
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

    /// Like [`assign_hrefs`](Self::assign_hrefs), and the name is the card's
    /// `UID` too, as with Google and Microsoft Graph.
    pub(crate) fn names_uids(&self) {
        let mut data = locked(&self.0);
        data.assign_hrefs = true;
        data.names_uids = true;
    }

    /// Fails the upload and the removal of a card that holds `text`.
    pub(crate) fn refuse(&self, text: &str, kind: RemoteErrorKind) {
        locked(&self.0).refusals.push((text.to_owned(), kind));
    }

    /// Takes back every [`refuse`](Self::refuse).
    pub(crate) fn accept_all(&self) {
        locked(&self.0).refusals.clear();
    }

    /// Takes the next upload, and says a later step of it failed.
    pub(crate) fn cut_next_put_short(&self, kind: RemoteErrorKind) {
        locked(&self.0).cut_short = Some(kind);
    }

    /// Refuses every connection as an unreachable server does.
    pub(crate) fn set_down(&self, down: bool) {
        locked(&self.0).down = down;
    }

    /// Is found to be down only once the books are listed: connecting sends
    /// nothing yet, as with CardDAV.
    pub(crate) fn set_listing_down(&self, down: bool) {
        locked(&self.0).listing_down = down;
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

    /// Fetching the card at `href` fails for that card alone, or works again.
    pub(crate) fn set_unreadable(&self, href: &str, unreadable: bool) {
        let mut data = locked(&self.0);
        if unreadable {
            data.unreadable.insert(href.to_owned());
        } else {
            data.unreadable.remove(href);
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

/// The `UID` line of a card.
fn uid_line(vcard: &str) -> Option<&str> {
    vcard.lines().find(|line| line.starts_with("UID:"))
}

impl Data {
    fn refusal(&self, vcard: &str) -> Option<RemoteError> {
        self.refusals
            .iter()
            .find(|(text, _)| vcard.contains(text.as_str()))
            .map(|(text, kind)| {
                let error = RemoteError::new(*kind, format!("no change to {text}"));
                // A server that is away answers no upload: an `Unreachable`
                // one is its HTTP 500.
                if *kind == RemoteErrorKind::Unreachable {
                    error.as_answer()
                } else {
                    error
                }
            })
    }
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
        let data = locked(&self.0);
        if data.listing_down {
            return Err(RemoteError::new(
                RemoteErrorKind::Unreachable,
                "the address book server is down",
            ));
        }
        Ok(data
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

    fn fetch(&mut self, book: &str, hrefs: &[String]) -> Result<Fetched, RemoteError> {
        let action = locked(&self.0).during_fetch.take();
        if let Some(action) = action {
            action();
        }
        let mut data = locked(&self.0);
        let mut found = Fetched::default();
        for href in hrefs {
            data.log.push(format!("fetch {href}"));
            if data.unreadable.contains(href) {
                found.unread.push(href.clone());
            } else if let Some(card) = data.book_mut(book).cards.get(href) {
                found.cards.push(RemoteCard {
                    href: href.clone(),
                    etag: card.etag.clone(),
                    vcard: card.vcard.clone(),
                });
            }
        }
        Ok(found)
    }

    fn uid_of(&self, href: &str) -> Option<String> {
        locked(&self.0).names_uids.then(|| href.to_owned())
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
        if let Some(error) = data.refusal(vcard) {
            return Err(error);
        }
        let names_uids = data.names_uids;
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
            return Ok(Stored::Conflict { href: None });
        }
        let creates = assign && matches!(condition, Condition::Create);
        // A server with its own names finds a card made earlier by its UID.
        if creates
            && let Some((held, _)) = book
                .cards
                .iter()
                .find(|(_, card)| uid_line(&card.vcard) == uid_line(vcard))
        {
            return Ok(Stored::Conflict {
                href: Some(held.clone()),
            });
        }
        let placed = creates.then(|| format!("{}srv{}", book.href, book.revision + 1));
        let place = placed.as_deref().unwrap_or(href);
        let etag = match uid_line(vcard).filter(|_| names_uids) {
            Some(line) => book.write(place, &vcard.replacen(line, &format!("UID:{place}"), 1)),
            None => book.write(place, vcard),
        };
        let etag = (!silent).then_some(etag);
        Ok(match data.cut_short.take() {
            Some(kind) => Stored::Partial {
                href: placed,
                etag,
                error: RemoteError::new(kind, "the picture did not go up"),
            },
            None => Stored::Saved { href: placed, etag },
        })
    }

    fn delete(&mut self, href: &str, etag: &str) -> Result<Removed, RemoteError> {
        let mut data = locked(&self.0);
        data.log.push(format!("delete {href} {etag}"));
        let refusal = data
            .books
            .iter()
            .find_map(|book| book.cards.get(href))
            .and_then(|card| data.refusal(&card.vcard));
        if let Some(error) = refusal {
            return Err(error);
        }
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
