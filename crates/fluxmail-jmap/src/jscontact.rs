//! JSContact (RFC 9553) cards and the contact fields the address book keeps.
//!
//! [`read`] turns a card into fields. [`patch`] says how to bring a card to
//! new fields: a PatchObject (RFC 8620 §5.3) that touches only the
//! properties the address book models, and inside a list only the entries
//! whose value changed, so everything else the server keeps on the card
//! (other properties, the extra keys of an entry, entries the address book
//! cannot show) stays as it is.
//!
//! What maps to what:
//!
//! - `name.full`, the `given` and `surname` components of `name`: the name,
//!   the given name and the family name;
//! - `nicknames`, `organizations`, `titles`, `notes`: the first entry of
//!   each, as the nickname, organization, job title and notes;
//! - `organizations.units`: the first unit as department, the remaining
//!   units kept in order in the original vCard;
//! - `emails`, `phones`, `addresses`, `links`: the lists of the same names,
//!   with `contexts` (`work`, `private`) and `label` as the label, and for a
//!   phone `features` (`mobile`, `fax`);
//! - `anniversaries` of kind `birth` and `wedding`: the birthday and the
//!   anniversary;
//! - `media` of kind `photo` whose `uri` is a `data:` URI: the photo;
//! - `keywords`: the categories;
//! - `kind: group` with `members` (keyed by the member's `uid`): a group.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use fluxmail_engine::vcard::{VCard, member_key};
use fluxmail_proto::{
    Bytes, ContactAddress, ContactDate, ContactEmail, ContactFields, ContactPhone, ContactPhoto,
    ContactUrl,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::api::pointer_escape;
use crate::email::parse_date;

/// A JSON object: a card, or one entry of one of its lists.
pub(crate) type Object = Map<String, Value>;

/// A card as the address book sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Card {
    pub(crate) uid: String,
    pub(crate) fields: ContactFields,
    /// Further levels of the organization, preserved even when uneditable.
    subunits: Vec<String>,
    /// The members of a group, as the keys the engine keeps (lowercase
    /// `uid`s without a `urn:uuid:` prefix); `None` for a contact.
    pub(crate) members: Option<Vec<String>>,
    /// When the card was last changed, in Unix seconds; 0 when the server
    /// does not say.
    pub(crate) updated: i64,
}

// ------------------------------------------------------------------ reading

fn field<'a>(entry: &'a Object, key: &str) -> Option<&'a str> {
    entry
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// The entries of the list property `prop` of `card` that are objects, in
/// key order.
fn entries<'a>(card: &'a Object, prop: &str) -> Vec<(&'a String, &'a Object)> {
    card.get(prop)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| Some((key, value.as_object()?)))
        .collect()
}

fn flagged(entry: &Object, set: &str, name: &str) -> bool {
    entry
        .get(set)
        .and_then(Value::as_object)
        .and_then(|flags| flags.get(name))
        .and_then(Value::as_bool)
        == Some(true)
}

/// The label of an email, phone, address or link: what it is for.
fn label_of(entry: &Object, phone: bool) -> Option<String> {
    if phone {
        if flagged(entry, "features", "mobile") {
            return Some("cell".to_owned());
        }
        if flagged(entry, "features", "fax") {
            return Some("fax".to_owned());
        }
    }
    if flagged(entry, "contexts", "work") {
        return Some("work".to_owned());
    }
    if flagged(entry, "contexts", "private") {
        return Some("home".to_owned());
    }
    field(entry, "label").map(str::to_lowercase)
}

fn component<'a>(name: &'a Object, kind: &str) -> Option<&'a str> {
    name.get("components")?
        .as_array()?
        .iter()
        .filter_map(Value::as_object)
        .filter(|part| field(part, "kind") == Some(kind))
        .find_map(|part| field(part, "value"))
}

fn address_of(entry: &Object) -> Option<ContactAddress> {
    let parts: Vec<(&str, &str)> = entry
        .get("components")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter_map(|part| Some((field(part, "kind")?, field(part, "value")?)))
        .collect();
    let first = |kind: &str| {
        parts
            .iter()
            .find(|(part, _)| *part == kind)
            .map(|(_, value)| (*value).to_owned())
            .unwrap_or_default()
    };
    let street: Vec<&str> = parts
        .iter()
        .filter(|(kind, _)| matches!(*kind, "number" | "name"))
        .map(|(_, value)| *value)
        .collect();
    let address = ContactAddress {
        label: label_of(entry, false),
        po_box: first("postOfficeBox"),
        extended: first("apartment"),
        street: if parts.is_empty() {
            field(entry, "full").unwrap_or_default().to_owned()
        } else {
            street.join(" ")
        },
        locality: first("locality"),
        region: first("region"),
        postal_code: first("postcode"),
        country: first("country"),
    };
    (!address.is_empty()).then_some(address)
}

