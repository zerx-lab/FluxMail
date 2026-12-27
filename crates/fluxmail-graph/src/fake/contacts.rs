//! Outlook contacts for the fake Graph server: the default Contacts folder
//! and its child folders, contacts with change keys, photos, and delta
//! rounds. Like the rest of the fake it validates what the client sends: a
//! property no contact has, or more email addresses or phone numbers than
//! Exchange keeps, is a violation.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::{Event, Response, State, select};
use crate::stamp;

/// The id of the default Contacts folder; its well-known name is `contacts`.
pub(crate) const CONTACTS: &str = "contacts-id";

/// Every property a contact has (the properties of Graph's `contact`), with
/// what a contact that never set it reads as.
fn defaults() -> Map<String, Value> {
    let mut all = Map::new();
    for key in [
        "assistantName",
        "birthday",
        "businessHomePage",
        "companyName",
        "department",
        "displayName",
        "fileAs",
        "generation",
        "givenName",
        "initials",
        "jobTitle",
        "manager",
        "middleName",
        "mobilePhone",
        "nickName",
        "officeLocation",
        "personalNotes",
        "profession",
        "spouseName",
        "surname",
        "title",
        "yomiCompanyName",
        "yomiGivenName",
        "yomiSurname",
    ] {
        all.insert(key.to_owned(), Value::Null);
    }
    for key in [
        "businessPhones",
        "categories",
        "children",
        "emailAddresses",
        "homePhones",
        "imAddresses",
    ] {
        all.insert(key.to_owned(), json!([]));
    }
    for key in ["businessAddress", "homeAddress", "otherAddress"] {
        all.insert(key.to_owned(), json!({}));
    }
    all
}

/// One contact: what the client or somebody else wrote, and its version.
pub(crate) struct Item {
    pub(crate) id: String,
    pub(crate) folder: String,
    /// The properties set so far, as written.
    pub(crate) data: Map<String, Value>,
    version: u32,
}

impl Item {
    pub(crate) fn change_key(&self) -> String {
        format!("ck-{}-{}", self.id, self.version)
    }

    /// The contact as Graph answers: every property, `id`, `changeKey`.
    fn json(&self) -> Value {
        let mut out = defaults();
        for (key, value) in &self.data {
            out.insert(key.clone(), value.clone());
        }
        let key = self.change_key();
        out.insert("id".to_owned(), json!(self.id));
        out.insert("parentFolderId".to_owned(), json!(self.folder));
        out.insert("@odata.etag".to_owned(), json!(format!("W/\"{key}\"")));
        out.insert("changeKey".to_owned(), json!(key));
        out.insert(
            "lastModifiedDateTime".to_owned(),
            json!(stamp::format(1_700_000_000 + i64::from(self.version))),
        );
        Value::Object(out)
    }
}

#[derive(Default)]
pub(crate) struct Contacts {
    /// The folders under the default one, as `(id, name)`.
    pub(crate) folders: Vec<(String, String)>,
    pub(crate) items: Vec<Item>,
    /// The pictures by contact id, as `(media type, bytes)`.
    pub(crate) photos: HashMap<String, (String, Vec<u8>)>,
    /// What changed, in order: `(folder, id, event)`.
    log: Vec<(String, String, Event)>,
    counter: u32,
    /// Every request about contacts is refused for lack of the Contacts
    /// scope (403 `ErrorAccessDenied`).
    pub(crate) denied: bool,
    /// The server does not know `contacts` as the name of the default
    /// folder.
    pub(crate) no_alias: bool,
    /// The bodies of the `POST`s that made a contact, with their folder.
    pub(crate) posts: Vec<(String, Value)>,
    /// The bodies of the `PATCH`es, with the contact.
    pub(crate) patches: Vec<(String, Value)>,
    /// The uploads of pictures: `(contact, Content-Type, byte count)`.
    pub(crate) photo_puts: Vec<(String, String, usize)>,
    /// The next picture uploads fail with this status.
    pub(crate) photo_put_status: Option<u16>,
    /// Reading the picture of one of these contacts fails with this status.
    pub(crate) photo_get_status: Option<(Vec<String>, u16)>,
    /// Every request that writes is refused with 403, as for a folder
    /// shared read-only.
    pub(crate) read_only: bool,
}

