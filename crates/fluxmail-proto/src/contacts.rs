//! The address book: contacts kept here, contacts collected from mail,
//! and contacts synced with a CardDAV server (RFC 6352).

use serde::{Deserialize, Serialize};

use crate::{AccountId, Bytes};

id!(
    /// A contact in the address book.
    ContactId
);

/// One email address of a contact.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContactEmail {
    /// The address as written.
    pub address: String,
    /// What the address is for, lowercase (`work`, `home`, `other`, ...): the
    /// `TYPE` of a vCard `EMAIL`. `None` when the card says nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// One phone number of a contact.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContactPhone {
    /// The number as written.
    pub number: String,
    /// What the number is for, lowercase (`cell`, `work`, `home`, ...): the
    /// `TYPE` of a vCard `TEL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// One postal address of a contact: the seven parts of a vCard `ADR`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContactAddress {
    /// What the address is for, lowercase (`home`, `work`, ...): the `TYPE`
    /// of a vCard `ADR`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub po_box: String,
    /// The apartment, suite or floor.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub extended: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub street: String,
    /// The city.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub locality: String,
    /// The state or province.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub region: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub postal_code: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub country: String,
}

impl ContactAddress {
    /// Whether every part is empty.
    pub fn is_empty(&self) -> bool {
        [
            &self.po_box,
            &self.extended,
            &self.street,
            &self.locality,
            &self.region,
            &self.postal_code,
            &self.country,
        ]
        .into_iter()
        .all(|part| part.is_empty())
    }
}

/// One web address of a contact.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContactUrl {
    pub url: String,
    /// What the page is for, lowercase (`home`, `work`, ...): the `TYPE` of
    /// a vCard `URL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// A calendar date that may lack its year: a birthday or an anniversary
/// (`BDAY`, `ANNIVERSARY`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContactDate {
    /// `None` when the person does not know or does not give the year.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    /// 1 to 12.
    pub month: u8,
    /// 1 to 31.
    pub day: u8,
}

impl ContactDate {
    /// Whether the month is 1 to 12 and the day is one that month has (29
    /// for February, whatever the year).
    pub fn is_valid(&self) -> bool {
        let longest = match self.month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 => 29,
            _ => return false,
        };
        (1..=longest).contains(&self.day)
    }
}

/// The picture a card carries inside it (vCard `PHOTO` as base64 or a
/// `data:` URI). A photo the card only links to is kept on the card but not
/// shown here: the engine downloads nothing.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContactPhoto {
    /// The media type (`image/jpeg`, `image/png`, ...), lowercase.
    pub media_type: String,
    pub data: Bytes,
}

/// What a person edits about a contact.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContactFields {
    /// The name to show (`FN`). May be empty for a contact that is only an
    /// address. An edit that changes only this, leaving `given_name` and
    /// `family_name` as they were, gives the contact the given and family
    /// name of the new name.
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub emails: Vec<ContactEmail>,
    #[serde(default)]
    pub phones: Vec<ContactPhone>,
    #[serde(default)]
    pub organization: String,
    /// The first organizational unit of `ORG`. Missing on older cards and
    /// clients, which must not clear a department they never received.
    /// An explicit empty value removes it on the next update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub department: Option<String>,
    #[serde(default)]
    pub notes: String,
    /// The given name (the second part of `N`); empty when the card has
    /// none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub given_name: String,
    /// The family name (the first part of `N`); empty when the card has
    /// none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub family_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub nickname: String,
    /// The job title (`TITLE`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<ContactAddress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub birthday: Option<ContactDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anniversary: Option<ContactDate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub urls: Vec<ContactUrl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub photo: Option<ContactPhoto>,
    /// The tags of `CATEGORIES`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
}

/// A named set of contacts: a vCard with `KIND:group` (RFC 6350) or Apple's
/// `X-ADDRESSBOOKSERVER-KIND:group`. On a CardDAV server it is a card of its
/// own. Its id comes from the same sequence as contact ids.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContactGroup {
    pub id: ContactId,
    /// The vCard `UID`.
    pub uid: String,
    pub name: String,
    /// The contacts in the group, in the order of their ids. A member the
    /// card names that is not in this address book is left out.
    pub members: Vec<ContactId>,
    /// The CardDAV address book the group is synced with; `None` for a
    /// group of this device.
    pub source: Option<ContactSource>,
    /// The physical book of a synced group. Missing for older servers and
    /// uploads whose destination is not yet known.
    #[serde(default)]
    pub book: Option<String>,
}