/// The date of an anniversary: a `PartialDate`, or the day of a `Timestamp`.
fn date_of(entry: &Object) -> Option<ContactDate> {
    let date = entry.get("date")?.as_object()?;
    let number = |key: &str| date.get(key).and_then(Value::as_u64);
    let found = match (number("month"), number("day")) {
        (Some(month), Some(day)) => ContactDate {
            year: number("year").and_then(|year| u16::try_from(year).ok()),
            month: u8::try_from(month).ok()?,
            day: u8::try_from(day).ok()?,
        },
        _ => {
            let mut parts = date.get("utc")?.as_str()?.get(..10)?.split('-');
            ContactDate {
                year: Some(parts.next()?.parse().ok()?),
                month: parts.next()?.parse().ok()?,
                day: parts.next()?.parse().ok()?,
            }
        }
    };
    found.is_valid().then_some(found)
}

fn date_in(card: &Object, kind: &str) -> Option<ContactDate> {
    entries(card, "anniversaries")
        .into_iter()
        .filter(|(_, entry)| field(entry, "kind") == Some(kind))
        .find_map(|(_, entry)| date_of(entry))
}

/// The photo the card carries inside it; one it only links to is not shown.
fn photo_of(card: &Object) -> Option<ContactPhoto> {
    entries(card, "media")
        .into_iter()
        .filter(|(_, entry)| field(entry, "kind") == Some("photo"))
        .find_map(|(_, entry)| {
            let (head, data) = field(entry, "uri")?
                .strip_prefix("data:")?
                .split_once(',')?;
            let (media, encoding) = head.split_once(';').unwrap_or((head, ""));
            if !encoding.eq_ignore_ascii_case("base64") {
                return None;
            }
            let media = if media.is_empty() {
                field(entry, "mediaType")?
            } else {
                media
            };
            Some(ContactPhoto {
                media_type: media.to_ascii_lowercase(),
                data: Bytes(STANDARD.decode(data.trim()).ok()?),
            })
        })
}

/// The first entry of `prop` that `picks`, as its text under `key`.
fn first_text(card: &Object, prop: &str, key: &str, picks: impl Fn(&Object) -> bool) -> String {
    entries(card, prop)
        .into_iter()
        .filter(|(_, entry)| picks(entry))
        .find_map(|(_, entry)| field(entry, key))
        .unwrap_or_default()
        .to_owned()
}

fn is_title(entry: &Object) -> bool {
    field(entry, "kind").is_none_or(|kind| kind == "title")
}

fn organization(card: &Object) -> Option<(&String, &Object)> {
    let entries = entries(card, "organizations");
    // Keep targeting the same named organization as older clients.
    entries
        .iter()
        .copied()
        .find(|(_, org)| field(org, "name").is_some())
        .or_else(|| {
            entries.into_iter().find(|(_, org)| {
                org.get("units")
                    .and_then(Value::as_array)
                    .is_some_and(|units| !units.is_empty())
            })
        })
}

fn tags(card: &Object) -> Vec<String> {
    card.get("keywords")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, value)| value.as_bool() == Some(true))
        .map(|(tag, _)| tag.clone())
        .collect()
}

