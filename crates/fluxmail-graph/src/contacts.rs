//! Outlook contacts (Microsoft Graph) as the engine's address book session.
//! The engine speaks vCard, a card's `href` and its entity tag; the session
//! bridges them to Graph's `contact` resource:
//!
//! - **Books**: the default Contacts folder first (the engine puts a new
//!   contact in the first book) and the folders directly under it
//!   (`contactFolders`; folders nested deeper are not offered). A book's
//!   `href` is the folder's id and a `/`. `v1.0` does not list the default
//!   folder, so its id comes from the well-known name `contacts`; where
//!   Graph does not know the name, from the `parentFolderId` of a contact in
//!   it (`/contacts?$top=1`, the workaround Microsoft documents for it).
//! - **Cards**: a card's `href` is the contact's id and its entity tag the
//!   `changeKey`. The card's `UID` is the id too: an Outlook contact has no
//!   `UID` of its own. The session converts a contact to vCard text (see
//!   [`contact`]) and, on a write, sends only the properties that differ
//!   from what the server has, so everything the engine does not model (a
//!   middle name, a department, a manager, IM addresses, ...) stays.
//! - **Changes**: a folder's `contacts/delta`. The state is the delta link
//!   without its origin. A link Graph no longer knows (HTTP 410, a
//!   `syncStateNotFound`-like code) starts the folder over; so does a first
//!   sync. The contacts a round pages through are kept for the `fetch` that
//!   follows, so a listing is read once. A contact moved to another folder
//!   is reported removed by the folder it left.
//! - **Pictures** are `contacts/{id}/photo/$value`: read with each card (one
//!   request per card; Graph has no flag that says a contact has one) and
//!   written when the card's picture differs from the contact's. A picture
//!   cannot be removed (the API has no such call), a type but JPEG and PNG
//!   is not written, and one Graph refuses is left unwritten: the contact's
//!   other changes are kept. One that could not be sent now (throttling, no
//!   connection) makes the upload a partial save, and goes up later.
//! - **Groups**: Outlook has no contact groups; a group card is refused as
//!   unsupported.
//!
//! A token without the Contacts scope is refused with 403, which is no
//! reason to try again: opening the session fails as unsupported, and the
//! engine takes the account to have no address book. A write the server
//! forbids (a shared folder that is read-only) ends as a conflict, so the
//! server's version replaces the edit.
//!
//! Graph cannot find a contact by the card's `UID`, so an upload whose
//! answer was lost and that is sent again makes a second contact.

mod contact;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use fluxmail_engine::vcard::VCard;
use fluxmail_engine::{
    AddressBookSession, BookChanges, BookState, Condition, RemoteAddressBook, RemoteCard,
    RemoteEntry, RemoteError, RemoteErrorKind, Removed, Stored,
};
use fluxmail_proto::{Bytes, ContactFields, ContactPhoto};
use serde::Deserialize;
use serde_json::{Value, json};
use ureq::http::Method;

use crate::http::{Body, Http, Reply, protocol, segment, unsupported};

/// What came of writing a contact's picture.
enum Photo {
    /// Nothing was written: the contact has that picture already, or Graph
    /// does not take it.
    Kept,
    /// The picture is up; with the contact's new tag, unless it could not
    /// be read back.
    Written(Option<String>),
}

/// How an upload ended whose contact is saved as version `etag`, and whose
/// picture went as `photo` says.
fn saved(href: Option<String>, etag: Option<String>, photo: Result<Photo, RemoteError>) -> Stored {
    match photo {
        Ok(Photo::Kept) => Stored::Saved { href, etag },
        Ok(Photo::Written(etag)) => Stored::Saved { href, etag },
        Err(error) => Stored::Partial { href, etag, error },
    }
}

/// What Graph calls the default Contacts folder.
const DEFAULT_FOLDER: &str = "contacts";
/// What the default folder is called when Graph does not say.
const DEFAULT_NAME: &str = "Contacts";

/// How many contacts or folders one page lists.
const PAGE: u32 = 100;
/// How many bytes of contacts read while listing changes are kept for the
/// engine's `fetch` that follows.
const CACHE_BYTES: usize = 8 * 1024 * 1024;
/// The largest picture read or written, in bytes.
const MAX_PHOTO: usize = 5 * 1024 * 1024;