/// One saved team compared with one local group. Only contacts in the
/// chosen physical book can be selected, once each regardless of how many
/// addresses they have. The comparison itself never changes membership.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactGroupReview {
    pub name: String,
    /// Matching people who have not joined this group.
    pub additions: Vec<ContactSummary>,
    /// Same-book members outside the filter. These are retained unless
    /// the user specifically asks to take them out of this group.
    pub outside: Vec<ContactSummary>,
    /// Matching people already in the group.
    pub included: Vec<ContactSummary>,
    /// Resolved members of other books and pending uploads. Always kept.
    pub other_books: u32,
    /// Existing member keys without a unique contact. Always kept.
    pub unresolved: u32,
    /// Matching contacts whose UID cannot identify them in a local group.
    pub ambiguous: u32,
    /// Binds the group, original member keys, filter and reviewed people.
    pub version: Bytes,
}

impl std::fmt::Debug for ContactGroupReview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContactGroupReview").finish_non_exhaustive()
    }
}

impl ContactGroupReview {
    /// An empty or disappeared department cannot authorize any removals.
    pub fn has_team(&self) -> bool {
        !self.additions.is_empty() || !self.included.is_empty()
    }
}

/// Where a synced contact lives.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContactSource {
    /// The account whose CardDAV server holds it.
    pub account: AccountId,
    /// The name of the address book on that server.
    pub addressbook: String,
}

/// A contact as the engine keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Contact {
    pub id: ContactId,
    pub fields: ContactFields,
    /// The vCard `UID`, stable across devices and servers.
    pub uid: String,
    /// The engine made this contact from a message the person sent, received
    /// or answered, and the person has not saved it. Editing a collected
    /// contact saves it.
    pub collected: bool,
    /// How many messages exchanged with this contact were recorded.
    pub uses: u32,
    /// When a message exchanged with this contact was last recorded, in Unix
    /// seconds.
    pub last_used: Option<i64>,
    /// The CardDAV address book the contact is synced with; `None` for a
    /// contact that exists on this device only.
    pub source: Option<ContactSource>,
}

/// Saved contacts sharing one organization and department in one physical
/// address book. Empty labels mean the corresponding field is blank.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactTeam {
    /// Opaque collection identity. Distinct books can share a display name.
    pub book: String,
    pub source: Option<ContactSource>,
    pub organization: String,
    pub department: String,
    pub count: u32,
    /// A contact name to help distinguish books with the same label.
    pub example: String,
}

/// Which part of the address book to browse.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ContactScope {
    /// Every contact the person saved, on this device or an account.
    #[default]
    Saved,
    /// Saved and collected contacts together.
    All,
    /// Only contacts collected from mail.
    Collected,
    /// Saved contacts kept only on this device.
    Local,
    Account(AccountId),
    /// Restrict to a physical book from `ContactTeams`. Match exact labels
    /// (including blanks) when supplied, and words within the job title.
    Team {
        book: String,
        organization: Option<String>,
        department: Option<String>,
        title: String,
    },
    Group(ContactId),
    /// Contacts the person exchanges mail with.
    Frequent,
    /// Saved contacts sharing an entire email address with another saved
    /// card in the same address book. Includes secondary addresses.
    Duplicates,
    /// The cards sharing this address in the current book of `contact`.
    /// Empty if that card no longer has it or there is no duplicate.
    SharedAddress {
        contact: ContactId,
        address: String,
    },
    /// Contacts with these ids, in the requested sort order.
    Ids(Vec<ContactId>),
}

/// The order of a contact list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactSort {
    #[default]
    Name,
    /// Most recently written to first.
    Recent,
    /// Most often written to first.
    Frequency,
    /// Saved contacts first, then best match and recent use.
    Relevance,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContactPageRequest {
    pub search: String,
    pub scope: ContactScope,
    pub sort: ContactSort,
    /// The number of matching contacts to skip in the requested order.
    pub offset: u32,
    /// The number of rows to return. Zero asks for the engine's maximum.
    pub limit: u32,
}

/// A row of the address book. Ask for `Query::Contact` for the full card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactSummary {
    pub id: ContactId,
    pub uid: String,
    pub name: String,
    pub organization: String,
    #[serde(default)]
    pub department: String,
    #[serde(default)]
    pub title: String,
    /// Matches `ContactTeam::book`. None until a remote book is established.
    #[serde(default)]
    pub book: Option<String>,
    pub emails: Vec<ContactEmail>,
    pub collected: bool,
    pub uses: u32,
    pub last_used: Option<i64>,
    pub source: Option<ContactSource>,
}