impl Contacts {
    /// Adds a folder under the default one.
    pub(crate) fn folder(&mut self, id: &str, name: &str) {
        self.folders.push((id.to_owned(), name.to_owned()));
    }

    /// Adds a contact the way somebody else would; returns its id.
    pub(crate) fn add(&mut self, folder: &str, data: &Value) -> String {
        self.counter += 1;
        let id = format!("c{}", self.counter);
        self.items.push(Item {
            id: id.clone(),
            folder: folder.to_owned(),
            data: data.as_object().cloned().unwrap_or_default(),
            version: 1,
        });
        self.log
            .push((folder.to_owned(), id.clone(), Event::Upsert));
        id
    }

    /// Changes a contact the way somebody else would: the properties of
    /// `data` replace the ones it has.
    pub(crate) fn change(&mut self, id: &str, data: &Value) {
        let item = self.items.iter_mut().find(|item| item.id == id).unwrap();
        for (key, value) in data.as_object().unwrap() {
            item.data.insert(key.clone(), value.clone());
        }
        item.version += 1;
        let folder = item.folder.clone();
        self.log.push((folder, id.to_owned(), Event::Upsert));
    }

    /// Moves a contact to another folder.
    pub(crate) fn relocate(&mut self, id: &str, folder: &str) {
        let item = self.items.iter_mut().find(|item| item.id == id).unwrap();
        let from = std::mem::replace(&mut item.folder, folder.to_owned());
        item.version += 1;
        self.log.push((from, id.to_owned(), Event::Removed));
        self.log
            .push((folder.to_owned(), id.to_owned(), Event::Upsert));
    }

    /// Removes a contact the way somebody else would.
    pub(crate) fn remove(&mut self, id: &str) {
        let at = self.items.iter().position(|item| item.id == id).unwrap();
        let item = self.items.remove(at);
        self.photos.remove(id);
        self.log.push((item.folder, id.to_owned(), Event::Removed));
    }

    /// Gives a contact a picture, the way somebody else would.
    pub(crate) fn set_photo(&mut self, id: &str, media_type: &str, bytes: &[u8]) {
        self.photos
            .insert(id.to_owned(), (media_type.to_owned(), bytes.to_vec()));
        self.change(id, &json!({}));
    }

    /// The contact as Graph answers.
    pub(crate) fn contact(&self, id: &str) -> Value {
        self.item(id).unwrap().json()
    }

    pub(crate) fn item(&self, id: &str) -> Option<&Item> {
        self.items.iter().find(|item| item.id == id)
    }

    /// The folder a name stands for: the default folder by its id or its
    /// well-known name, or one of its child folders.
    fn resolve(&self, name: &str) -> Option<String> {
        if name == CONTACTS || (name == "contacts" && !self.no_alias) {
            return Some(CONTACTS.to_owned());
        }
        self.folders
            .iter()
            .find(|(id, _)| id == name)
            .map(|(id, _)| id.clone())
    }

    fn bump(&mut self, id: &str) {
        let item = self.items.iter_mut().find(|item| item.id == id).unwrap();
        item.version += 1;
        let folder = item.folder.clone();
        self.log.push((folder, id.to_owned(), Event::Upsert));
    }
}