/// A contact folder.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Folder {
    id: String,
    #[serde(default)]
    display_name: String,
}

/// One page of a folder listing.
#[derive(Deserialize)]
struct FolderPage {
    #[serde(default)]
    value: Vec<Folder>,
    #[serde(rename = "@odata.nextLink")]
    next_link: Option<String>,
}

/// One page of a delta round.
#[derive(Deserialize)]
struct DeltaPage {
    #[serde(default)]
    value: Vec<Value>,
    #[serde(rename = "@odata.nextLink")]
    next_link: Option<String>,
    #[serde(rename = "@odata.deltaLink")]
    delta_link: Option<String>,
}

/// What a delta round reported.
struct Round {
    changed: BTreeMap<String, RemoteEntry>,
    removed: BTreeSet<String>,
    /// The delta link that ends the round, without its origin.
    state: String,
}

/// A signed-in Graph connection as an address book session.
pub(crate) struct ContactSession {
    http: Http,
    /// The default Contacts folder.
    default: Folder,
    /// What was read while listing changes, by `href`, with its size, for
    /// the `fetch` that follows.
    held: HashMap<String, (usize, Value)>,
    cached: usize,
}

/// The error a refused request means. A token without the Contacts scope is
/// refused with 403.
fn refused(reply: &Reply) -> RemoteError {
    if reply.status == 403 {
        return unsupported(
            "Graph refused the contacts: the account was signed in before FluxMail asked for \
             them, or the mailbox is not open to it; sign in to the account again to allow it",
        );
    }
    reply.error()
}

/// `reply` when it succeeded, else the error it means.
fn checked(reply: Reply) -> Result<Reply, RemoteError> {
    if reply.is_success() {
        Ok(reply)
    } else {
        Err(refused(&reply))
    }
}

/// What came of asking for one contact, or for its picture.
enum Part {
    Read(Reply),
    /// There is none.
    Gone,
    /// Graph fails on this one alone.
    Unread,
}

/// The picture `reply` holds; `None` when it is empty or too large.
fn picture(reply: Reply) -> Option<ContactPhoto> {
    if reply.body.is_empty() || reply.body.len() > MAX_PHOTO {
        return None;
    }
    let media_type = reply
        .content_type()
        .filter(|media_type| media_type.starts_with("image/"))
        .unwrap_or("image/jpeg")
        .to_ascii_lowercase();
    Some(ContactPhoto {
        media_type,
        data: Bytes(reply.body),
    })
}

/// The card of a contact as read.
fn card(contact: &Value, photo: Option<ContactPhoto>) -> Option<RemoteCard> {
    let id = contact.get("id").and_then(Value::as_str)?;
    let etag = contact::etag_of(contact)?;
    let fields = contact::fields_of(contact, photo);
    Some(RemoteCard {
        href: id.to_owned(),
        etag,
        vcard: VCard::new(id, &fields, contact::updated(contact)).serialize(),
    })
}

/// Whether Graph says the contact is not there (or its id is no id).
fn is_gone(reply: &Reply) -> bool {
    reply.status == 404
        || (reply.status == 400 && reply.error_code().as_deref() == Some("erroridmalformed"))
}

/// The id of the folder a book `href` names.
fn book_id(href: &str) -> Result<&str, RemoteError> {
    href.split('/')
        .next()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| protocol(format!("{href} does not name an address book")))
}

impl ContactSession {
    /// Signs in with the token `http` carries: finds the default Contacts
    /// folder, which is the first request, so a token that Graph refuses
    /// contacts for fails here.
    pub(crate) fn open(http: Http) -> Result<Self, RemoteError> {
        let default = Self::default_folder(&http)?;
        Ok(Self {
            http,
            default,
            held: HashMap::new(),
            cached: 0,
        })
    }

