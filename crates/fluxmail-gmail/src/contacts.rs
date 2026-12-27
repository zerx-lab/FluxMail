//! Google contacts (the People API) as the engine's address book session.
//!
//! The engine's address book speaks in cards named by `href` and versioned
//! by entity tag, as CardDAV does; the People API names a contact by its
//! `resourceName` and versions it by `etag`. The session bridges the two:
//!
//! - **One book**, `Contacts`: the signed-in person's contacts
//!   (`people/me/connections`, the contact source alone) and their user
//!   labels, `contactGroups`, as group cards. Google's own labels
//!   (`myContacts`, `starred`, ...) are not listed.
//! - **Cards**: a card's `href` is the `resourceName` (`people/c123`,
//!   `contactGroups/6a2b`) and so is its `UID`, which is how a group card
//!   names its members. The engine reads and writes vCard text; the session
//!   converts (see [`person`]) and on a write sends only the properties
//!   that changed, merged into what the server has, so everything else on
//!   the server's person stays.
//! - **Changes**: the book's state keeps the `nextSyncToken` of
//!   `people.connections.list` and the names of the groups seen then. A
//!   token Google no longer takes (HTTP 410, or `EXPIRED_SYNC_TOKEN`, after
//!   about a week) lists the book again, whole. Groups carry no token of
//!   their own: they are listed on every round with their members (a
//!   group's tag counts them), which is also how a removed group is found.
//! - **Writes**: `createContact`, `updateContact` (with the `etag` read
//!   just before, so a contact somebody else changed meanwhile is a
//!   conflict, Google's `FAILED_PRECONDITION`), `deleteContact`; a picture
//!   goes through `updateContactPhoto`. A group's members change through
//!   `members:modify`. When only the later request fails, what the first
//!   one wrote is reported as a partial save.
//! - **Permission**: a Google grant made before FluxMail asked for contacts
//!   has no `contacts` scope. Google refuses it (403
//!   `ACCESS_TOKEN_SCOPE_INSUFFICIENT`); the session reports that as
//!   unsupported and says to sign in again. The mail is not touched.

mod person;

use std::collections::HashMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::vcard::{VCard, member_key};
use fluxmail_engine::{
    AddressBookSession, BookChanges, BookState, Condition, RemoteAddressBook, RemoteCard,
    RemoteEntry, RemoteError, RemoteErrorKind, Removed, Stored,
};
use fluxmail_proto::{Bytes, ContactFields, ContactPhoto};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ureq::http::Method;

use crate::http::{Answer, Http, protocol, segment, unsupported};
use person::{PERSON_FIELDS, fields_of, photo_url};

/// Where Google's contacts live.
pub(crate) const PEOPLE_API: &str = "https://people.googleapis.com/v1";

/// The only address book: its `href` and the name the engine shows.
const BOOK: &str = "contacts/";
const BOOK_NAME: &str = "Contacts";

/// How many contacts or groups one page lists (Google's limit is 1000).
const PAGE: usize = 1000;
/// How many resources one `batchGet` takes.
const BATCH: usize = 200;
/// How many members one `members:modify` adds or removes.
const MODIFY: usize = 1000;
/// How many members of a group are read.
const MAX_MEMBERS: usize = 20_000;
/// The largest picture a contact keeps, in bytes.
const MAX_PHOTO: u64 = 5 * 1024 * 1024;
/// How many bytes of contacts read while listing changes are kept for the
/// engine's `fetch` that follows.
const CACHE_BYTES: usize = 8 * 1024 * 1024;

const SOURCE: &str = "sources=READ_SOURCE_TYPE_CONTACT";
const GROUP_FIELDS: &str = "groupFields=name,groupType,memberCount,metadata";