/// Answers a request about contacts; `None` when it is about something else.
pub(super) fn route(
    state: &mut State,
    method: &str,
    segments: &[&str],
    query: &HashMap<String, String>,
    prefer: &str,
    content_type: &str,
    body: &[u8],
) -> Option<Response> {
    if !matches!(
        segments,
        ["me", "contactFolders", ..] | ["me", "contacts", ..]
    ) {
        return None;
    }
    if state.contacts.denied {
        return Some(Response::error(
            403,
            "ErrorAccessDenied",
            "Access is denied. Check credentials and try again.",
        ));
    }
    if state.contacts.read_only && method != "GET" {
        return Some(Response::error(
            403,
            "ErrorAccessDenied",
            "Access is denied. Check credentials and try again.",
        ));
    }
    let json_body = || serde_json::from_slice::<Value>(body).unwrap_or(Value::Null);
    Some(match (method, segments) {
        ("GET", ["me", "contactFolders"]) => folder_list(state, query),
        ("GET", ["me", "contactFolders", "contacts"]) => default_folder(state, query),
        ("GET", ["me", "contactFolders", folder, "contacts", "delta"]) => {
            delta(state, folder, query, prefer)
        }
        ("POST", ["me", "contactFolders", folder, "contacts"]) => {
            create(state, folder, &json_body())
        }
        ("GET", ["me", "contacts"]) => first_contacts(state, query),
        ("GET", ["me", "contacts", id]) => match state.contacts.item(id) {
            Some(item) => Response::json(200, &select(item.json(), query)),
            None => Response::not_found(),
        },
        ("PATCH", ["me", "contacts", id]) => patch(state, id, &json_body()),
        ("DELETE", ["me", "contacts", id]) => remove(state, id),
        ("GET", ["me", "contacts", id, "photo", "$value"]) => photo(state, id),
        ("PUT", ["me", "contacts", id, "photo", "$value"]) => {
            put_photo(state, id, content_type, body)
        }
        _ => Response::error(
            400,
            "BadRequest",
            &format!("no contact route for {method} {segments:?}"),
        ),
    })
}

fn folder_json(id: &str, name: &str, parent: &str, query: &HashMap<String, String>) -> Value {
    select(
        json!({ "id": id, "displayName": name, "parentFolderId": parent }),
        query,
    )
}

/// `GET /me/contactFolders`: the folders under the default one. It lists
/// the default folder itself never, as Graph does not.
fn folder_list(state: &State, query: &HashMap<String, String>) -> Response {
    let items: Vec<Value> = state
        .contacts
        .folders
        .iter()
        .map(|(id, name)| folder_json(id, name, CONTACTS, query))
        .collect();
    let top: usize = query
        .get("$top")
        .and_then(|top| top.parse().ok())
        .unwrap_or(10)
        .min(state.page_cap);
    let start: usize = query
        .get("$skiptoken")
        .and_then(|token| token.parse().ok())
        .unwrap_or(0);
    let end = (start + top).min(items.len());
    let mut out = json!({ "value": items[start.min(end)..end].to_vec() });
    if end < items.len() {
        let mut rest: Vec<String> = query
            .iter()
            .filter(|(key, _)| key.as_str() != "$skiptoken")
            .map(|(key, value)| format!("{key}={value}"))
            .collect();
        rest.sort();
        rest.push(format!("$skiptoken={end}"));
        out["@odata.nextLink"] = json!(format!(
            "{}/v1.0/users('u1')/contactFolders?{}",
            state.origin,
            rest.join("&")
        ));
    }
    Response::json(200, &out)
}

/// `GET /me/contactFolders/contacts`: the default folder by its well-known
/// name.
fn default_folder(state: &State, query: &HashMap<String, String>) -> Response {
    if state.contacts.no_alias {
        return Response::error(400, "ErrorInvalidIdMalformed", "Id is malformed.");
    }
    Response::json(200, &folder_json(CONTACTS, "Contacts", "root", query))
}

/// `GET /me/contacts?$top=1&$select=parentFolderId`: contacts of the
/// default folder.
fn first_contacts(state: &State, query: &HashMap<String, String>) -> Response {
    let top: usize = query
        .get("$top")
        .and_then(|top| top.parse().ok())
        .unwrap_or(10);
    let value: Vec<Value> = state
        .contacts
        .items
        .iter()
        .filter(|item| item.folder == CONTACTS)
        .take(top)
        .map(|item| select(item.json(), query))
        .collect();
    Response::json(200, &json!({ "value": value }))
}

const ADDRESS_KEYS: [&str; 5] = ["street", "city", "state", "countryOrRegion", "postalCode"];

