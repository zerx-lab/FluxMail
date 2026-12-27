//! JMAP for Contacts (RFC 9610) as the engine's address book session.
//!
//! The engine's address book speaks in cards named by `href` and versioned by
//! entity tag, as CardDAV does; a JMAP server names cards by id and versions
//! them by one state for all of them. The session bridges the two:
//!
//! - **Books**: an `AddressBook/get` lists them. A book's `href` is its id
//!   and a `/`, so that a card made in it is placed by the `href` the
//!   engine asks for (`{book}…`). A server without
//!   `urn:ietf:params:jmap:contacts` has no books, so nothing syncs and the
//!   mail is not affected.
//! - **Cards**: a card's `href` is its id and its entity tag a hash of its
//!   JSContact content. The engine reads and writes vCard text; the session
//!   converts (see [`crate::jscontact`]), and on a write sends a PatchObject
//!   of the properties that changed, so everything else on the server's card
//!   stays.
//! - **Changes**: the state of `ContactCard` is the book's sync token.
//!   `ContactCard/changes` and the cards it names come in one request; a
//!   card that is in another book than the one asked about counts as removed
//!   from it, and `cannotCalculateChanges` lists the book again, whole.
//! - **Writes**: `ContactCard/set` with `ifInState` of the state the card was
//!   read at; a state that moved meanwhile reads the card again. A card the
//!   server changed since the entity tag the engine knows is a conflict, and
//!   so is one the server refuses to change (`forbidden`, `notFound`). A
//!   new card is looked for by its `uid` first: an upload whose answer was
//!   lost made it already. If it says something else by now, that is a
//!   conflict too.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use fluxmail_engine::vcard::member_key;
use fluxmail_engine::{
    AddressBookSession, BookChanges, BookState, Condition, RemoteAddressBook, RemoteCard,
    RemoteEntry, RemoteError, RemoteErrorKind, Removed, Stored,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{Batch, ChangesResult, GetResult, SetResult, plan, protocol, unsupported};
use crate::client::JmapSession;
use crate::jscontact::{self, Card, Object};

/// How many cards one `ContactCard/get` asks for: cards may carry photos.
const CARD_CHUNK: usize = 100;
/// How many ids one page of a query lists.
const PAGE: usize = 500;
/// How many times a write starts over when the server's state moved.
const ATTEMPTS: usize = 4;
/// How many bytes of cards read while listing changes are kept for the
/// engine's `fetch` that follows.
const CACHE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BookDoc {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    is_default: bool,
    #[serde(default = "subscribed")]
    is_subscribed: bool,
}

fn subscribed() -> bool {
    true
}

/// A `ContactCard/query` answer.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdList {
    query_state: String,
    ids: Vec<String>,
    #[serde(default)]
    total: Option<u64>,
}

/// A signed-in JMAP session as an address book session.
pub(crate) struct ContactSession {
    client: JmapSession,
    /// Cards read while listing changes, by id, with their size in bytes.
    cards: HashMap<String, (usize, Object)>,
    cached: usize,
}

impl ContactSession {
    pub(crate) fn new(client: JmapSession) -> Self {
        Self {
            client,
            cards: HashMap::new(),
            cached: 0,
        }
    }

    fn account(&self) -> Result<String, RemoteError> {
        self.client.session.contacts_account.clone().ok_or_else(|| {
            unsupported("the server has no contacts (urn:ietf:params:jmap:contacts)")
        })
    }

    /// Keeps `card`, as read while listing changes, for the `fetch` that
    /// follows.
    fn remember(&mut self, card: &Object) {
        let Some(id) = card.get("id").and_then(Value::as_str) else {
            return;
        };
        let Ok(size) = serde_json::to_string(card).map(|text| text.len()) else {
            return;
        };
        if self.cached.saturating_add(size) <= CACHE_BYTES {
            self.cached += size;
            if let Some((old, _)) = self.cards.insert(id.to_owned(), (size, card.clone())) {
                self.cached = self.cached.saturating_sub(old);
            }
        }
    }

    /// Drops the cards kept from an earlier listing.
    fn forget_cards(&mut self) {
        self.cards.clear();
        self.cached = 0;
    }

    /// The cards `ids`, read from the server; ones it does not have are left
    /// out.
    fn read_cards(&mut self, ids: &[String]) -> Result<Vec<Object>, RemoteError> {
        let account = self.account()?;
        let mut found = Vec::with_capacity(ids.len());
        let per_call = self.client.chunk().min(CARD_CHUNK);
        let calls = self.client.session.limits.chunk_calls();
        for group in plan(ids.to_vec(), per_call, calls) {
            let mut batch = Batch::new();
            let gets: Vec<_> = group
                .iter()
                .map(|part| {
                    batch.call(
                        "ContactCard/get",
                        &account,
                        json!({ "ids": crate::api::strings(part) }),
                    )
                })
                .collect();
            let reply = self.client.run(&batch)?;
            for call in &gets {
                let got: GetResult<Object> = reply.require(call)?;
                found.extend(got.list);
            }
        }
        Ok(found)
    }