/// One page of `people.connections.list`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Connections {
    #[serde(default)]
    connections: Vec<Value>,
    next_page_token: Option<String>,
    next_sync_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupList {
    #[serde(default)]
    contact_groups: Vec<Group>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct GroupBatch {
    #[serde(default)]
    responses: Vec<GroupAnswer>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupAnswer {
    contact_group: Option<Group>,
}

#[derive(Deserialize)]
struct PersonBatch {
    #[serde(default)]
    responses: Vec<PersonAnswer>,
}

#[derive(Deserialize)]
struct PersonAnswer {
    person: Option<Value>,
}

/// A `ContactGroup`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Group {
    resource_name: String,
    #[serde(default)]
    etag: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    group_type: String,
    #[serde(default)]
    member_resource_names: Vec<String>,
    #[serde(default)]
    metadata: Option<GroupMetadata>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupMetadata {
    update_time: Option<String>,
}

impl Group {
    fn is_user_group(&self) -> bool {
        self.group_type == "USER_CONTACT_GROUP"
    }

    fn updated(&self) -> i64 {
        self.metadata
            .as_ref()
            .and_then(|metadata| metadata.update_time.as_deref())
            .and_then(person::seconds)
            .unwrap_or_default()
    }

    /// The tag the engine keeps for the group card: Google's own, and what
    /// the members are, since the group's tag may not move when one joins.
    fn tag(&self) -> String {
        let mut members: Vec<&str> = self
            .member_resource_names
            .iter()
            .map(String::as_str)
            .collect();
        members.sort_unstable();
        // FNV-1a.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for name in members {
            for byte in name.bytes().chain([0]) {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
        }
        format!("{}.{hash:016x}", self.etag)
    }
}

/// What the book's state keeps between rounds.
#[derive(Serialize, Deserialize)]
struct Token {
    /// `nextSyncToken` of the contact listing.
    people: String,
    /// The groups seen.
    groups: Vec<String>,
}

/// A contact or group read while listing changes.
enum Held {
    Person(Value),
    Group(Group),
}

/// A signed-in People API connection as an address book session.
pub(crate) struct ContactSession {
    http: Http,
    /// What was read while listing changes, by `href`, for the `fetch` that
    /// follows.
    held: HashMap<String, Held>,
    cached: usize,
}

/// The error a refused request means. A grant without the `contacts` scope
/// is refused with 403, which is no reason to try again.
fn refused(answer: &Answer) -> RemoteError {
    let reason = answer.reason();
    if answer.status == 403
        && reason.as_deref().is_some_and(|reason| {
            matches!(
                reason,
                "ACCESS_TOKEN_SCOPE_INSUFFICIENT" | "insufficientPermissions"
            )
        })
    {
        return unsupported(
            "Google refused the contacts: the account was signed in before FluxMail asked for \
             them; sign in to the account again to allow it",
        );
    }
    if answer.status == 403
        && reason
            .as_deref()
            .is_some_and(|reason| matches!(reason, "SERVICE_DISABLED" | "accessNotConfigured"))
    {
        return unsupported(service_disabled(answer));
    }
    answer.error()
}

/// What to do about a People API the sign-in's Google Cloud project has not
/// turned on: Google names the page that turns it on.
fn service_disabled(answer: &Answer) -> String {
    let project = answer
        .metadata("consumer")
        .map_or_else(String::new, |consumer| format!(" ({consumer})"));
    let page = answer
        .metadata("activationUrl")
        .map_or_else(String::new, |url| format!(" at {url}"));
    format!(
        "the People API is turned off for the Google Cloud project{project} FluxMail signs in \
         through; turn it on{page}, wait a few minutes and sync again"
    )
}

/// `answer` when it succeeded, else the error it means.
fn checked(answer: Answer) -> Result<Answer, RemoteError> {
    if answer.is_success() {
        Ok(answer)
    } else {
        Err(refused(&answer))
    }
}

/// Whether Google says the sync token is no longer good.
fn expired(answer: &Answer) -> bool {
    answer.status == 410 || answer.reason().as_deref() == Some("EXPIRED_SYNC_TOKEN")
}

/// Whether the person or group changed since the tag the write named.
fn conflicting(answer: &Answer) -> bool {
    matches!(answer.status, 409 | 412)
        || (answer.status == 400
            && (answer.status_name().as_deref() == Some("FAILED_PRECONDITION")
                || answer
                    .reason()
                    .is_some_and(|reason| reason.eq_ignore_ascii_case("failedPrecondition"))))
}

fn resource_name(person: &Value) -> Option<&str> {
    person.get("resourceName").and_then(Value::as_str)
}

fn etag_of(person: &Value) -> Option<String> {
    person
        .get("etag")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn is_deleted(person: &Value) -> bool {
    person.pointer("/metadata/deleted").and_then(Value::as_bool) == Some(true)
}

/// The path of the resource `name` has under `prefix` (`people/`).
fn path_of(name: &str, prefix: &str) -> Result<String, RemoteError> {
    match name.strip_prefix(prefix) {
        Some(id) if !id.is_empty() => Ok(format!("{prefix}{}", segment(id))),
        _ => Err(protocol(format!("{name} is not a {prefix}… resource"))),
    }
}

impl ContactSession {
    pub(crate) fn new(http: Http) -> Self {
        Self {
            http,
            held: HashMap::new(),
            cached: 0,
        }
    }

    fn forget(&mut self) {
        self.held.clear();
        self.cached = 0;
    }

    fn remember(&mut self, name: &str, person: Value) {
        let size = serde_json::to_vec(&person).map_or(usize::MAX, |bytes| bytes.len());
        if self.cached.saturating_add(size) <= CACHE_BYTES {
            self.cached += size;
            self.held.insert(name.to_owned(), Held::Person(person));
        }
    }

    fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<T, RemoteError> {
        checked(self.http.exchange(method, path, body)?)?.json()
    }

    // ---------------------------------------------------------------- reading

    /// The contacts, all or since `since`; `None` when Google no longer
    /// knows that token. With the sync token that ends the listing.
    fn list_people(
        &self,
        since: Option<&str>,
    ) -> Result<Option<(Vec<Value>, String)>, RemoteError> {
        let mut people = Vec::new();
        let mut page: Option<String> = None;
        loop {
            let mut path = format!(
                "/people/me/connections?personFields={PERSON_FIELDS}&{SOURCE}&pageSize={PAGE}\
                 &requestSyncToken=true"
            );
            if let Some(token) = since {
                path.push_str(&format!("&syncToken={}", segment(token)));
            }
            if let Some(token) = &page {
                path.push_str(&format!("&pageToken={}", segment(token)));
            }
            let answer = self.http.exchange(Method::GET, &path, None)?;
            if since.is_some() && expired(&answer) {
                return Ok(None);
            }
            let listing: Connections = checked(answer)?.json()?;
            people.extend(listing.connections);
            match listing.next_page_token.filter(|token| !token.is_empty()) {
                Some(next) => page = Some(next),
                None => {
                    let token = listing
                        .next_sync_token
                        .ok_or_else(|| protocol("Google gave no sync token for the contacts"))?;
                    return Ok(Some((people, token)));
                }
            }
        }
    }

    /// The user's own groups, with their members.
    fn list_groups(&self) -> Result<Vec<Group>, RemoteError> {
        let mut names = Vec::new();
        let mut page: Option<String> = None;
        loop {
            let mut path = format!("/contactGroups?pageSize={PAGE}&{GROUP_FIELDS}");
            if let Some(token) = &page {
                path.push_str(&format!("&pageToken={}", segment(token)));
            }
            let list: GroupList = self.call(Method::GET, &path, None)?;
            names.extend(
                list.contact_groups
                    .into_iter()
                    .filter(Group::is_user_group)
                    .map(|group| group.resource_name),
            );
            match list.next_page_token.filter(|token| !token.is_empty()) {
                Some(next) => page = Some(next),
                None => break,
            }
        }
        self.groups(&names)
    }

    /// The groups `names`, with their members; one that is gone is left out.
    fn groups(&self, names: &[String]) -> Result<Vec<Group>, RemoteError> {
        let mut groups = Vec::with_capacity(names.len());
        for chunk in names.chunks(BATCH) {
            let mut path =
                format!("/contactGroups:batchGet?maxMembers={MAX_MEMBERS}&{GROUP_FIELDS}");
            for name in chunk {
                path.push_str(&format!(
                    "&resourceNames={}",
                    path_of(name, "contactGroups/")?
                ));
            }
            let batch: GroupBatch = self.call(Method::GET, &path, None)?;
            groups.extend(
                batch
                    .responses
                    .into_iter()
                    .filter_map(|answer| answer.contact_group),
            );
        }
        Ok(groups)
    }

    fn group(&self, name: &str) -> Result<Option<Group>, RemoteError> {
        let path = format!(
            "/{}?maxMembers={MAX_MEMBERS}&{GROUP_FIELDS}",
            path_of(name, "contactGroups/")?
        );
        let answer = self.http.exchange(Method::GET, &path, None)?;
        if answer.status == 404 {
            return Ok(None);
        }
        checked(answer)?.json().map(Some)
    }

    fn person(&self, name: &str) -> Result<Option<Value>, RemoteError> {
        let path = format!(
            "/{}?personFields={PERSON_FIELDS}&{SOURCE}",
            path_of(name, "people/")?
        );
        let answer = self.http.exchange(Method::GET, &path, None)?;
        if answer.status == 404 {
            return Ok(None);
        }
        let person: Value = checked(answer)?.json()?;
        Ok((!is_deleted(&person)).then_some(person))
    }

    /// The contacts `names`; one that is gone is left out.
    fn people(&self, names: &[String]) -> Result<Vec<Value>, RemoteError> {
        let mut people = Vec::with_capacity(names.len());
        for chunk in names.chunks(BATCH) {
            let mut path = format!("/people:batchGet?personFields={PERSON_FIELDS}&{SOURCE}");
            for name in chunk {
                path.push_str(&format!("&resourceNames={}", path_of(name, "people/")?));
            }
            let batch: PersonBatch = self.call(Method::GET, &path, None)?;
            people.extend(
                batch
                    .responses
                    .into_iter()
                    .filter_map(|answer| answer.person)
                    .filter(|person| !is_deleted(person)),
            );
        }
        Ok(people)
    }

    /// The picture a contact has, or `None`.
    fn photo(&self, person: &Value) -> Result<Option<ContactPhoto>, RemoteError> {
        let Some(url) = photo_url(person) else {
            return Ok(None);
        };
        Ok(self
            .http
            .picture(url, MAX_PHOTO)?
            .map(|(media_type, data)| ContactPhoto {
                media_type,
                data: Bytes(data),
            }))
    }

    /// The card of what was read.
    fn card(&self, held: &Held) -> Result<Option<RemoteCard>, RemoteError> {
        Ok(match held {
            Held::Person(person) => {
                let (Some(name), Some(etag)) = (resource_name(person), etag_of(person)) else {
                    return Ok(None);
                };
                let fields = fields_of(person, self.photo(person)?);
                Some(RemoteCard {
                    href: name.to_owned(),
                    etag,
                    vcard: VCard::new(name, &fields, person::updated(person)).serialize(),
                })
            }
            Held::Group(group) => {
                let members: Vec<String> = group
                    .member_resource_names
                    .iter()
                    .map(|name| member_key(name))
                    .collect();
                Some(RemoteCard {
                    href: group.resource_name.clone(),
                    etag: group.tag(),
                    vcard: VCard::new_group(
                        &group.resource_name,
                        &group.name,
                        &members,
                        group.updated(),
                    )
                    .serialize(),
                })
            }
        })
    }

    // ---------------------------------------------------------------- writing

    /// Makes the picture of `resource` the one `wanted` is, when it is not
    /// that already (`url`: the one it has). Returns the contact's new tag
    /// when the picture was written.
    fn write_photo(
        &self,
        resource: &str,
        url: Option<&str>,
        wanted: Option<&ContactPhoto>,
    ) -> Result<Option<String>, RemoteError> {
        let held = match url {
            Some(url) => self.http.picture(url, MAX_PHOTO)?,
            None => None,
        };
        if held.as_ref().map(|(_, data)| data.as_slice()) == wanted.map(|photo| &photo.data[..]) {
            return Ok(None);
        }
        let path = path_of(resource, "people/")?;
        let answer: Value = match wanted {
            Some(photo) => self.call(
                Method::PATCH,
                &format!("/{path}:updateContactPhoto"),
                Some(&json!({
                    "photoBytes": STANDARD.encode(&photo.data[..]),
                    "personFields": PERSON_FIELDS,
                })),
            )?,
            None => self.call(
                Method::DELETE,
                &format!("/{path}:deleteContactPhoto?personFields={PERSON_FIELDS}"),
                None,
            )?,
        };
        Ok(answer.get("person").and_then(etag_of))
    }

    fn put_person(
        &self,
        href: &str,
        wanted: &ContactFields,
        condition: &Condition,
    ) -> Result<Stored, RemoteError> {
        match condition {
            Condition::Create => {
                let patch = person::patch(&json!({}), wanted);
                let created: Value = self.call(
                    Method::POST,
                    &format!("/people:createContact?personFields={PERSON_FIELDS}"),
                    Some(&Value::Object(patch.body)),
                )?;
                let name = resource_name(&created)
                    .ok_or_else(|| protocol("Google created a contact without a name"))?;
                let href = Some(name.to_owned());
                let etag = etag_of(&created);
                // The contact exists from here on. An error alone would hide
                // its name from the engine, which would then create it again.
                Ok(match self.write_photo(name, None, wanted.photo.as_ref()) {
                    Ok(photo) => Stored::Saved {
                        href,
                        etag: photo.or(etag),
                    },
                    Err(error) => Stored::Partial { href, etag, error },
                })
            }
            Condition::Match(expected) => {
                let Some(current) = self.person(href)? else {
                    return Ok(Stored::Conflict { href: None });
                };
                if etag_of(&current).as_deref() != Some(expected.as_str()) {
                    return Ok(Stored::Conflict { href: None });
                }
                let mut etag = etag_of(&current);
                let patch = person::patch(&current, wanted);
                if !patch.mask.is_empty() {
                    let mut body = patch.body;
                    body.insert("etag".to_owned(), expected.clone().into());
                    // Google asks for the contact source the etag belongs to.
                    let sources: Vec<&Value> = current
                        .pointer("/metadata/sources")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter(|source| {
                            source.get("type").and_then(Value::as_str) == Some("CONTACT")
                        })
                        .collect();
                    body.insert("metadata".to_owned(), json!({ "sources": sources }));
                    let path = format!(
                        "/{}:updateContact?updatePersonFields={}&personFields={PERSON_FIELDS}\
                         &{SOURCE}",
                        path_of(href, "people/")?,
                        patch.mask.join(",")
                    );
                    let answer =
                        self.http
                            .exchange(Method::PATCH, &path, Some(&Value::Object(body)))?;
                    if conflicting(&answer) {
                        return Ok(Stored::Conflict { href: None });
                    }
                    let written: Value = checked(answer)?.json()?;
                    etag = etag_of(&written).or(etag);
                }
                match self.write_photo(href, photo_url(&current), wanted.photo.as_ref()) {
                    Ok(photo) => Ok(Stored::Saved {
                        href: None,
                        etag: photo.or(etag),
                    }),
                    // The fields went up and changed the tag. Without the
                    // new one the next upload would conflict with this one.
                    Err(error) if !patch.mask.is_empty() => Ok(Stored::Partial {
                        href: None,
                        etag,
                        error,
                    }),
                    Err(error) => Err(error),
                }
            }
        }
    }

    /// Changes the members of `group`: `add` and `remove` are resource
    /// names.
    fn modify_members(
        &self,
        group: &str,
        add: &[String],
        remove: &[String],
    ) -> Result<(), RemoteError> {
        let path = format!("/{}/members:modify", path_of(group, "contactGroups/")?);
        let rounds = add.len().max(remove.len()).div_ceil(MODIFY);
        for round in 0..rounds {
            let part = |names: &[String]| -> Vec<String> {
                names
                    .iter()
                    .skip(round * MODIFY)
                    .take(MODIFY)
                    .cloned()
                    .collect()
            };
            self.call::<Value>(
                Method::POST,
                &path,
                Some(&json!({
                    "resourceNamesToAdd": part(add),
                    "resourceNamesToRemove": part(remove),
                })),
            )?;
        }
        Ok(())
    }

    fn put_group(
        &self,
        href: &str,
        name: &str,
        members: &[String],
        condition: &Condition,
    ) -> Result<Stored, RemoteError> {
        // A member that is not a contact of this account (one made here and
        // not uploaded yet) joins once it has a name: the engine then puts
        // the name in the group and uploads it again.
        let wanted: Vec<&String> = members
            .iter()
            .filter(|key| key.starts_with("people/"))
            .collect();
        match condition {
            Condition::Create => {
                let created: Group = self.call(
                    Method::POST,
                    "/contactGroups",
                    Some(&json!({ "contactGroup": { "name": name } })),
                )?;
                let add: Vec<String> = wanted.into_iter().cloned().collect();
                // The group exists from here on. An error alone would hide
                // its name from the engine, which would then create it again.
                let joined = self.modify_members(&created.resource_name, &add, &[]);
                // Read even when that failed: some members may have joined,
                // and the next upload has to name the tag they made.
                let group = self.group(&created.resource_name).unwrap_or_else(|error| {
                    log::warn!(
                        "Google contacts: cannot read {} after creating it: {error}",
                        created.resource_name
                    );
                    None
                });
                let etag = Some(group.as_ref().unwrap_or(&created).tag());
                let href = Some(created.resource_name);
                Ok(match joined {
                    Ok(()) => Stored::Saved { href, etag },
                    Err(error) => Stored::Partial { href, etag, error },
                })
            }
            Condition::Match(expected) => {
                let Some(mut current) = self.group(href)? else {
                    return Ok(Stored::Conflict { href: None });
                };
                if current.tag() != *expected {
                    return Ok(Stored::Conflict { href: None });
                }
                if current.name != name {
                    let answer = self.http.exchange(
                        Method::PUT,
                        &format!("/{}", path_of(href, "contactGroups/")?),
                        Some(&json!({
                            "contactGroup": { "etag": current.etag, "name": name },
                            "updateGroupFields": "name",
                        })),
                    )?;
                    if conflicting(&answer) {
                        return Ok(Stored::Conflict { href: None });
                    }
                    let renamed: Group = checked(answer)?.json()?;
                    current.etag = renamed.etag;
                }
                let add: Vec<String> = wanted
                    .iter()
                    .filter(|key| {
                        !current
                            .member_resource_names
                            .iter()
                            .any(|member| member_key(member) == ***key)
                    })
                    .map(|key| (*key).clone())
                    .collect();
                let remove: Vec<String> = current
                    .member_resource_names
                    .iter()
                    .filter(|member| !wanted.contains(&&member_key(member)))
                    .cloned()
                    .collect();
                let modified = self.modify_members(href, &add, &remove);
                let group = self.group(href);
                match (modified, group) {
                    // The write went through. Without its tag the engine
                    // reads the group again.
                    (Ok(()), group) => Ok(Stored::Saved {
                        href: None,
                        etag: group.ok().flatten().map(|group| group.tag()),
                    }),
                    (Err(error), group) => {
                        // The name, or some of the members, may have been
                        // written: the tag tells.
                        let tag = group.ok().flatten().unwrap_or(current).tag();
                        if tag == *expected {
                            Err(error)
                        } else {
                            Ok(Stored::Partial {
                                href: None,
                                etag: Some(tag),
                                error,
                            })
                        }
                    }
                }
            }
        }
    }
}

impl AddressBookSession for ContactSession {
    fn address_books(&mut self) -> Result<Vec<RemoteAddressBook>, RemoteError> {
        Ok(vec![RemoteAddressBook {
            href: BOOK.to_owned(),
            name: BOOK_NAME.to_owned(),
        }])
    }

    fn changes(&mut self, book: &str, state: &BookState) -> Result<BookChanges, RemoteError> {
        if book != BOOK {
            return Err(protocol(format!("{book} is not an address book of Google")));
        }
        self.forget();
        let previous: Option<Token> = state
            .sync_token
            .as_deref()
            .and_then(|text| serde_json::from_str(text).ok());
        let mut since = None;
        let mut listed = None;
        if let Some(previous) = previous {
            listed = self.list_people(Some(&previous.people))?;
            since = listed.is_some().then_some(previous);
        }
        let (people, token) = match listed {
            Some(listed) => listed,
            None => self
                .list_people(None)?
                .ok_or_else(|| protocol("Google called a full contact listing expired"))?,
        };
        let groups = self.list_groups()?;
        let token = Token {
            people: token,
            groups: groups
                .iter()
                .map(|group| group.resource_name.clone())
                .collect(),
        };
        let state = BookState {
            ctag: None,
            sync_token: Some(
                serde_json::to_string(&token).map_err(|error| protocol(error.to_string()))?,
            ),
        };
        let mut changed = Vec::new();
        let mut removed = Vec::new();
        for person in people {
            let Some(name) = resource_name(&person).map(str::to_owned) else {
                continue;
            };
            if is_deleted(&person) {
                removed.push(name);
            } else if let Some(etag) = etag_of(&person) {
                changed.push(RemoteEntry {
                    href: name.clone(),
                    etag,
                });
                self.remember(&name, person);
            }
        }
        for group in groups {
            changed.push(RemoteEntry {
                href: group.resource_name.clone(),
                etag: group.tag(),
            });
            self.held
                .insert(group.resource_name.clone(), Held::Group(group));
        }
        Ok(match since {
            Some(previous) => {
                removed.extend(
                    previous
                        .groups
                        .into_iter()
                        .filter(|name| !token.groups.contains(name)),
                );
                BookChanges::Delta {
                    state,
                    changed,
                    removed,
                }
            }
            None => BookChanges::Full {
                state,
                entries: changed,
            },
        })
    }

    fn fetch(
        &mut self,
        _book: &str,
        hrefs: &[String],
    ) -> Result<fluxmail_engine::Fetched, RemoteError> {
        let mut cards = Vec::with_capacity(hrefs.len());
        let mut people = Vec::new();
        let mut groups = Vec::new();
        for href in hrefs {
            match self.held.remove(href) {
                Some(held) => cards.extend(self.card(&held)?),
                None if href.starts_with("people/") => people.push(href.clone()),
                None if href.starts_with("contactGroups/") => groups.push(href.clone()),
                None => {}
            }
        }
        for person in self.people(&people)? {
            cards.extend(self.card(&Held::Person(person))?);
        }
        for group in self.groups(&groups)? {
            cards.extend(self.card(&Held::Group(group))?);
        }
        Ok(cards.into())
    }

    /// A resource's name is its card's `UID` (see [`ContactSession::card`]).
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
        let fields = card.fields();
        if card.is_group() {
            self.put_group(href, &fields.name, &card.members(), condition)
        } else {
            self.put_person(href, &fields, condition)
        }
    }

    fn delete(&mut self, href: &str, etag: &str) -> Result<Removed, RemoteError> {
        self.forget();
        if href.starts_with("contactGroups/") {
            let Some(current) = self.group(href)? else {
                return Ok(Removed::Missing);
            };
            if !etag.is_empty() && current.tag() != etag {
                return Ok(Removed::Conflict);
            }
            let path = format!("/{}?deleteContacts=false", path_of(href, "contactGroups/")?);
            let answer = self.http.exchange(Method::DELETE, &path, None)?;
            return if answer.status == 404 {
                Ok(Removed::Missing)
            } else {
                checked(answer).map(|_| Removed::Removed)
            };
        }
        let Some(current) = self.person(href)? else {
            return Ok(Removed::Missing);
        };
        if !etag.is_empty() && etag_of(&current).as_deref() != Some(etag) {
            return Ok(Removed::Conflict);
        }
        let path = format!("/{}:deleteContact", path_of(href, "people/")?);
        let answer = self.http.exchange(Method::DELETE, &path, None)?;
        if answer.status == 404 {
            Ok(Removed::Missing)
        } else {
            checked(answer).map(|_| Removed::Removed)
        }
    }
}

#[cfg(test)]
mod tests;