/// Notes what is wrong with the properties a client writes.
fn validate(state: &mut State, what: &str, body: &Value) {
    let Some(object) = body.as_object() else {
        state
            .violations
            .push(format!("{what}: the body is not an object"));
        return;
    };
    let known = defaults();
    let mut problems: Vec<String> = Vec::new();
    for (key, value) in object {
        if !known.contains_key(key) {
            problems.push(format!("{what}: no property {key}"));
            continue;
        }
        match key.as_str() {
            "emailAddresses" => {
                let list = value.as_array().cloned().unwrap_or_default();
                if list.len() > 3 {
                    problems.push(format!("{what}: {} email addresses", list.len()));
                }
                if list
                    .iter()
                    .any(|entry| entry["address"].as_str().is_none_or(str::is_empty))
                {
                    problems.push(format!("{what}: an email address without its address"));
                }
            }
            "businessPhones" | "homePhones" => {
                let count = value.as_array().map_or(0, Vec::len);
                if count > 2 {
                    problems.push(format!("{what}: {count} numbers in {key}"));
                }
            }
            "businessAddress" | "homeAddress" | "otherAddress" => {
                let Some(address) = value.as_object() else {
                    problems.push(format!("{what}: {key} is not an object"));
                    continue;
                };
                for part in address.keys() {
                    if !ADDRESS_KEYS.contains(&part.as_str()) {
                        problems.push(format!("{what}: {key} has no part {part}"));
                    }
                }
            }
            "birthday"
                if !value.is_null()
                    && !value
                        .as_str()
                        .is_some_and(|text| stamp::parse(text).is_some()) =>
            {
                problems.push(format!("{what}: birthday {value} is no timestamp"));
            }
            _ => {}
        }
    }
    state.violations.extend(problems);
}

