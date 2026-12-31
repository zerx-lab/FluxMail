//! A People API `Person` as the fields the engine keeps, and the other way:
//! what to write so a contact holds `fields`, merged into the person the
//! server has. What the engine does not model (a middle name,
//! the phone type `homeFax`, the group memberships) stays as the server has
//! it.

use fluxmail_proto::{
    ContactAddress, ContactDate, ContactEmail, ContactFields, ContactPhone, ContactPhoto,
    ContactUrl,
};
use serde_json::{Map, Value};

/// The person fields asked for on every read. A sync token is only good
/// for the fields it was issued with, so they never change.
pub(super) const PERSON_FIELDS: &str = "names,nicknames,emailAddresses,phoneNumbers,addresses,birthdays,events,urls,organizations,biographies,photos,memberships";

/// The text of `key`, trimmed; empty when there is none.
fn text<'a>(item: &'a Value, key: &str) -> &'a str {
    item.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
}

/// The list at `key`.
fn items<'a>(person: &'a Value, key: &str) -> &'a [Value] {
    person
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
}

/// What the entry is for: its `type`, lowercase.
fn label(item: &Value) -> Option<String> {
    let kind = text(item, "type");
    (!kind.is_empty()).then(|| kind.to_lowercase())
}

fn email(item: &Value) -> Option<ContactEmail> {
    let address = text(item, "value");
    (!address.is_empty()).then(|| ContactEmail {
        address: address.to_owned(),
        label: label(item),
    })
}

/// vCard's names for Google's phone types: `mobile` is `cell`, the three
/// kinds of fax are one.
fn phone(item: &Value) -> Option<ContactPhone> {
    let number = text(item, "value");
    (!number.is_empty()).then(|| ContactPhone {
        number: number.to_owned(),
        label: label(item).map(|kind| match kind.as_str() {
            "mobile" => "cell".to_owned(),
            "homefax" | "workfax" | "otherfax" => "fax".to_owned(),
            _ => kind,
        }),
    })
}

fn phone_type(label: &str) -> &str {
    match label {
        "cell" => "mobile",
        "fax" => "otherFax",
        other => other,
    }
}

fn url(item: &Value) -> Option<ContactUrl> {
    let address = text(item, "value");
    (!address.is_empty()).then(|| ContactUrl {
        url: address.to_owned(),
        label: label(item),
    })
}

fn address(item: &Value) -> Option<ContactAddress> {
    let found = ContactAddress {
        label: label(item),
        po_box: text(item, "poBox").to_owned(),
        extended: text(item, "extendedAddress").to_owned(),
        street: text(item, "streetAddress").to_owned(),
        locality: text(item, "city").to_owned(),
        region: text(item, "region").to_owned(),
        postal_code: text(item, "postalCode").to_owned(),
        country: text(item, "country").to_owned(),
    };
    (!found.is_empty()).then_some(found)
}

/// The `date` of a birthday or an event; `None` for text that is no date.
fn date(item: &Value) -> Option<ContactDate> {
    let date = item.get("date")?;
    let part = |key: &str| date.get(key).and_then(Value::as_u64);
    let found = ContactDate {
        year: part("year")
            .and_then(|year| u16::try_from(year).ok())
            .filter(|year| *year != 0),
        month: u8::try_from(part("month")?).ok()?,
        day: u8::try_from(part("day")?).ok()?,
    };
    found.is_valid().then_some(found)
}

fn is_anniversary(item: &Value) -> bool {
    text(item, "type").eq_ignore_ascii_case("anniversary")
}

/// The person's picture, unless it is the one Google shows for everybody.
pub(super) fn photo_url(person: &Value) -> Option<&str> {
    items(person, "photos")
        .iter()
        .filter(|photo| photo.get("default").and_then(Value::as_bool) != Some(true))
        .map(|photo| text(photo, "url"))
        .find(|url| !url.is_empty())
}