/// The card's fields. `id` names a card that has no `uid`.
pub(crate) fn read(card: &Object, id: &str) -> Card {
    let name = card.get("name").and_then(Value::as_object);
    let given = name
        .and_then(|name| component(name, "given"))
        .unwrap_or_default();
    let family = name
        .and_then(|name| component(name, "surname"))
        .unwrap_or_default();
    let full = match name.and_then(|name| field(name, "full")) {
        Some(full) => full.to_owned(),
        None => [given, family]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
    };
    let listed = |prop: &str, key: &str| -> Vec<(String, Option<String>)> {
        entries(card, prop)
            .into_iter()
            .filter_map(|(_, entry)| {
                Some((
                    field(entry, key)?.to_owned(),
                    label_of(entry, prop == "phones"),
                ))
            })
            .collect()
    };
    let org = organization(card).map(|(_, org)| org);
    let mut units = org
        .and_then(|org| org.get("units"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|unit| {
            unit.get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        });
    let fields = ContactFields {
        name: full,
        emails: listed("emails", "address")
            .into_iter()
            .map(|(address, label)| ContactEmail { address, label })
            .collect(),
        phones: listed("phones", "number")
            .into_iter()
            .map(|(number, label)| ContactPhone { number, label })
            .collect(),
        organization: org
            .and_then(|org| field(org, "name"))
            .unwrap_or_default()
            .to_owned(),
        department: units.next().map(|name| name.trim().to_owned()),
        notes: first_text(card, "notes", "note", |_| true),
        given_name: given.to_owned(),
        family_name: family.to_owned(),
        nickname: first_text(card, "nicknames", "name", |_| true),
        title: first_text(card, "titles", "name", is_title),
        addresses: entries(card, "addresses")
            .into_iter()
            .filter_map(|(_, entry)| address_of(entry))
            .collect(),
        birthday: date_in(card, "birth"),
        anniversary: date_in(card, "wedding"),
        urls: listed("links", "uri")
            .into_iter()
            .map(|(url, label)| ContactUrl { url, label })
            .collect(),
        photo: photo_of(card),
        categories: tags(card),
    };
    let uid = field(card, "uid")
        .or_else(|| field(card, "id"))
        .unwrap_or(id);
    let members = (field(card, "kind") == Some("group")).then(|| {
        let keys: BTreeSet<String> = card
            .get("members")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(member, _)| member_key(member))
            .filter(|key| !key.is_empty())
            .collect();
        keys.into_iter().collect()
    });
    Card {
        uid: uid.to_owned(),
        fields,
        subunits: units.collect(),
        members,
        updated: field(card, "updated")
            .and_then(parse_date)
            .unwrap_or_default(),
    }
}

/// The card as the vCard the engine keeps of it.
pub(crate) fn to_vcard(card: &Object, id: &str) -> String {
    let card = read(card, id);
    match &card.members {
        Some(members) => VCard::new_group(&card.uid, &card.fields.name, members, card.updated),
        None => {
            let mut text = VCard::new(&card.uid, &card.fields, card.updated);
            if !card.subunits.is_empty() {
                text.set_organization(
                    &card.fields.organization,
                    card.fields.department.as_deref(),
                    &card.subunits,
                );
            }
            text
        }
    }
    .serialize()
}

/// What the engine uploaded: the card in `text`.
pub(crate) fn from_vcard(text: &str) -> Result<Card, String> {
    let card = VCard::parse_all(text)
        .map_err(|error| format!("the card is not readable: {error}"))?
        .into_iter()
        .next()
        .ok_or_else(|| "the upload holds no card".to_owned())?;
    let uid = card.uid().ok_or_else(|| "the card has no UID".to_owned())?;
    Ok(Card {
        uid,
        fields: card.fields(),
        subunits: card.organization_parts().into_iter().skip(2).collect(),
        members: card.is_group().then(|| card.members()),
        updated: 0,
    })
}

/// A tag for the version of `card`: a hash of its content, whatever the order
/// of its keys.
pub(crate) fn etag(card: &Object) -> String {
    let mut hash = Sha256::new();
    digest_object(card, &mut hash);
    let sum = hash.finalize();
    URL_SAFE_NO_PAD.encode(sum.get(..16).unwrap_or_default())
}

fn digest_object(object: &Object, hash: &mut Sha256) {
    let mut keys: Vec<&String> = object.keys().collect();
    keys.sort();
    hash.update(b"{");
    for key in keys {
        hash.update(Value::String(key.clone()).to_string().as_bytes());
        hash.update(b":");
        if let Some(value) = object.get(key) {
            digest(value, hash);
        }
        hash.update(b",");
    }
    hash.update(b"}");
}

fn digest(value: &Value, hash: &mut Sha256) {
    match value {
        Value::Object(object) => digest_object(object, hash),
        Value::Array(items) => {
            hash.update(b"[");
            for item in items {
                digest(item, hash);
                hash.update(b",");
            }
            hash.update(b"]");
        }
        scalar => hash.update(scalar.to_string().as_bytes()),
    }
}

// ------------------------------------------------------------------ writing

/// A PatchObject under way: property entries are collected, then rendered.
struct Patch<'a> {
    card: &'a Object,
    /// Whole properties set, or removed with `null`.
    whole: Object,
    /// Entries of map properties: the property, the entry's key and its new
    /// value, or `null` to remove it.
    entries: Vec<(&'static str, String, Value)>,
}