    fn default_folder(http: &Http) -> Result<Folder, RemoteError> {
        let reply = http.get(
            &http.under(&format!(
                "/contactFolders/{DEFAULT_FOLDER}?$select=id,displayName"
            )),
            None,
        )?;
        if reply.is_success() {
            let mut folder: Folder = reply.json()?;
            if folder.display_name.is_empty() {
                folder.display_name = DEFAULT_NAME.to_owned();
            }
            return Ok(folder);
        }
        if !matches!(reply.status, 400 | 404) {
            return Err(refused(&reply));
        }
        // Graph does not know the well-known name: a contact of the folder
        // says which folder it is in.
        let reply =
            checked(http.get(&http.under("/contacts?$top=1&$select=parentFolderId"), None)?)?;
        let page: DeltaPage = reply.json()?;
        let id = page
            .value
            .first()
            .and_then(|contact| contact.get("parentFolderId"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                protocol("Graph does not say which folder is the default contacts one")
            })?;
        Ok(Folder {
            id: id.to_owned(),
            display_name: DEFAULT_NAME.to_owned(),
        })
    }

    fn forget(&mut self) {
        self.held.clear();
        self.cached = 0;
    }

    fn remember(&mut self, id: &str, contact: Value) {
        let size = serde_json::to_vec(&contact).map_or(usize::MAX, |bytes| bytes.len());
        if let Some((old, _)) = self.held.remove(id) {
            self.cached = self.cached.saturating_sub(old);
        }
        if self.cached.saturating_add(size) <= CACHE_BYTES {
            self.cached += size;
            self.held.insert(id.to_owned(), (size, contact));
        }
    }

    /// The target of contact `id`.
    fn target(&self, id: &str) -> String {
        self.http.under(&format!("/contacts/{}", segment(id)))
    }

    // ---------------------------------------------------------------- reading

    /// The contact `id` (only the properties of `select` when it is given);
    /// `None` when it is gone.
    fn load(&self, id: &str, select: Option<&str>) -> Result<Option<Value>, RemoteError> {
        let mut target = self.target(id);
        if let Some(select) = select {
            target.push_str("?$select=");
            target.push_str(select);
        }
        let reply = self.http.get(&target, None)?;
        if is_gone(&reply) {
            return Ok(None);
        }
        checked(reply)?.json().map(Some)
    }

    /// The target of the picture of contact `id`.
    fn photo_target(&self, id: &str) -> String {
        format!("{}/photo/$value", self.target(id))
    }

    /// The picture a contact has; `None` when it has none, or one that is
    /// too large.
    fn photo(&self, id: &str) -> Result<Option<ContactPhoto>, RemoteError> {
        let reply = self.http.get(&self.photo_target(id), None)?;
        if is_gone(&reply) {
            return Ok(None);
        }
        checked(reply).map(picture)
    }

    /// Asks for `target`, which is about one contact.
    fn part(&self, target: &str) -> Result<Part, RemoteError> {
        let reply = self.http.get(target, None)?;
        if is_gone(&reply) {
            return Ok(Part::Gone);
        }
        match reply.status {
            // The login, the permission, a rate limit or a server that is
            // away: that is about every contact, and ends the sync.
            401 | 403 | 408 | 429 | 502..=504 => Err(refused(&reply)),
            _ if reply.is_success() => Ok(Part::Read(reply)),
            _ => Ok(Part::Unread),
        }
    }

    /// One delta round from `url`; `None` when Graph no longer knows the
    /// state it names.
    fn round(&mut self, url: &str) -> Result<Option<Round>, RemoteError> {
        let mut changed: BTreeMap<String, RemoteEntry> = BTreeMap::new();
        let mut removed: BTreeSet<String> = BTreeSet::new();
        let mut reply = self.http.get_url(url, Some(PAGE))?;
        loop {
            if reply.is_expired_delta() {
                return Ok(None);
            }
            let page: DeltaPage = checked(reply)?.json()?;
            for contact in page.value {
                let Some(id) = contact.get("id").and_then(Value::as_str).map(str::to_owned) else {
                    continue;
                };
                if contact.get("@removed").is_some() {
                    changed.remove(&id);
                    removed.insert(id);
                } else if let Some(etag) = contact::etag_of(&contact) {
                    removed.remove(&id);
                    changed.insert(
                        id.clone(),
                        RemoteEntry {
                            href: id.clone(),
                            etag,
                        },
                    );
                    self.remember(&id, contact);
                }
            }
            match (page.next_link, page.delta_link) {
                (Some(next), _) => reply = self.http.follow(&next, Some(PAGE))?,
                (None, Some(link)) => {
                    return Ok(Some(Round {
                        changed,
                        removed,
                        state: self.http.state_of(&link)?,
                    }));
                }
                (None, None) => {
                    return Err(protocol(
                        "Graph ended the contact changes without a delta link",
                    ));
                }
            }
        }
    }