    /// The cards `ids`: the ones read while listing changes, then the rest
    /// from the server.
    fn take_cards(&mut self, ids: &[String]) -> Result<Vec<Object>, RemoteError> {
        let mut found = Vec::with_capacity(ids.len());
        let mut missing = Vec::new();
        for id in ids {
            match self.cards.remove(id) {
                Some((size, card)) => {
                    self.cached = self.cached.saturating_sub(size);
                    found.push(card);
                }
                None => missing.push(id.clone()),
            }
        }
        if !missing.is_empty() {
            found.extend(self.read_cards(&missing)?);
        }
        Ok(found)
    }

    /// The card `id` and the state it was read at.
    fn load(&mut self, id: &str) -> Result<Option<(String, Object)>, RemoteError> {
        let account = self.account()?;
        let mut batch = Batch::new();
        let get = batch.call("ContactCard/get", &account, json!({ "ids": [id] }));
        let reply = self.client.run(&batch)?;
        let got: GetResult<Object> = reply.require(&get)?;
        Ok(got.list.into_iter().next().map(|card| (got.state, card)))
    }

    /// Runs `list` until the pages it reads are all of one list: it gives
    /// `None` when the query state moved between two of them, as a card that
    /// moved up a position would then be passed over.
    fn settled<T>(
        &mut self,
        mut list: impl FnMut(&mut Self) -> Result<Option<T>, RemoteError>,
    ) -> Result<T, RemoteError> {
        for _ in 0..ATTEMPTS {
            if let Some(listed) = list(self)? {
                return Ok(listed);
            }
        }
        Err(RemoteError::new(
            RemoteErrorKind::Unreachable,
            "the address book kept changing while it was listed",
        ))
    }

    /// The state of the cards, and the ids of the cards in book `book`.
    fn book_ids(&mut self, book: &str) -> Result<(String, Vec<String>), RemoteError> {
        let account = self.account()?;
        let query = |position: usize| {
            json!({
                "filter": { "inAddressBook": book },
                "position": position,
                "limit": PAGE,
                "calculateTotal": true,
            })
        };
        // A card passed over would be taken for removed.
        self.settled(|session| {
            let mut batch = Batch::new();
            // The state comes first: a card changed while the pages are read
            // shows up in the changes after it.
            let state = batch.call(
                "ContactCard/get",
                &account,
                json!({ "ids": [], "properties": ["id"] }),
            );
            let first = batch.call("ContactCard/query", &account, query(0));
            let reply = session.client.run(&batch)?;
            let state: GetResult<Value> = reply.require(&state)?;
            let mut page: IdList = reply.require(&first)?;
            let query_state = std::mem::take(&mut page.query_state);
            let mut ids = Vec::new();
            loop {
                let listed = page.ids.len();
                let total = page.total;
                ids.append(&mut page.ids);
                let done = listed == 0
                    || total
                        .is_some_and(|total| u64::try_from(ids.len()).is_ok_and(|n| n >= total));
                if done {
                    return Ok(Some((state.state, ids)));
                }
                let mut batch = Batch::new();
                let next = batch.call("ContactCard/query", &account, query(ids.len()));
                page = session.client.run(&batch)?.require(&next)?;
                if page.query_state != query_state {
                    return Ok(None);
                }
            }
        })
    }

    /// Every card of book `book`.
    fn full(&mut self, book: &str) -> Result<BookChanges, RemoteError> {
        self.forget_cards();
        let (state, ids) = self.book_ids(book)?;
        let mut entries = Vec::with_capacity(ids.len());
        for card in self.read_cards(&ids)? {
            if let Some(found) = entry(&card) {
                self.remember(&card);
                entries.push(found);
            }
        }
        Ok(BookChanges::Full {
            state: sync_state(state),
            entries,
        })
    }