impl<'a> Patch<'a> {
    fn new(card: &'a Object) -> Self {
        Self {
            card,
            whole: Object::new(),
            entries: Vec::new(),
        }
    }

    fn remove(&mut self, prop: &'static str, key: &str) {
        self.entries.push((prop, key.to_owned(), Value::Null));
    }

    fn set(&mut self, prop: &'static str, key: &str, value: Value) {
        self.entries.push((prop, key.to_owned(), value));
    }

    /// Adds an entry under a key of its own.
    fn add(&mut self, prop: &'static str, value: Value) {
        let taken = |key: &str| {
            self.card
                .get(prop)
                .and_then(Value::as_object)
                .is_some_and(|map| map.contains_key(key))
                || self
                    .whole
                    .get(prop)
                    .and_then(Value::as_object)
                    .is_some_and(|map| map.contains_key(key))
                || self
                    .entries
                    .iter()
                    .any(|(other, taken, _)| *other == prop && taken == key)
        };
        let key = (1..=u32::MAX)
            .map(|n| format!("fm{n}"))
            .find(|key| !taken(key))
            .unwrap_or_default();
        self.add_keyed(prop, key, value);
    }

    /// Adds an entry under `key`. A property the card lacks is set whole,
    /// as a patch cannot reach into what is not there.
    fn add_keyed(&mut self, prop: &'static str, key: String, value: Value) {
        if self.card.get(prop).is_some_and(Value::is_object) {
            self.entries.push((prop, key, value));
        } else if let Value::Object(map) = self
            .whole
            .entry(prop.to_owned())
            .or_insert_with(|| Value::Object(Object::new()))
        {
            map.insert(key, value);
        }
    }

    /// The patch: a property whose entries all go is removed whole.
    fn finish(self) -> Object {
        let Self {
            card,
            mut whole,
            entries,
        } = self;
        let props: BTreeSet<&str> = entries.iter().map(|(prop, _, _)| *prop).collect();
        let mut emptied: HashSet<&str> = HashSet::new();
        for prop in props {
            let Some(held) = card.get(prop).and_then(Value::as_object) else {
                continue;
            };
            let gone: HashSet<&str> = entries
                .iter()
                .filter(|(other, _, value)| *other == prop && value.is_null())
                .map(|(_, key, _)| key.as_str())
                .collect();
            let added: HashSet<&str> = entries
                .iter()
                .filter(|(other, key, value)| {
                    *other == prop && !value.is_null() && !held.contains_key(key.as_str())
                })
                .map(|(_, key, _)| key.as_str())
                .collect();
            let kept = held
                .keys()
                .filter(|key| !gone.contains(key.as_str()))
                .count();
            if kept + added.len() == 0 {
                emptied.insert(prop);
            }
        }
        for (prop, key, value) in entries {
            if !emptied.contains(prop) {
                whole.insert(format!("{prop}/{}", pointer_escape(&key)), value);
            }
        }
        for prop in emptied {
            whole.insert(prop.to_owned(), Value::Null);
        }
        whole
    }
}

fn typed(entry: &mut Object, kind: &str) {
    entry
        .entry("@type")
        .or_insert_with(|| Value::String(kind.to_owned()));
}

fn put_text(entry: &mut Object, key: &str, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        entry.remove(key);
    } else {
        entry.insert(key.to_owned(), Value::String(text.to_owned()));
    }
}

fn set_flag(entry: &mut Object, set: &str, name: &str) {
    if let Value::Object(flags) = entry
        .entry(set.to_owned())
        .or_insert_with(|| Value::Object(Object::new()))
    {
        flags.insert(name.to_owned(), Value::Bool(true));
    }
}

fn clear_flags(entry: &mut Object, set: &str, names: &[&str]) {
    let Some(Value::Object(flags)) = entry.get_mut(set) else {
        return;
    };
    for name in names {
        flags.remove(*name);
    }
    if flags.is_empty() {
        entry.remove(set);
    }
}

/// Gives the entry the label, unless it has it already.
fn set_label(entry: &mut Object, label: Option<&str>, phone: bool) {
    if label_of(entry, phone).as_deref() == label {
        return;
    }
    clear_flags(entry, "contexts", &["work", "private"]);
    if phone {
        clear_flags(entry, "features", &["mobile", "fax"]);
    }
    entry.remove("label");
    match label {
        None => {}
        Some("work") => set_flag(entry, "contexts", "work"),
        Some("home") => set_flag(entry, "contexts", "private"),
        Some("cell") if phone => set_flag(entry, "features", "mobile"),
        Some("fax") if phone => set_flag(entry, "features", "fax"),
        Some(other) => put_text(entry, "label", other),
    }
}