    /// Every contact of folder `folder`.
    fn full(&mut self, folder: &str) -> Result<BookChanges, RemoteError> {
        self.forget();
        let url = self.http.url(&self.http.under(&format!(
            "/contactFolders/{}/contacts/delta",
            segment(folder)
        )));
        let round = self
            .round(&url)?
            .ok_or_else(|| protocol("Graph called a first contact listing expired"))?;
        Ok(BookChanges::Full {
            state: sync_state(round.state),
            entries: round.changed.into_values().collect(),
        })
    }

    // ---------------------------------------------------------------- writing

    /// Makes the picture of contact `id` the one `wanted` is, when it is not
    /// that already (`known`: the contact may have one). An error means the
    /// picture was not written.
    fn write_photo(
        &self,
        id: &str,
        wanted: Option<&ContactPhoto>,
        known: bool,
    ) -> Result<Photo, RemoteError> {
        // A picture cannot be removed, and only these types are taken.
        let Some(photo) = wanted.filter(|photo| {
            matches!(photo.media_type.as_str(), "image/jpeg" | "image/png")
                && photo.data.len() <= MAX_PHOTO
        }) else {
            return Ok(Photo::Kept);
        };
        if known && self.photo(id)?.is_some_and(|held| held.data == photo.data) {
            return Ok(Photo::Kept);
        }
        let url = self.http.url(&format!("{}/photo/$value", self.target(id)));
        let reply = self.http.send(
            Method::PUT,
            &url,
            &Body::Bytes(&photo.media_type, &photo.data[..]),
            None,
        )?;
        // Graph refusing the picture itself does not undo the contact.
        if matches!(reply.status, 400..=499) && !matches!(reply.status, 401 | 408 | 429) {
            return Ok(Photo::Kept);
        }
        checked(reply)?;
        // Without the new tag the engine reads the contact again.
        let contact = self.load(id, Some("changeKey")).ok().flatten();
        Ok(Photo::Written(contact.as_ref().and_then(contact::etag_of)))
    }

    fn create(&self, folder: &str, wanted: &ContactFields) -> Result<Stored, RemoteError> {
        let body = Value::Object(contact::patch(&json!({}), wanted));
        let target = self
            .http
            .under(&format!("/contactFolders/{}/contacts", segment(folder)));
        let created: Value = checked(self.http.send_json(Method::POST, &target, &body)?)?.json()?;
        let id = created
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| protocol("Graph created a contact without an id"))?;
        // The contact exists from here on. An error alone would hide its id
        // from the engine, which would then create it again.
        let photo = self.write_photo(id, wanted.photo.as_ref(), false);
        Ok(saved(
            Some(id.to_owned()),
            contact::etag_of(&created),
            photo,
        ))
    }

    fn update(
        &self,
        id: &str,
        wanted: &ContactFields,
        expected: &str,
    ) -> Result<Stored, RemoteError> {
        let Some(current) = self.load(id, None)? else {
            return Ok(Stored::Conflict { href: None });
        };
        let mut etag = contact::etag_of(&current);
        if !expected.is_empty() && etag.as_deref() != Some(expected) {
            return Ok(Stored::Conflict { href: None });
        }
        let patch = contact::patch(&current, wanted);
        let edited = !patch.is_empty();
        if edited {
            let reply =
                self.http
                    .send_json(Method::PATCH, &self.target(id), &Value::Object(patch))?;
            // Gone, forbidden, or changed meanwhile: not the engine's to
            // change any more.
            if matches!(reply.status, 403 | 404 | 412) {
                return Ok(Stored::Conflict { href: None });
            }
            let written: Value = checked(reply)?.json()?;
            etag = contact::etag_of(&written).or(etag);
        }
        match self.write_photo(id, wanted.photo.as_ref(), true) {
            // Nothing was written, so there is nothing to keep.
            Err(error) if !edited => Err(error),
            photo => Ok(saved(None, etag, photo)),
        }
    }
}

fn sync_state(link: String) -> BookState {
    BookState {
        ctag: None,
        sync_token: Some(link),
    }
}