impl ContactSummary {
    /// Compare the card and its destination as reviewed in a contact list.
    /// Exchanged mail can change usage counters without changing the person.
    pub fn same_recipient(&self, other: &Self) -> bool {
        self.id == other.id
            && self.uid == other.uid
            && self.source == other.source
            && self.book == other.book
            && self.collected == other.collected
            && self.name == other.name
            && self.organization == other.organization
            && self.department == other.department
            && self.title == other.title
            && self.emails == other.emails
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactPage {
    pub items: Vec<ContactSummary>,
    /// All matches within the scope and search, before paging.
    pub total: u32,
    /// The uppercase letter each of `items` is filed under, `#` for a name
    /// that starts with none; a Han character files under its pinyin. Only
    /// [`ContactSort::Name`] has them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub initials: Vec<char>,
    /// For duplicate views only, the shared addresses of each item in
    /// order. Matched before text filtering and pagination.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub duplicate_addresses: Vec<Vec<String>>,
}

/// One physical team or local group, as seen from the selected sender.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactMergeSource {
    pub account: AccountId,
    pub identity: crate::IdentityId,
    pub sender: String,
    pub scope: ContactScope,
}

/// An in-memory mailing list. Only this sender's book and local contacts
/// are eligible. The version also covers the original group's member keys.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactMergeReview {
    pub group_name: Option<String>,
    pub people: Vec<ContactSummary>,
    /// Group members of another account or a book not yet established.
    pub excluded: u32,
    /// Member keys that no longer resolve to exactly one saved contact.
    pub unresolved: u32,
    pub version: Bytes,
}

impl ContactMergeReview {
    pub const MAX_ROWS: usize = 1_000;
}

/// Only these fields may be used in a template filled from the directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactMergeField {
    Name,
    Email,
    Organization,
    Department,
    Title,
}

impl ContactMergeField {
    /// For a contact with multiple addresses, only the one chosen to
    /// receive this message may appear in the message.
    pub fn value<'a>(self, person: &'a ContactSummary, address: &'a str) -> &'a str {
        match self {
            Self::Name => &person.name,
            Self::Email => address,
            Self::Organization => &person.organization,
            Self::Department => &person.department,
            Self::Title => &person.title,
        }
        .trim()
    }
}

/// The review behind a single attempt. IDs are in request order, including
/// on a retry of just the rows which did not enter the outbox.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactMergeSelection {
    pub scope: ContactScope,
    pub expected: Bytes,
    pub ids: Vec<ContactId>,
    pub columns: std::collections::BTreeMap<String, ContactMergeField>,
    /// The reviewed template text. Attachments travel in MergeRequest.
    pub subject: String,
    pub text: Option<String>,
    pub html: Option<String>,
}

/// What an import of vCard text did, contacts and groups together. A card
/// this device holds unchanged counts as neither.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactImport {
    pub added: u32,
    pub updated: u32,
}

/// A local vCard import before anything has been written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactImportReview {
    /// Changes if matching local entries are replaced.
    pub changes: ContactImport,
    /// Up to three local entries that would be replaced, in file order.
    pub examples: Vec<String>,
    /// Opaque version of the file and its matching local entries.
    pub version: Bytes,
}

/// A mapped spreadsheet row. Only these five columns leave the importer.
#[derive(Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactRosterRow {
    pub name: String,
    pub address: String,
    pub organization: String,
    pub department: String,
    pub title: String,
}

impl std::fmt::Debug for ContactRosterRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContactRosterRow").finish_non_exhaustive()
    }
}

impl ContactRosterRow {
    /// The same bounds as one mail merge.
    pub const MAX_ROWS: usize = 1_000;
    pub const MAX_BYTES: usize = 10 * 1024 * 1024;
}

/// What one row can do in the local address book.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactRosterAction {
    Add,
    /// A saved local contact can receive missing work details.
    Fill,
    /// A single matching entry from mail history can become a saved contact.
    SaveHistory,
    Unchanged,
    Invalid,
    /// Repeated address or two rows targeting different aliases of one card.
    Repeated,
    /// More than one existing card holds the address.
    Ambiguous,
    /// The existing card belongs to a service or is waiting for upload.
    Remote,
    /// Existing nonempty information conflicts with the roster.
    Mismatch,
    Forgotten,
}

/// Existing work details for one explicitly selectable change. Group names
/// are informational: editing the card never changes any membership.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Debug)]
pub struct ContactWorkChange {
    pub current: ContactRosterRow,
    #[debug(skip)]
    pub groups: Vec<String>,
}

/// A local roster review. Outcomes are in input order. The opaque version
/// covers the mapped rows and the local matches they could change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactRosterReview {
    pub outcomes: Vec<ContactRosterAction>,
    /// Only unambiguous local cards with matching names qualify. Indexed by
    /// zero-based input position, independent of the displayed row ordering.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub work_changes: std::collections::BTreeMap<usize, ContactWorkChange>,
    pub version: Bytes,
}

/// The CardDAV server of an account (RFC 6352). Its address books sync with
/// the account's own sync rounds and on request.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CardDavSettings {
    /// An `https` URL discovery starts from: a server's address
    /// (`https://dav.example.com`), the path of its CardDAV service, or one
    /// address book. The engine also tries `/.well-known/carddav` (RFC 6764)
    /// on the same host.
    pub url: String,
    /// The login name; `None` is the account's own login name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}