fn date_value(date: ContactDate) -> Value {
    let mut object = Object::new();
    object.insert("@type".to_owned(), json!("PartialDate"));
    if let Some(year) = date.year {
        object.insert("year".to_owned(), json!(year));
    }
    object.insert("month".to_owned(), json!(date.month));
    object.insert("day".to_owned(), json!(date.day));
    Value::Object(object)
}

fn write_address(address: &ContactAddress, entry: &mut Object) {
    const KINDS: [&str; 8] = [
        "postOfficeBox",
        "apartment",
        "name",
        "number",
        "locality",
        "region",
        "postcode",
        "country",
    ];
    let mut components = match entry.remove("components") {
        Some(Value::Array(components)) => components,
        _ => Vec::new(),
    };
    components.retain(|part| {
        part.get("kind")
            .and_then(Value::as_str)
            .is_none_or(|kind| !KINDS.contains(&kind))
    });
    for (kind, value) in [
        ("postOfficeBox", &address.po_box),
        ("apartment", &address.extended),
        ("name", &address.street),
        ("locality", &address.locality),
        ("region", &address.region),
        ("postcode", &address.postal_code),
        ("country", &address.country),
    ] {
        if !value.trim().is_empty() {
            components.push(json!({
                "@type": "AddressComponent", "kind": kind, "value": value.trim(),
            }));
        }
    }
    entry.insert("components".to_owned(), Value::Array(components));
    entry.remove("full");
    set_label(entry, address.label.as_deref(), false);
    typed(entry, "Address");
}

/// Brings the entries of the list `prop` to `wanted`: an entry that has its
/// value stays as it is, one whose value changed is edited in place by
/// `write` (which keeps what it does not know), and the others are added
/// and removed. Entries `read` cannot make a value of are left alone.
fn merge_list<T: PartialEq>(
    patch: &mut Patch<'_>,
    prop: &'static str,
    read: impl Fn(&Object) -> Option<T>,
    wanted: &[T],
    write: impl Fn(&T, &mut Object),
) {
    struct Slot<'e, T> {
        key: &'e String,
        entry: &'e Object,
        value: Option<T>,
        used: bool,
    }
    let mut slots: Vec<Slot<'_, T>> = entries(patch.card, prop)
        .into_iter()
        .map(|(key, entry)| Slot {
            key,
            entry,
            value: read(entry),
            used: false,
        })
        .collect();
    let mut pending = Vec::new();
    for value in wanted {
        match slots
            .iter_mut()
            .find(|slot| !slot.used && slot.value.as_ref() == Some(value))
        {
            Some(slot) => slot.used = true,
            None => pending.push(value),
        }
    }
    for value in pending {
        match slots
            .iter_mut()
            .find(|slot| !slot.used && slot.value.is_some())
        {
            Some(slot) => {
                slot.used = true;
                let mut entry = slot.entry.clone();
                write(value, &mut entry);
                patch.set(prop, slot.key, Value::Object(entry));
            }
            None => {
                let mut entry = Object::new();
                write(value, &mut entry);
                patch.add(prop, Value::Object(entry));
            }
        }
    }
    for slot in slots
        .iter()
        .filter(|slot| !slot.used && slot.value.is_some())
    {
        patch.remove(prop, slot.key);
    }
}

/// Brings the first entry of `prop` that `picks` to `edit`: edited in place,
/// added when there is none, or removed when `edit` is `None`.
fn merge_one(
    patch: &mut Patch<'_>,
    prop: &'static str,
    picks: &dyn Fn(&Object) -> bool,
    edit: Option<&dyn Fn(&mut Object)>,
) {
    let found = entries(patch.card, prop)
        .into_iter()
        .find(|(_, entry)| picks(entry))
        .map(|(key, entry)| (key.clone(), entry.clone()));
    match (found, edit) {
        (Some((key, _)), None) => patch.remove(prop, &key),
        (Some((key, mut entry)), Some(edit)) => {
            edit(&mut entry);
            patch.set(prop, &key, Value::Object(entry));
        }
        (None, Some(edit)) => {
            let mut entry = Object::new();
            edit(&mut entry);
            patch.add(prop, Value::Object(entry));
        }
        (None, None) => {}
    }
}

