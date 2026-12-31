//! What the engine keeps of the address book and needs from an address
//! book server: the host passes an [`AddressBookConnector`] (CardDAV, RFC
//! 6352) or a mail server's own contacts
//! ([`StoreConnector::address_book`](crate::StoreConnector::address_book),
//! JMAP); tests pass a fake one.
//!
//! The engine owns the logic of syncing (what to upload, what to fetch, what
//! to delete, how a conflict ends); a connector only speaks the protocol. A
//! card is named by the URL of its resource (`href`) and versioned by its
//! entity tag (`etag`), both opaque to the engine.

use fluxmail_proto::{Contact, ContactFields, ContactSource, ContactSummary};
use sha2::{Digest, Sha256};

use crate::{Login, RemoteError};

/// The text storage searches a contact by: its name, nickname, addresses,
/// phone numbers, organization, department, title and categories, one per
/// line. A search term finds the contact when it is somewhere in this text.
pub fn contact_search_text(fields: &ContactFields) -> String {
    let mut text = fields.name.to_lowercase();
    for email in &fields.emails {
        text.push('\n');
        text.push_str(&email.address.to_lowercase());
    }
    for phone in &fields.phones {
        text.push('\n');
        text.push_str(&phone.number.to_lowercase());
    }
    for line in [&fields.organization, &fields.nickname, &fields.title]
        .into_iter()
        .chain(&fields.department)
        .chain(&fields.categories)
    {
        text.push('\n');
        text.push_str(&line.to_lowercase());
    }
    text
}

/// The storage projection for a contact list. Search text is only needed
/// when the list is filtered by text.
#[derive(Debug)]
pub struct ContactCandidate {
    pub summary: ContactSummary,
    pub search: String,
}

impl ContactCandidate {
    /// A stable opaque collection identity. A pending upload without a
    /// collection must never be mistaken for a local or same-named book.
    pub fn book_key(source: Option<&ContactSource>, href: Option<&str>) -> Option<String> {
        match (source, href) {
            (None, None) => Some("local".to_owned()),
            (Some(source), Some(href)) if !href.trim().is_empty() => {
                let digest = Sha256::new()
                    .chain_update(source.account.get().to_be_bytes())
                    .chain_update(href.as_bytes())
                    .finalize();
                Some(format!("{digest:x}"))
            }
            _ => None,
        }
    }
}

/// Recovers contact details and group membership from a saved vCard for
/// storage backfills.
pub fn saved_vcard_details(text: &str) -> Option<(ContactFields, Option<Vec<String>>)> {
    let card = crate::vcard::VCard::parse_all(text)
        .ok()?
        .into_iter()
        .next()?;
    let members = card.is_group().then(|| card.members());
    Some((card.fields(), members))
}

/// Where a contact stands against its server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContactState {
    /// As the server has it, or the contact exists on this device only.
    Clean,
    /// Made here in an address book, not uploaded yet.
    Created,
    /// Edited here; the server has the earlier version.
    Modified,
    /// Removed here; the server still has it. Hidden from every read.
    Deleted,
}

/// A contact's resource on its address book server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactLink {
    /// The address book's URL.
    pub book: String,
    /// The card's URL.
    pub href: String,
    /// The entity tag of the version synced last; `None` when the server did
    /// not tell after an upload (the next sync reads the card again).
    pub etag: Option<String>,
}

/// A contact as storage keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredContact {
    /// What clients see. `id` is assigned by storage on insert.
    pub contact: Contact,
    /// The resource it syncs with; `None` for a contact of this device.
    pub link: Option<ContactLink>,
    /// The card as last written or read, to edit without losing the
    /// properties the address book does not model.
    pub vcard: Option<String>,
    /// `Some` for a contact group: the `UID`s of its members, lowercase and
    /// without a `urn:uuid:` prefix, as its card lists them; `None` for a
    /// contact. A group has a card, and no fields but its name.
    pub members: Option<Vec<String>>,
    pub state: ContactState,
}

/// A reviewed change to a local directory. Storage materializes each card
/// inside its transaction so photos and saved vCards need not stay in RAM
/// for the whole batch.
#[derive(Clone)]
pub struct ContactRosterWrite {
    pub(crate) original: Option<ContactSummary>,
    pub(crate) incoming: ContactFields,
    pub(crate) replace_work: bool,
    pub(crate) uid: String,
    pub(crate) at: i64,
}

/// An address book the engine found on an account's server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredAddressBook {
    pub account: fluxmail_proto::AccountId,
    /// The collection's URL, ending in `/`.
    pub href: String,
    pub name: String,
    /// What [`BookState`] says of the last sync.
    pub state: BookState,
}