    fn delta(&mut self, book: &str, since: &str) -> Result<BookChanges, RemoteError> {
        self.forget_cards();
        let account = self.account()?;
        let max = self.client.chunk().min(CARD_CHUNK);
        let mut state = since.to_owned();
        let mut changed: BTreeMap<String, RemoteEntry> = BTreeMap::new();
        let mut removed: BTreeSet<String> = BTreeSet::new();
        loop {
            let mut batch = Batch::new();
            let changes = batch.call(
                "ContactCard/changes",
                &account,
                json!({ "sinceState": state, "maxChanges": max }),
            );
            let created = batch.call(
                "ContactCard/get",
                &account,
                json!({ "#ids": changes.reference("/created") }),
            );
            let updated = batch.call(
                "ContactCard/get",
                &account,
                json!({ "#ids": changes.reference("/updated") }),
            );
            let reply = self.client.run(&batch)?;
            let diff: ChangesResult = match reply.get(&changes) {
                Ok(diff) => diff,
                Err(error) if error.is("cannotCalculateChanges") => return self.full(book),
                Err(error) => return Err(error.into_remote("ContactCard/changes")),
            };
            for call in [&created, &updated] {
                let got: GetResult<Object> = reply.require(call)?;
                for card in got.list {
                    let Some(found) = entry(&card) else { continue };
                    if in_book(&card, book) {
                        removed.remove(&found.href);
                        self.remember(&card);
                        changed.insert(found.href.clone(), found);
                    } else {
                        // Moved to another book.
                        changed.remove(&found.href);
                        removed.insert(found.href);
                    }
                }
            }
            for id in diff.destroyed {
                changed.remove(&id);
                removed.insert(id);
            }
            state = diff.new_state;
            if !diff.has_more_changes {
                break;
            }
        }
        if state == since && changed.is_empty() && removed.is_empty() {
            return Ok(BookChanges::Unchanged);
        }
        Ok(BookChanges::Delta {
            state: sync_state(state),
            changed: changed.into_values().collect(),
            removed: removed.into_iter().collect(),
        })
    }

    /// Finds the card of `uid` in book `book`, which an earlier upload made
    /// when its answer was lost.
    fn find(&mut self, book: &str, uid: &str) -> Result<Option<String>, RemoteError> {
        let account = self.account()?;
        let mut batch = Batch::new();
        let query = batch.call(
            "ContactCard/query",
            &account,
            json!({ "filter": { "uid": uid, "inAddressBook": book }, "limit": 1 }),
        );
        let found: IdList = self.client.run(&batch)?.require(&query)?;
        Ok(found.ids.into_iter().next())
    }

    /// The `uid`s `card` is to list the members of `wanted` by, by member
    /// key, and whether a member it does not list yet has no card. A member
    /// key is a `uid` normalized, which no filter of the server's finds, so
    /// the account's cards are listed until all are found.
    fn member_uids(
        &mut self,
        card: &Object,
        wanted: &Card,
    ) -> Result<(BTreeMap<String, String>, bool), RemoteError> {
        let find = jscontact::members_to_find(card, wanted);
        if find.is_empty() {
            return Ok((BTreeMap::new(), false));
        }
        let account = self.account()?;
        let limit = self.client.chunk().min(CARD_CHUNK);
        // A card passed over would leave a member that has one without it.
        let found = self.settled(|session| {
            let mut found = BTreeMap::new();
            let mut position = 0;
            let mut query_state = None;
            while found.len() < find.len() {
                let mut batch = Batch::new();
                let query = batch.call(
                    "ContactCard/query",
                    &account,
                    json!({ "position": position, "limit": limit }),
                );
                let get = batch.call(
                    "ContactCard/get",
                    &account,
                    json!({ "#ids": query.reference("/ids"), "properties": ["uid"] }),
                );
                let reply = session.client.run(&batch)?;
                let page: IdList = reply.require(&query)?;
                match &query_state {
                    None => query_state = Some(page.query_state),
                    Some(first) if *first != page.query_state => return Ok(None),
                    Some(_) => {}
                }
                if page.ids.is_empty() {
                    break;
                }
                position += page.ids.len();
                let got: GetResult<Object> = reply.require(&get)?;
                for card in &got.list {
                    // A card without a `uid` goes by its id, as
                    // `jscontact::read` has it.
                    let uid = card.get("uid").or_else(|| card.get("id"));
                    let Some(uid) = uid.and_then(Value::as_str) else {
                        continue;
                    };
                    let key = member_key(uid);
                    if find.contains_key(&key) {
                        found.entry(key).or_insert_with(|| uid.to_owned());
                    }
                }
            }
            Ok(Some(found))
        })?;
        let missing = find
            .iter()
            .any(|(member, listed)| !listed && !found.contains_key(member));
        Ok((found, missing))
    }