/// `merge_one` for an entry that is one text.
fn merge_text(
    patch: &mut Patch<'_>,
    prop: &'static str,
    key: &'static str,
    kind: &'static str,
    text: &str,
    picks: &dyn Fn(&Object) -> bool,
) {
    let write = |entry: &mut Object| {
        put_text(entry, key, text);
        typed(entry, kind);
    };
    merge_one(
        patch,
        prop,
        picks,
        (!text.trim().is_empty()).then_some(&write as &dyn Fn(&mut Object)),
    );
}

fn merge_organization(patch: &mut Patch<'_>, old: &ContactFields, wanted: &Card) {
    let new = &wanted.fields;
    let unit = new.department.as_deref().filter(|unit| {
        *unit != old.department.as_deref().unwrap_or_default()
            || !wanted.subunits.is_empty() && old.department.is_none()
    });
    if old.organization == new.organization && unit.is_none() {
        return;
    }
    let found = organization(patch.card);
    let mut entry = found.map(|(_, org)| org.clone()).unwrap_or_default();
    if old.organization != new.organization {
        put_text(&mut entry, "name", &new.organization);
    }
    if let Some(name) = unit {
        let mut units = entry
            .remove("units")
            .and_then(|list| match list {
                Value::Array(units) => Some(units),
                _ => None,
            })
            .unwrap_or_default();
        if units.is_empty() {
            units.push(json!({"@type": "OrgUnit", "name": name}));
            units.extend(
                wanted
                    .subunits
                    .iter()
                    .map(|child| json!({"@type": "OrgUnit", "name": child})),
            );
        } else if let Some(unit) = units.first_mut().and_then(Value::as_object_mut) {
            unit.insert("name".into(), json!(name));
        }
        if !name.is_empty() || units.len() > 1 {
            entry.insert("units".into(), Value::Array(units));
        }
    }
    let key = found.map(|(key, _)| key.clone());
    if entry.contains_key("name") || entry.contains_key("units") {
        typed(&mut entry, "Organization");
        match key {
            Some(key) => patch.set("organizations", &key, Value::Object(entry)),
            None => patch.add("organizations", Value::Object(entry)),
        }
    } else if let Some(key) = key {
        patch.remove("organizations", &key);
    }
}

fn merge_date(patch: &mut Patch<'_>, kind: &'static str, date: Option<ContactDate>) {
    let write = |entry: &mut Object| {
        if let Some(date) = date {
            entry.insert("kind".to_owned(), Value::String(kind.to_owned()));
            entry.insert("date".to_owned(), date_value(date));
            typed(entry, "Anniversary");
        }
    };
    merge_one(
        patch,
        "anniversaries",
        &|entry| field(entry, "kind") == Some(kind),
        date.map(|_| &write as &dyn Fn(&mut Object)),
    );
}

fn patch_name(patch: &mut Patch<'_>, wanted: &ContactFields) {
    let held = patch.card.get("name").and_then(Value::as_object);
    let mut name = held.cloned().unwrap_or_default();
    put_text(&mut name, "full", &wanted.name);
    let mut components = match name.remove("components") {
        Some(Value::Array(components)) => components,
        _ => Vec::new(),
    };
    for (kind, text) in [
        ("given", &wanted.given_name),
        ("surname", &wanted.family_name),
    ] {
        let at = components
            .iter()
            .position(|part| part.get("kind").and_then(Value::as_str) == Some(kind));
        let text = text.trim();
        match (at, text.is_empty()) {
            (Some(at), true) => {
                components.remove(at);
            }
            (Some(at), false) => {
                if let Some(Value::Object(part)) = components.get_mut(at) {
                    part.insert("value".to_owned(), Value::String(text.to_owned()));
                }
            }
            (None, false) => components.push(json!({
                "@type": "NameComponent", "kind": kind, "value": text,
            })),
            (None, true) => {}
        }
    }
    if !components.is_empty() {
        name.insert("components".to_owned(), Value::Array(components));
    }
    if name.is_empty() {
        if held.is_some() {
            patch.whole.insert("name".to_owned(), Value::Null);
        }
    } else {
        typed(&mut name, "Name");
        patch.whole.insert("name".to_owned(), Value::Object(name));
    }
}

/// The keys of the set property `prop` of `card` (`keywords`, `members`):
/// those whose value is `true`.
fn set_keys<'a>(card: &'a Object, prop: &str) -> Vec<&'a str> {
    card.get(prop)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, value)| value.as_bool() == Some(true))
        .map(|(key, _)| key.as_str())
        .collect()
}