impl AddressBookSession for ContactSession {
    fn address_books(&mut self) -> Result<Vec<RemoteAddressBook>, RemoteError> {
        let mut books = vec![RemoteAddressBook {
            href: format!("{}/", self.default.id),
            name: self.default.display_name.clone(),
        }];
        let mut reply = self.http.get(
            &self.http.under(&format!(
                "/contactFolders?$select=id,displayName&$top={PAGE}"
            )),
            None,
        )?;
        loop {
            let page: FolderPage = checked(reply)?.json()?;
            for folder in page.value {
                // `v1.0` may list the default folder with the others.
                if folder.id != self.default.id && !folder.id.is_empty() {
                    books.push(RemoteAddressBook {
                        name: if folder.display_name.is_empty() {
                            folder.id.clone()
                        } else {
                            folder.display_name
                        },
                        href: format!("{}/", folder.id),
                    });
                }
            }
            match page.next_link {
                Some(next) => reply = self.http.follow(&next, None)?,
                None => return Ok(books),
            }
        }
    }

    fn changes(&mut self, book: &str, state: &BookState) -> Result<BookChanges, RemoteError> {
        let folder = book_id(book)?;
        let Some(since) = state.sync_token.as_deref() else {
            return self.full(folder);
        };
        self.forget();
        let Some(round) = self.round(&self.http.link_of(since)?)? else {
            return self.full(folder);
        };
        if round.changed.is_empty() && round.removed.is_empty() {
            return Ok(BookChanges::Unchanged);
        }
        Ok(BookChanges::Delta {
            state: sync_state(round.state),
            changed: round.changed.into_values().collect(),
            removed: round.removed.into_iter().collect(),
        })
    }

    fn fetch(
        &mut self,
        _book: &str,
        hrefs: &[String],
    ) -> Result<fluxmail_engine::Fetched, RemoteError> {
        let mut cards = Vec::with_capacity(hrefs.len());
        let mut unread = Vec::new();
        for href in hrefs {
            let contact: Value = match self.held.remove(href) {
                Some((size, contact)) => {
                    self.cached = self.cached.saturating_sub(size);
                    contact
                }
                None => match self.part(&self.target(href))? {
                    Part::Read(reply) => reply.json()?,
                    Part::Gone => continue,
                    Part::Unread => {
                        unread.push(href.clone());
                        continue;
                    }
                },
            };
            let photo = match self.part(&self.photo_target(href))? {
                Part::Read(reply) => picture(reply),
                Part::Gone => None,
                // Without its picture the card would take the one held here
                // away.
                Part::Unread => {
                    unread.push(href.clone());
                    continue;
                }
            };
            cards.extend(card(&contact, photo));
        }
        Ok(fluxmail_engine::Fetched { cards, unread })
    }

    /// A contact's id is its card's `UID`.
    fn uid_of(&self, href: &str) -> Option<String> {
        Some(href.to_owned())
    }

    fn put(
        &mut self,
        href: &str,
        vcard: &str,
        condition: &Condition,
    ) -> Result<Stored, RemoteError> {
        self.forget();
        let card = VCard::parse_all(vcard)
            .ok()
            .and_then(|cards| cards.into_iter().next())
            .ok_or_else(|| {
                RemoteError::new(
                    RemoteErrorKind::InvalidInput,
                    "the upload holds no readable card",
                )
            })?;
        if card.is_group() {
            return Err(unsupported("Outlook has no contact groups"));
        }
        let fields = card.fields();
        match condition {
            Condition::Create => self.create(book_id(href)?, &fields),
            Condition::Match(expected) => self.update(href, &fields, expected),
        }
    }

    fn delete(&mut self, href: &str, etag: &str) -> Result<Removed, RemoteError> {
        self.forget();
        let Some(current) = self.load(href, Some("changeKey"))? else {
            return Ok(Removed::Missing);
        };
        if !etag.is_empty() && contact::etag_of(&current).as_deref() != Some(etag) {
            return Ok(Removed::Conflict);
        }
        let reply = self.http.send_empty(Method::DELETE, &self.target(href))?;
        match reply.status {
            404 => Ok(Removed::Missing),
            403 | 412 => Ok(Removed::Conflict),
            _ => checked(reply).map(|_| Removed::Removed),
        }
    }
}

#[cfg(test)]
mod tests;