/// The fields of `person`; `photo` is the picture its `photos` link to.
/// Categories are not here: Google's labels are contact groups, which are
/// cards of their own.
pub(super) fn fields_of(person: &Value, photo: Option<ContactPhoto>) -> ContactFields {
    let name = items(person, "names").first();
    let organization = items(person, "organizations").first();
    let of = |item: Option<&Value>, key: &str| {
        item.map(|item| text(item, key).to_owned())
            .unwrap_or_default()
    };
    ContactFields {
        name: of(name, "displayName"),
        emails: items(person, "emailAddresses")
            .iter()
            .filter_map(email)
            .collect(),
        phones: items(person, "phoneNumbers")
            .iter()
            .filter_map(phone)
            .collect(),
        organization: of(organization, "name"),
        department: organization
            .map(|item| text(item, "department").to_owned())
            .filter(|unit| !unit.is_empty()),
        notes: items(person, "biographies")
            .first()
            .and_then(|note| note.get("value"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim_end()
            .to_owned(),
        given_name: of(name, "givenName"),
        family_name: of(name, "familyName"),
        nickname: of(items(person, "nicknames").first(), "value"),
        title: of(organization, "title"),
        addresses: items(person, "addresses")
            .iter()
            .filter_map(address)
            .collect(),
        birthday: items(person, "birthdays").iter().find_map(date),
        anniversary: items(person, "events")
            .iter()
            .filter(|event| is_anniversary(event))
            .find_map(date),
        urls: items(person, "urls").iter().filter_map(url).collect(),
        photo,
        categories: Vec::new(),
    }
}

/// When the contact was last changed, in seconds since the epoch; 0 when
/// Google does not say.
pub(super) fn updated(person: &Value) -> i64 {
    person
        .pointer("/metadata/sources")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|source| source.get("updateTime")?.as_str())
        .and_then(seconds)
        .unwrap_or_default()
}

/// Seconds since the epoch of an RFC 3339 time in UTC (`…T08:30:00.5Z`),
/// the form Google writes them in.
pub(super) fn seconds(text: &str) -> Option<i64> {
    let (date, clock) = text.split_once('T')?;
    let clock = clock.strip_suffix('Z')?.split('.').next()?;
    let mut date = date.splitn(3, '-').map(|part| part.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let mut clock = clock.splitn(3, ':').map(|part| part.parse::<i64>().ok());
    let (hour, minute, second) = (clock.next()??, clock.next()??, clock.next()??);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Days from a civil date (Howard Hinnant's algorithm).
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

// ------------------------------------------------------------------ writing

/// The properties to send, and the `updatePersonFields` naming them.
#[derive(Default)]
pub(super) struct Patch {
    pub(super) body: Map<String, Value>,
    pub(super) mask: Vec<&'static str>,
}

impl Patch {
    fn set(&mut self, key: &'static str, list: Vec<Value>) {
        self.body.insert(key.to_owned(), Value::Array(list));
        self.mask.push(key);
    }

    /// Replaces the first entry of the list at `key`, as `first` says, and
    /// keeps the others.
    fn set_first(&mut self, current: &Value, key: &'static str, first: Option<Map<String, Value>>) {
        let list = first
            .map(Value::Object)
            .into_iter()
            .chain(items(current, key).iter().skip(1).map(kept))
            .collect();
        self.set(key, list);
    }
}

/// `item` as it is written back: Google ignores what it computes itself
/// (`metadata`), so that stays out.
fn kept(item: &Value) -> Value {
    let mut item = item.clone();
    if let Some(object) = item.as_object_mut() {
        object.remove("metadata");
    }
    item
}

/// The object an entry that replaces the first of `key` starts from: the
/// one the server has, so what is not modelled stays.
fn first_of(current: &Value, key: &str) -> Map<String, Value> {
    match kept(items(current, key).first().unwrap_or(&Value::Null)) {
        Value::Object(object) => object,
        _ => Map::new(),
    }
}

fn put(object: &mut Map<String, Value>, key: &str, value: &str) {
    if value.is_empty() {
        object.remove(key);
    } else {
        object.insert(key.to_owned(), Value::String(value.to_owned()));
    }
}

fn typed(value_key: &str, value: &str, kind: Option<&str>) -> Value {
    let mut object = Map::new();
    put(&mut object, value_key, value);
    if let Some(kind) = kind {
        put(&mut object, "type", kind);
    }
    Value::Object(object)
}

fn date_json(date: ContactDate) -> Value {
    let mut object = Map::new();
    if let Some(year) = date.year {
        object.insert("year".to_owned(), year.into());
    }
    object.insert("month".to_owned(), date.month.into());
    object.insert("day".to_owned(), date.day.into());
    Value::Object(object)
}

/// Reads an entry of a list as the engine models it.
type Read<T> = fn(&Value) -> Option<T>;
/// Writes an entry the engine models as one of a list.
type Write<T> = fn(&T) -> Value;

/// A list the engine models whole (every entry of it is one it can read):
/// when it differs from what `current` holds, the entries to write, each
/// the server's own where that has an equal entry.
fn replace<T: PartialEq>(
    patch: &mut Patch,
    current: &Value,
    key: &'static str,
    (held, wanted): (&[T], &[T]),
    (read, write): (Read<T>, Write<T>),
) {
    if held == wanted {
        return;
    }
    let mut pool: Vec<Option<&Value>> = items(current, key).iter().map(Some).collect();
    let list = wanted
        .iter()
        .map(|entry| {
            let found = pool
                .iter_mut()
                .find(|slot| slot.is_some_and(|item| read(item).as_ref() == Some(entry)))
                .and_then(Option::take);
            found.map_or_else(|| write(entry), kept)
        })
        .collect();
    patch.set(key, list);
}

/// What to write so the person `current` (`{}` for a new contact) holds
/// `wanted`: only what differs from what it holds.
pub(super) fn patch(current: &Value, wanted: &ContactFields) -> Patch {
    let held = fields_of(current, None);
    let mut patch = Patch::default();

    if (&wanted.given_name, &wanted.family_name, &wanted.name)
        != (&held.given_name, &held.family_name, &held.name)
    {
        let parts = !wanted.given_name.is_empty() || !wanted.family_name.is_empty();
        let first = (parts || !wanted.name.is_empty()).then(|| {
            let mut name = first_of(current, "names");
            for computed in ["displayName", "displayNameLastFirst", "unstructuredName"] {
                name.remove(computed);
            }
            put(&mut name, "givenName", &wanted.given_name);
            put(&mut name, "familyName", &wanted.family_name);
            if !parts {
                put(&mut name, "unstructuredName", &wanted.name);
            }
            name
        });
        patch.set_first(current, "names", first);
    }
    if wanted.nickname != held.nickname {
        let first = (!wanted.nickname.is_empty()).then(|| {
            let mut nickname = first_of(current, "nicknames");
            put(&mut nickname, "value", &wanted.nickname);
            nickname
        });
        patch.set_first(current, "nicknames", first);
    }
    replace(
        &mut patch,
        current,
        "emailAddresses",
        (&held.emails, &wanted.emails),
        (email, |entry| {
            typed("value", &entry.address, entry.label.as_deref())
        }),
    );
    replace(
        &mut patch,
        current,
        "phoneNumbers",
        (&held.phones, &wanted.phones),
        (phone, |entry| {
            typed(
                "value",
                &entry.number,
                entry.label.as_deref().map(phone_type),
            )
        }),
    );
    replace(
        &mut patch,
        current,
        "addresses",
        (&held.addresses, &wanted.addresses),
        (address, |entry| {
            let mut object = Map::new();
            for (key, value) in [
                ("poBox", &entry.po_box),
                ("extendedAddress", &entry.extended),
                ("streetAddress", &entry.street),
                ("city", &entry.locality),
                ("region", &entry.region),
                ("postalCode", &entry.postal_code),
                ("country", &entry.country),
            ] {
                put(&mut object, key, value);
            }
            if let Some(kind) = &entry.label {
                put(&mut object, "type", kind);
            }
            Value::Object(object)
        }),
    );
    replace(
        &mut patch,
        current,
        "urls",
        (&held.urls, &wanted.urls),
        (url, |entry| {
            typed("value", &entry.url, entry.label.as_deref())
        }),
    );
    let changed_unit = wanted
        .department
        .as_deref()
        .is_some_and(|unit| unit != held.department.as_deref().unwrap_or_default());
    if changed_unit || (&wanted.organization, &wanted.title) != (&held.organization, &held.title) {
        let mut organization = first_of(current, "organizations");
        put(&mut organization, "name", &wanted.organization);
        put(&mut organization, "title", &wanted.title);
        if let Some(unit) = &wanted.department {
            put(&mut organization, "department", unit);
        }
        patch.set_first(
            current,
            "organizations",
            (!organization.is_empty()).then_some(organization),
        );
    }
    if wanted.notes != held.notes {
        let first = (!wanted.notes.is_empty()).then(|| {
            let mut note = first_of(current, "biographies");
            put(&mut note, "value", &wanted.notes);
            note.entry("contentType")
                .or_insert_with(|| Value::String("TEXT_PLAIN".to_owned()));
            note
        });
        patch.set_first(current, "biographies", first);
    }
    if wanted.birthday != held.birthday {
        let list = wanted
            .birthday
            .map(|birthday| {
                let mut object = Map::new();
                object.insert("date".to_owned(), date_json(birthday));
                Value::Object(object)
            })
            .into_iter()
            .collect();
        patch.set("birthdays", list);
    }
    if wanted.anniversary != held.anniversary {
        let anniversary = wanted.anniversary.map(|anniversary| {
            let mut object = Map::new();
            object.insert("date".to_owned(), date_json(anniversary));
            object.insert("type".to_owned(), Value::String("anniversary".to_owned()));
            Value::Object(object)
        });
        let list = items(current, "events")
            .iter()
            .filter(|event| !is_anniversary(event))
            .map(kept)
            .chain(anniversary)
            .collect();
        patch.set("events", list);
    }
    patch
}