/// Brings the set `prop` to the keys `wanted`.
fn merge_set(patch: &mut Patch<'_>, prop: &'static str, wanted: &BTreeSet<String>) {
    let held = set_keys(patch.card, prop);
    for key in held.iter().filter(|key| !wanted.contains(**key)) {
        patch.remove(prop, key);
    }
    for key in wanted.iter().filter(|key| !held.contains(&key.as_str())) {
        patch.add_keyed(prop, key.clone(), Value::Bool(true));
    }
}

/// The members of `wanted` whose cards' `uid`s decide what `card` is to list
/// them by, each with whether it lists them now; none when the membership is
/// unchanged. A listed key in another form than [`member_key`]'s is a `uid`
/// somebody wrote; one in that form may be what an earlier FluxMail wrote for
/// any `uid`.
pub(crate) fn members_to_find(card: &Object, wanted: &Card) -> BTreeMap<String, bool> {
    let Some(members) = &wanted.members else {
        return BTreeMap::new();
    };
    let held = set_keys(card, "members");
    let listed: BTreeSet<String> = held
        .iter()
        .map(|key| member_key(key))
        .filter(|key| !key.is_empty())
        .collect();
    if listed == members.iter().cloned().collect() {
        return BTreeMap::new();
    }
    members
        .iter()
        .filter_map(|member| {
            let is_listed = listed.contains(member);
            (!is_listed || held.contains(&member.as_str())).then(|| (member.clone(), is_listed))
        })
        .collect()
}

/// Brings `members` to `wanted` ([`member_key`]s), each listed by the `uid`
/// of its card (RFC 9553 §2.1.6), which `uids` has by member key. A member
/// without one there stays as the card lists it; one the card does not list
/// is left out, for the caller to report.
fn merge_members(patch: &mut Patch<'_>, wanted: &BTreeSet<&str>, uids: &BTreeMap<String, String>) {
    let held = set_keys(patch.card, "members");
    for key in &held {
        let member = member_key(key);
        if !wanted.contains(member.as_str()) || uids.get(&member).is_some_and(|uid| uid != key) {
            patch.remove("members", key);
        }
    }
    for uid in wanted.iter().filter_map(|member| uids.get(*member)) {
        if !held.contains(&uid.as_str()) {
            patch.add_keyed("members", uid.clone(), Value::Bool(true));
        }
    }
}

/// Whether the given and family name of `fields` are what the engine's
/// vCard writer makes of its name alone.
fn splits_as_guessed(fields: &ContactFields) -> bool {
    let plain = ContactFields {
        name: fields.name.clone(),
        ..ContactFields::default()
    };
    let guess = VCard::new("-", &plain, 0).fields();
    guess.given_name == fields.given_name && guess.family_name == fields.family_name
}