    fn create(&mut self, book: &str, wanted: &Card) -> Result<Stored, RemoteError> {
        let account = self.account()?;
        let (uids, missing) = self.member_uids(&Object::new(), wanted)?;
        let mut batch = Batch::new();
        let set = batch.call(
            "ContactCard/set",
            &account,
            json!({ "create": { "new": jscontact::create(wanted, book, &uids) } }),
        );
        let reply = self.client.run(&batch)?;
        let result: SetResult = reply.require(&set)?;
        if let Some(error) = result.not_created.get("new") {
            return Err(error.describe("cannot make the contact"));
        }
        let id = result
            .created_id("new")
            .ok_or_else(|| protocol("the server did not create the contact"))?
            .to_owned();
        let etag = self.load(&id)?.map(|(_, card)| jscontact::etag(&card));
        Ok(saved(Some(id), etag, missing))
    }

    fn update(&mut self, id: &str, wanted: &Card, expected: &str) -> Result<Stored, RemoteError> {
        let account = self.account()?;
        for _ in 0..ATTEMPTS {
            let Some((state, card)) = self.load(id)? else {
                return Ok(Stored::Conflict { href: None });
            };
            if !expected.is_empty() && expected != jscontact::etag(&card) {
                return Ok(Stored::Conflict { href: None });
            }
            let (uids, missing) = self.member_uids(&card, wanted)?;
            let patch = jscontact::patch(&card, wanted, &uids);
            if patch.is_empty() {
                // Nothing to write and a member still without a card: the
                // engine keeps the edit as a copy rather than try for ever.
                if missing {
                    return Err(member_missing());
                }
                return Ok(Stored::Saved {
                    href: None,
                    etag: Some(jscontact::etag(&card)),
                });
            }
            let mut batch = Batch::new();
            let set = batch.call(
                "ContactCard/set",
                &account,
                json!({ "ifInState": state, "update": { id: Value::Object(patch) } }),
            );
            let get = batch.call("ContactCard/get", &account, json!({ "ids": [id] }));
            let reply = self.client.run(&batch)?;
            let result: SetResult = match reply.get(&set) {
                Ok(result) => result,
                Err(error) if error.is("stateMismatch") => continue,
                Err(error) => return Err(error.into_remote("ContactCard/set")),
            };
            if let Some(error) = result.not_updated.get(id) {
                if gone(&error.kind) {
                    return Ok(Stored::Conflict { href: None });
                }
                return Err(error.describe(&format!("cannot change the contact {id}")));
            }
            let etag = reply
                .get::<GetResult<Object>>(&get)
                .ok()
                .and_then(|got| got.list.into_iter().next())
                .map(|card| jscontact::etag(&card));
            return Ok(saved(None, etag, missing));
        }
        Ok(Stored::Conflict { href: None })
    }
}

/// Whether `card` says what `wanted` does but for members of it that it does
/// not list, as an upload leaves a group whose members had no card.
fn lacks_only_members(card: &Object, wanted: &Card) -> bool {
    let Some(listed) = jscontact::read(card, "").members else {
        return false;
    };
    let mut made = wanted.clone();
    let Some(members) = &mut made.members else {
        return false;
    };
    members.retain(|member| listed.contains(member));
    jscontact::patch(card, &made, &BTreeMap::new()).is_empty()
}

/// A group with a member no card of the account stands for.
fn member_missing() -> RemoteError {
    RemoteError::new(
        RemoteErrorKind::InvalidInput,
        "the address book has no card for a member of the group",
    )
}

/// How a write ended: with `missing`, the group went up without a member,
/// which the next sync uploads once it has a card.
fn saved(href: Option<String>, etag: Option<String>, missing: bool) -> Stored {
    if missing {
        Stored::Partial {
            href,
            etag,
            error: member_missing(),
        }
    } else {
        Stored::Saved { href, etag }
    }
}

/// Whether the server's refusal of a write means the card is not the
/// engine's to change (it is gone, or read-only): the server's version then
/// replaces the edit.
fn gone(kind: &str) -> bool {
    matches!(kind, "notFound" | "forbidden")
}

fn sync_state(state: String) -> BookState {
    BookState {
        ctag: None,
        sync_token: Some(state),
    }
}

fn in_book(card: &Object, book: &str) -> bool {
    card.get("addressBookIds")
        .and_then(Value::as_object)
        .and_then(|books| books.get(book))
        .and_then(Value::as_bool)
        == Some(true)
}

fn entry(card: &Object) -> Option<RemoteEntry> {
    Some(RemoteEntry {
        href: card.get("id")?.as_str()?.to_owned(),
        etag: jscontact::etag(card),
    })
}

/// The id of the book a book `href` names.
fn book_id(href: &str) -> Result<&str, RemoteError> {
    href.split('/')
        .next()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| protocol(format!("{href} does not name an address book")))
}