/// What a connector needs to tell what changed in an address book since the
/// last sync, as it handed it out then.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BookState {
    /// The collection's change tag (`getctag`).
    pub ctag: Option<String>,
    /// The collection's synchronization token (RFC 6578).
    pub sync_token: Option<String>,
}

/// An address book found on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteAddressBook {
    /// The collection's URL, ending in `/`.
    pub href: String,
    pub name: String,
}

/// A card's place and version, without the card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    pub href: String,
    pub etag: String,
}

/// A card as the server holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteCard {
    pub href: String,
    pub etag: String,
    /// The vCard text.
    pub vcard: String,
}

/// What [`AddressBookSession::fetch`] got of the cards asked for. A card in
/// neither list does not exist.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Fetched {
    pub cards: Vec<RemoteCard>,
    /// The `href`s of cards the server has but failed to give. The copy held
    /// here stays as it is, and the next sync asks for them again.
    pub unread: Vec<String>,
}

impl From<Vec<RemoteCard>> for Fetched {
    /// Cards of a server that gives all it has.
    fn from(cards: Vec<RemoteCard>) -> Self {
        Self {
            cards,
            unread: Vec::new(),
        }
    }
}

/// What changed in an address book since a [`BookState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BookChanges {
    /// Nothing.
    Unchanged,
    /// The cards that were added or changed and the ones that went away,
    /// since the state the connector was given. The state to keep for the
    /// next time comes with it.
    Delta {
        state: BookState,
        changed: Vec<RemoteEntry>,
        removed: Vec<String>,
    },
    /// Every card there is: a first sync, a token the server no longer
    /// knows, or a server that cannot tell what changed. A card the engine
    /// holds that is not listed was removed on the server.
    Full {
        state: BookState,
        entries: Vec<RemoteEntry>,
    },
}

/// What an upload needs the server to find true.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    /// No card is there yet (`If-None-Match: *`).
    Create,
    /// The card is still the version with this entity tag (`If-Match`).
    Match(String),
}

/// How an upload ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stored {
    /// The server keeps the card. `href` is where, when the server chose
    /// the place itself (an upload that created a card gets its id from
    /// the server): the engine keeps it instead of the one it asked for.
    /// `etag` is the card's new version, when the server said.
    Saved {
        href: Option<String>,
        etag: Option<String>,
    },
    /// The server keeps the card, but `error` stopped a later step of the
    /// same upload (its picture, a group's members). `href` and `etag` are
    /// as for `Saved`. The engine keeps them, so the card is not made
    /// twice, and uploads the rest at the next sync. An upload that wrote
    /// nothing is an error instead: the engine would repeat it forever.
    Partial {
        href: Option<String>,
        etag: Option<String>,
        error: RemoteError,
    },
    /// The condition did not hold: somebody else changed (or made) the card.
    /// `href` is where that card is, when it is not where the upload asked.
    Conflict { href: Option<String> },
}

/// How a removal ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removed {
    Removed,
    /// There was no such card any more.
    Missing,
    /// The card is not the version the condition named.
    Conflict,
}

/// A signed-in connection to an account's address book server. Every call
/// blocks on the network.
pub trait AddressBookSession: Send {
    /// The address books the account has, found from the URL the session
    /// was opened with.
    fn address_books(&mut self) -> Result<Vec<RemoteAddressBook>, RemoteError>;

    /// What changed in the address book at `book` since `state`.
    fn changes(&mut self, book: &str, state: &BookState) -> Result<BookChanges, RemoteError>;

    /// The cards at `hrefs`. A failure about one card alone goes in
    /// [`Fetched::unread`]; an `Err` is one of the connection or the login.
    fn fetch(&mut self, book: &str, hrefs: &[String]) -> Result<Fetched, RemoteError>;

    /// The `UID` of the card at `href` on a server that names cards itself
    /// and keeps no other `UID` (Google, Microsoft Graph); `None` when the
    /// card keeps the one it was uploaded with. Answers without the network.
    fn uid_of(&self, _href: &str) -> Option<String> {
        None
    }

    /// Writes `vcard` at `href` if `condition` holds.
    fn put(
        &mut self,
        href: &str,
        vcard: &str,
        condition: &Condition,
    ) -> Result<Stored, RemoteError>;

    /// Removes the card at `href` if it is still the version with `etag`.
    fn delete(&mut self, href: &str, etag: &str) -> Result<Removed, RemoteError>;
}

/// Opens sessions with address book servers (CardDAV, RFC 6352).
pub trait AddressBookConnector: Send + Sync {
    /// Signs in at `url` (an `https` URL the settings gave) with `login`.
    /// The connector refuses to send a credential over an unencrypted
    /// connection.
    fn connect(
        &self,
        url: &str,
        login: &Login<'_>,
    ) -> Result<Box<dyn AddressBookSession>, RemoteError>;
}