/// The patch that brings `card` to what `wanted` says, changing only what
/// differs from what `card` reads as. Empty when nothing does. `uids` has the
/// `uid`s of the members [`members_to_find`] names.
pub(crate) fn patch(card: &Object, wanted: &Card, uids: &BTreeMap<String, String>) -> Object {
    let was = read(card, "");
    // Of a group the address book keeps the name and the members alone: the
    // rest of the card is not in the vCard it edits, and stays as it is.
    let group = (was.members.is_some() && wanted.members.is_some()).then(|| Card {
        fields: ContactFields {
            name: wanted.fields.name.clone(),
            ..was.fields.clone()
        },
        ..wanted.clone()
    });
    // The engine writes a vCard `N` of its own guess when it knows only the
    // name; that guess is not an edit of the structured name.
    let unguessed = (was.fields.given_name.is_empty()
        && was.fields.family_name.is_empty()
        && was.fields.name == wanted.fields.name
        && splits_as_guessed(&wanted.fields))
    .then(|| {
        let mut plain = wanted.clone();
        plain.fields.given_name.clear();
        plain.fields.family_name.clear();
        plain
    });
    let wanted = group.as_ref().or(unguessed.as_ref()).unwrap_or(wanted);
    let (was, now) = (&was, wanted);
    let (old, new) = (&was.fields, &wanted.fields);
    let mut patch = Patch::new(card);
    if (&old.name, &old.given_name, &old.family_name)
        != (&new.name, &new.given_name, &new.family_name)
    {
        patch_name(&mut patch, new);
    }
    if old.nickname != new.nickname {
        merge_text(
            &mut patch,
            "nicknames",
            "name",
            "Nickname",
            &new.nickname,
            &|entry| field(entry, "name").is_some(),
        );
    }
    merge_organization(&mut patch, old, wanted);
    if old.title != new.title {
        merge_text(
            &mut patch,
            "titles",
            "name",
            "Title",
            &new.title,
            &|entry| field(entry, "name").is_some() && is_title(entry),
        );
    }
    if old.notes != new.notes {
        merge_text(&mut patch, "notes", "note", "Note", &new.notes, &|entry| {
            field(entry, "note").is_some()
        });
    }
    if old.emails != new.emails {
        merge_list(
            &mut patch,
            "emails",
            |entry| {
                Some(ContactEmail {
                    address: field(entry, "address")?.to_owned(),
                    label: label_of(entry, false),
                })
            },
            &new.emails,
            |email, entry| {
                put_text(entry, "address", &email.address);
                set_label(entry, email.label.as_deref(), false);
                typed(entry, "EmailAddress");
            },
        );
    }
    if old.phones != new.phones {
        merge_list(
            &mut patch,
            "phones",
            |entry| {
                Some(ContactPhone {
                    number: field(entry, "number")?.to_owned(),
                    label: label_of(entry, true),
                })
            },
            &new.phones,
            |phone, entry| {
                put_text(entry, "number", &phone.number);
                set_label(entry, phone.label.as_deref(), true);
                typed(entry, "Phone");
            },
        );
    }
    if old.addresses != new.addresses {
        merge_list(
            &mut patch,
            "addresses",
            address_of,
            &new.addresses,
            write_address,
        );
    }
    if old.urls != new.urls {
        merge_list(
            &mut patch,
            "links",
            |entry| {
                Some(ContactUrl {
                    url: field(entry, "uri")?.to_owned(),
                    label: label_of(entry, false),
                })
            },
            &new.urls,
            |url, entry| {
                put_text(entry, "uri", &url.url);
                set_label(entry, url.label.as_deref(), false);
                typed(entry, "Link");
            },
        );
    }
    if old.birthday != new.birthday {
        merge_date(&mut patch, "birth", new.birthday);
    }
    if old.anniversary != new.anniversary {
        merge_date(&mut patch, "wedding", new.anniversary);
    }
    if old.photo != new.photo {
        let write = |entry: &mut Object| {
            if let Some(photo) = &new.photo {
                entry.insert("kind".to_owned(), json!("photo"));
                entry.insert(
                    "uri".to_owned(),
                    Value::String(format!(
                        "data:{};base64,{}",
                        photo.media_type,
                        STANDARD.encode(&photo.data.0)
                    )),
                );
                entry.insert("mediaType".to_owned(), json!(photo.media_type));
                entry.remove("blobId");
                typed(entry, "Media");
            }
        };
        merge_one(
            &mut patch,
            "media",
            &|entry| {
                field(entry, "kind") == Some("photo")
                    && field(entry, "uri").is_some_and(|uri| uri.starts_with("data:"))
            },
            new.photo.as_ref().map(|_| &write as &dyn Fn(&mut Object)),
        );
    }
    let tags_of = |fields: &ContactFields| -> BTreeSet<String> {
        fields.categories.iter().cloned().collect()
    };
    if tags_of(old) != tags_of(new) {
        merge_set(&mut patch, "keywords", &tags_of(new));
    }
    if let (Some(was), Some(now)) = (&was.members, &now.members) {
        let was: BTreeSet<&str> = was.iter().map(String::as_str).collect();
        let now: BTreeSet<&str> = now.iter().map(String::as_str).collect();
        if was != now {
            merge_members(&mut patch, &now, uids);
        }
    }
    patch.finish()
}

/// A new card for `wanted` in the address book `book`; `uids` as for
/// [`patch`].
pub(crate) fn create(wanted: &Card, book: &str, uids: &BTreeMap<String, String>) -> Object {
    let mut card = Object::new();
    card.insert("@type".to_owned(), json!("Card"));
    card.insert("version".to_owned(), json!("1.0"));
    card.insert("uid".to_owned(), Value::String(wanted.uid.clone()));
    card.insert("addressBookIds".to_owned(), json!({ book: true }));
    if wanted.members.is_some() {
        card.insert("kind".to_owned(), json!("group"));
    }
    // A card with none of the properties takes each whole.
    for (prop, value) in patch(&card, wanted, uids) {
        card.insert(prop, value);
    }
    card
}

#[cfg(test)]
mod tests;