impl AddressBookSession for ContactSession {
    fn address_books(&mut self) -> Result<Vec<RemoteAddressBook>, RemoteError> {
        let Ok(account) = self.account() else {
            return Ok(Vec::new());
        };
        let mut batch = Batch::new();
        let get = batch.call("AddressBook/get", &account, json!({ "ids": null }));
        let reply = self.client.run(&batch)?;
        let got: GetResult<BookDoc> = reply.require(&get)?;
        let (mut books, others): (Vec<_>, Vec<_>) = got
            .list
            .into_iter()
            .filter(|book| book.is_subscribed)
            .partition(|book| book.is_default);
        // The engine puts a new contact in the first book.
        books.extend(others);
        Ok(books
            .into_iter()
            .map(|book| RemoteAddressBook {
                name: if book.name.is_empty() {
                    book.id.clone()
                } else {
                    book.name
                },
                href: format!("{}/", book.id),
            })
            .collect())
    }

    fn changes(&mut self, book: &str, state: &BookState) -> Result<BookChanges, RemoteError> {
        let book = book_id(book)?;
        match &state.sync_token {
            Some(since) => self.delta(book, since),
            None => self.full(book),
        }
    }

    fn fetch(
        &mut self,
        _book: &str,
        hrefs: &[String],
    ) -> Result<fluxmail_engine::Fetched, RemoteError> {
        Ok(self
            .take_cards(hrefs)?
            .into_iter()
            .filter_map(|card| {
                let id = card.get("id")?.as_str()?;
                Some(RemoteCard {
                    href: id.to_owned(),
                    etag: jscontact::etag(&card),
                    vcard: jscontact::to_vcard(&card, id),
                })
            })
            .collect::<Vec<_>>()
            .into())
    }

    fn put(
        &mut self,
        href: &str,
        vcard: &str,
        condition: &Condition,
    ) -> Result<Stored, RemoteError> {
        self.forget_cards();
        let wanted = jscontact::from_vcard(vcard)
            .map_err(|message| RemoteError::new(RemoteErrorKind::InvalidInput, message))?;
        match condition {
            Condition::Match(etag) => self.update(href, &wanted, etag),
            Condition::Create => {
                let book = book_id(href)?;
                let Some(id) = self.find(book, &wanted.uid)? else {
                    return self.create(book, &wanted);
                };
                // An earlier upload whose answer was lost made it. Somebody
                // may have changed it since, so it is only taken as saved
                // when it says what this upload does, and only written to
                // when all it lacks is members that had no card then.
                if let Some((_, card)) = self.load(&id)? {
                    let (uids, missing) = self.member_uids(&card, &wanted)?;
                    let etag = jscontact::etag(&card);
                    if jscontact::patch(&card, &wanted, &uids).is_empty() {
                        return Ok(saved(Some(id), Some(etag), missing));
                    }
                    if lacks_only_members(&card, &wanted) {
                        return Ok(match self.update(&id, &wanted, &etag)? {
                            Stored::Saved { etag, .. } => Stored::Saved {
                                href: Some(id),
                                etag,
                            },
                            Stored::Partial { etag, error, .. } => Stored::Partial {
                                href: Some(id),
                                etag,
                                error,
                            },
                            Stored::Conflict { .. } => Stored::Conflict { href: Some(id) },
                        });
                    }
                }
                Ok(Stored::Conflict { href: Some(id) })
            }
        }
    }

    fn delete(&mut self, href: &str, etag: &str) -> Result<Removed, RemoteError> {
        self.forget_cards();
        let account = self.account()?;
        for _ in 0..ATTEMPTS {
            let Some((state, card)) = self.load(href)? else {
                return Ok(Removed::Missing);
            };
            if !etag.is_empty() && etag != jscontact::etag(&card) {
                return Ok(Removed::Conflict);
            }
            let mut batch = Batch::new();
            let set = batch.call(
                "ContactCard/set",
                &account,
                json!({ "ifInState": state, "destroy": [href] }),
            );
            let reply = self.client.run(&batch)?;
            let result: SetResult = match reply.get(&set) {
                Ok(result) => result,
                Err(error) if error.is("stateMismatch") => continue,
                Err(error) => return Err(error.into_remote("ContactCard/set")),
            };
            return match result.not_destroyed.get(href) {
                None => Ok(Removed::Removed),
                Some(error) if error.kind == "notFound" => Ok(Removed::Missing),
                Some(error) if gone(&error.kind) => Ok(Removed::Conflict),
                Some(error) => Err(error.describe(&format!("cannot delete the contact {href}"))),
            };
        }
        Ok(Removed::Conflict)
    }
}