/// Graph rebuilds the display name from the given name and surname when
/// those change and the request does not name one.
fn regenerate_display_name(data: &mut Map<String, Value>, body: &Map<String, Value>) {
    if body.contains_key("displayName")
        || !(body.contains_key("givenName") || body.contains_key("surname"))
    {
        return;
    }
    let part = |key: &str| {
        data.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let name = [part("givenName"), part("surname")]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    data.insert("displayName".to_owned(), json!(name));
}

fn create(state: &mut State, folder: &str, body: &Value) -> Response {
    let Some(folder) = state.contacts.resolve(folder) else {
        return Response::not_found();
    };
    validate(state, "POST", body);
    state.contacts.posts.push((folder.clone(), body.clone()));
    let id = state.contacts.add(&folder, &json!({}));
    let item = state
        .contacts
        .items
        .iter_mut()
        .find(|item| item.id == id)
        .unwrap();
    let object = body.as_object().cloned().unwrap_or_default();
    for (key, value) in &object {
        item.data.insert(key.clone(), value.clone());
    }
    regenerate_display_name(&mut item.data, &object);
    Response::json(201, &state.contacts.contact(&id))
}

fn patch(state: &mut State, id: &str, body: &Value) -> Response {
    if state.contacts.item(id).is_none() {
        return Response::not_found();
    }
    validate(state, "PATCH", body);
    state.contacts.patches.push((id.to_owned(), body.clone()));
    let object = body.as_object().cloned().unwrap_or_default();
    let item = state
        .contacts
        .items
        .iter_mut()
        .find(|item| item.id == id)
        .unwrap();
    for (key, value) in &object {
        item.data.insert(key.clone(), value.clone());
    }
    regenerate_display_name(&mut item.data, &object);
    state.contacts.bump(id);
    Response::json(200, &state.contacts.contact(id))
}

fn remove(state: &mut State, id: &str) -> Response {
    if state.contacts.item(id).is_none() {
        return Response::not_found();
    }
    state.contacts.remove(id);
    Response::empty(204)
}

fn photo(state: &State, id: &str) -> Response {
    if let Some((failing, status)) = &state.contacts.photo_get_status
        && failing.iter().any(|failing| failing == id)
    {
        return Response::error(*status, "ErrorInternalServerError", "no picture today");
    }
    match state.contacts.photos.get(id) {
        Some((media_type, bytes)) if state.contacts.item(id).is_some() => Response {
            status: 200,
            headers: vec![("Content-Type".into(), media_type.clone())],
            body: bytes.clone(),
        },
        _ => Response::not_found(),
    }
}

fn put_photo(state: &mut State, id: &str, content_type: &str, body: &[u8]) -> Response {
    if state.contacts.item(id).is_none() {
        return Response::not_found();
    }
    state
        .contacts
        .photo_puts
        .push((id.to_owned(), content_type.to_owned(), body.len()));
    if let Some(status) = state.contacts.photo_put_status {
        return Response::error(status, "ErrorInvalidRequest", "photos cannot be set");
    }
    if !content_type.starts_with("image/") {
        state
            .violations
            .push(format!("PUT photo: Content-Type {content_type}"));
    }
    state
        .contacts
        .photos
        .insert(id.to_owned(), (content_type.to_owned(), body.to_vec()));
    state.contacts.bump(id);
    Response::empty(200)
}

/// Delta tokens: `{mode}.{epoch}.{seq}.{offset}`. `mode` is `i` while the
/// first round pages, `d` after; `seq` is how much of the change log the
/// round starts from.
fn delta(
    state: &mut State,
    folder: &str,
    query: &HashMap<String, String>,
    prefer: &str,
) -> Response {
    let Some(folder) = state.contacts.resolve(folder) else {
        return Response::not_found();
    };
    let page: usize = prefer
        .split(',')
        .find_map(|part| part.trim().strip_prefix("odata.maxpagesize="))
        .and_then(|n| n.parse().ok())
        .unwrap_or(10)
        .min(state.page_cap);
    let decode = |text: &str| -> Option<(char, u32, usize, usize)> {
        let mut parts = text.split('.');
        Some((
            parts.next()?.chars().next()?,
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
        ))
    };
    let (mode, seq, offset) = match query.get("$skiptoken").or_else(|| query.get("$deltatoken")) {
        Some(text) => {
            let Some((mode, epoch, seq, offset)) = decode(text) else {
                return Response::error(400, "BadRequest", "bad token");
            };
            if epoch != state.epoch {
                return Response::error(410, "syncStateNotFound", "The sync state is gone");
            }
            (mode, seq, offset)
        }
        None => ('i', state.contacts.log.len(), 0),
    };

    // (contact id, still in the folder?) in the order they are reported.
    let mut entries: Vec<(String, bool)> = Vec::new();
    if mode == 'i' {
        entries.extend(
            state
                .contacts
                .items
                .iter()
                .filter(|item| item.folder == folder)
                .map(|item| (item.id.clone(), true)),
        );
    } else {
        let mut last: Vec<String> = Vec::new();
        for (changed_in, id, _) in state.contacts.log.iter().skip(seq) {
            if *changed_in == folder {
                last.retain(|seen| seen != id);
                last.push(id.clone());
            }
        }
        for id in last {
            let there = state
                .contacts
                .item(&id)
                .is_some_and(|item| item.folder == folder);
            entries.push((id, there));
        }
    }

    let end = (offset + page).min(entries.len());
    let start = offset.min(end);
    let value: Vec<Value> = entries[start..end]
        .iter()
        .map(|(id, there)| match state.contacts.item(id) {
            Some(item) if *there => item.json(),
            _ => json!({"id": id, "@removed": {"reason": "deleted"}}),
        })
        .collect();
    let mut out = json!({ "value": value });
    let link = |mode: char, seq: usize, offset: usize, key: &str| {
        format!(
            "{}/v1.0/users('u1')/contactFolders('{folder}')/contacts/delta?{key}={mode}.{}.{seq}.{offset}",
            state.origin, state.epoch
        )
    };
    if end < entries.len() {
        out["@odata.nextLink"] = json!(link(mode, seq, end, "$skiptoken"));
    } else {
        // The round is over: the next one starts from here (an initial one
        // from where it began).
        let from = if mode == 'd' {
            state.contacts.log.len()
        } else {
            seq
        };
        out["@odata.deltaLink"] = json!(link('d', from, 0, "$deltatoken"));
    }
    Response::json(200, &out)
}
