//! A Graph `contact` as the fields the engine keeps, and the other way
//! round: what to write so that a contact holds `fields`, merged into what
//! Graph has, so that everything the engine does not model (the middle
//! name, the manager, IM addresses, `fileAs`, ...) stays.
//!
//! Both sides are brought to one shape, a [`Form`] of the properties that
//! are modeled, and only the properties whose value differs are written.
//!
//! What Graph cannot hold is not written, and a contact that has it keeps
//! what it has:
//!
//! - **Labels** of email addresses and web pages: an address has a name and
//!   an address, and the only page is `businessHomePage` (read as `work`).
//! - **Phone numbers** are `mobilePhone` (`cell`), `businessPhones` (`work`)
//!   and `homePhones` (`home`): one mobile number and two of each other
//!   kind. A number labeled `cell` after the first, or with any label but
//!   `home`, goes with the business numbers; what does not fit is left out.
//!   Exchange keeps three email addresses at the most, so a fourth is left
//!   out.
//! - **Postal addresses** are `homeAddress`, `businessAddress` and
//!   `otherAddress`, one each, without a PO box or an extended part (both
//!   join the street, one per line). An address labeled `home` or `work`
//!   goes to its own, any other to `otherAddress`; one that finds its place
//!   taken goes to a free one.
//! - **The birthday** has a year: Graph has no date without one, so a
//!   birthday the engine holds without a year is not written. It is read as
//!   the calendar day (UTC) of the timestamp.
//! - **The anniversary** is not a property of a Graph contact.
//! - **A picture** can be set and not removed (the API has no way to delete
//!   a contact's photo).

use fluxmail_engine::vcard::VCard;
use fluxmail_proto::{
    ContactAddress, ContactDate, ContactEmail, ContactFields, ContactPhone, ContactPhoto,
    ContactUrl,
};
use serde_json::{Map, Value, json};

use crate::stamp;

/// How many email addresses Exchange keeps for a contact.
const MAX_EMAILS: usize = 3;
/// How many business numbers, and how many home numbers, a contact has.
const MAX_PHONES: usize = 2;

/// A `physicalAddress`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Place {
    street: String,
    city: String,
    state: String,
    country: String,
    postal_code: String,
}

impl Place {
    fn read(value: Option<&Value>) -> Self {
        let part = |key: &str| clean(value.and_then(|place| place.get(key)));
        Self {
            street: part("street"),
            city: part("city"),
            state: part("state"),
            country: part("countryOrRegion"),
            postal_code: part("postalCode"),
        }
    }

    fn of(address: &ContactAddress) -> Self {
        let street: Vec<&str> = [&address.street, &address.extended, &address.po_box]
            .into_iter()
            .map(|line| line.trim())
            .filter(|line| !line.is_empty())
            .collect();
        Self {
            street: street.join("\n"),
            city: address.locality.trim().to_owned(),
            state: address.region.trim().to_owned(),
            country: address.country.trim().to_owned(),
            postal_code: address.postal_code.trim().to_owned(),
        }
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The `physicalAddress` that holds exactly this: the parts it has.
    fn write(&self) -> Value {
        let mut object = Map::new();
        for (key, part) in [
            ("street", &self.street),
            ("city", &self.city),
            ("state", &self.state),
            ("countryOrRegion", &self.country),
            ("postalCode", &self.postal_code),
        ] {
            if !part.is_empty() {
                object.insert(key.to_owned(), json!(part));
            }
        }
        Value::Object(object)
    }
}

/// The properties of a contact the engine models, in the shape Graph keeps
/// them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Form {
    name: String,
    given: String,
    family: String,
    nickname: String,
    company: String,
    department: String,
    title: String,
    notes: String,
    page: String,
    emails: Vec<String>,
    business_phones: Vec<String>,
    home_phones: Vec<String>,
    mobile: String,
    home_address: Place,
    business_address: Place,
    other_address: Place,
    birthday: Option<ContactDate>,
    categories: Vec<String>,
}

/// The text of a JSON string, trimmed; empty for anything else.
fn clean(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .map(|text| text.trim().to_owned())
        .unwrap_or_default()
}

/// The non-empty strings of a JSON array, trimmed.
fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|entry| clean(Some(entry)))
        .filter(|text| !text.is_empty())
        .collect()
}

/// `text` without the carriage returns of Windows line breaks, trimmed.
fn notes_of(text: &str) -> String {
    text.replace("\r\n", "\n").trim().to_owned()
}

/// The day of an ISO 8601 timestamp (`1990-05-17T00:00:00Z`).
fn date_of(timestamp: &str) -> Option<ContactDate> {
    let mut parts = timestamp.get(..10)?.splitn(3, '-');
    let date = ContactDate {
        year: Some(parts.next()?.parse().ok()?),
        month: parts.next()?.parse().ok()?,
        day: parts.next()?.parse().ok()?,
    };
    date.is_valid().then_some(date)
}

/// Whether the given and family name of `fields` are what the engine's vCard
/// writer makes of its name alone.
fn splits_as_guessed(fields: &ContactFields) -> bool {
    let plain = ContactFields {
        name: fields.name.clone(),
        ..ContactFields::default()
    };
    let guess = VCard::new("-", &plain, 0).fields();
    guess.given_name == fields.given_name && guess.family_name == fields.family_name
}

/// `list` without its empty entries and repeats, in order.
fn distinct(list: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    for entry in list {
        if !entry.is_empty() && !kept.contains(&entry) {
            kept.push(entry);
        }
    }
    kept
}

impl Form {
    /// What `contact` holds.
    fn read(contact: &Value) -> Self {
        let text = |key: &str| clean(contact.get(key));
        let given = text("givenName");
        let family = text("surname");
        let mut name = text("displayName");
        if name.is_empty() {
            name = [given.as_str(), family.as_str()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
        }
        Self {
            name,
            given,
            family,
            nickname: text("nickName"),
            company: text("companyName"),
            department: text("department"),
            title: text("jobTitle"),
            notes: notes_of(&text("personalNotes")),
            page: text("businessHomePage"),
            emails: distinct(
                contact
                    .get("emailAddresses")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|entry| clean(entry.get("address"))),
            ),
            business_phones: distinct(strings(contact.get("businessPhones"))),
            home_phones: distinct(strings(contact.get("homePhones"))),
            mobile: text("mobilePhone"),
            home_address: Place::read(contact.get("homeAddress")),
            business_address: Place::read(contact.get("businessAddress")),
            other_address: Place::read(contact.get("otherAddress")),
            birthday: contact
                .get("birthday")
                .and_then(Value::as_str)
                .and_then(date_of),
            categories: distinct(strings(contact.get("categories"))),
        }
    }

    /// What Graph can hold of `fields`, given what the contact holds now
    /// (`have`): where `fields` says something Graph cannot hold, the
    /// contact keeps what it has.
    fn wanted(fields: &ContactFields, have: &Self) -> Self {
        let mut given = fields.given_name.trim().to_owned();
        let mut family = fields.family_name.trim().to_owned();
        let mut name = fields.name.trim().to_owned();
        // The engine writes a vCard `N` of its own guess when it knows only
        // the name; that guess is no edit of the structured name.
        if have.given.is_empty() && have.family.is_empty() && splits_as_guessed(fields) {
            given.clear();
            family.clear();
        }
        if name.is_empty() {
            name = [given.as_str(), family.as_str()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
        }

        let mut mobile = String::new();
        let mut business_phones = Vec::new();
        let mut home_phones = Vec::new();
        for phone in &fields.phones {
            let number = phone.number.trim().to_owned();
            if number.is_empty() {
                continue;
            }
            let label = phone
                .label
                .as_deref()
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            match label.as_str() {
                "cell" | "mobile" | "iphone" if mobile.is_empty() => mobile = number,
                "home" => home_phones.push(number),
                _ => business_phones.push(number),
            }
        }
        business_phones = distinct(business_phones);
        home_phones = distinct(home_phones);
        business_phones.truncate(MAX_PHONES);
        home_phones.truncate(MAX_PHONES);

        let mut places: [Option<Place>; 3] = [None, None, None];
        // 0 home, 1 business, 2 other.
        for address in &fields.addresses {
            let place = Place::of(address);
            if place.is_empty() {
                continue;
            }
            let wanted = match address
                .label
                .as_deref()
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("home") => 0,
                Some("work") => 1,
                _ => 2,
            };
            let slot = [wanted, 2, 0, 1]
                .into_iter()
                .find(|slot| places.get(*slot).is_some_and(Option::is_none));
            if let Some(slot) = slot.and_then(|slot| places.get_mut(slot)) {
                *slot = Some(place);
            }
        }
        let [home_address, business_address, other_address] = places.map(Option::unwrap_or_default);

        let mut emails = distinct(
            fields
                .emails
                .iter()
                .map(|email| email.address.trim().to_owned()),
        );
        emails.truncate(MAX_EMAILS);

        Self {
            name,
            given,
            family,
            nickname: fields.nickname.trim().to_owned(),
            company: fields.organization.trim().to_owned(),
            department: fields
                .department
                .as_deref()
                .unwrap_or(&have.department)
                .trim()
                .to_owned(),
            title: fields.title.trim().to_owned(),
            notes: notes_of(&fields.notes),
            page: fields
                .urls
                .iter()
                .map(|url| url.url.trim())
                .find(|url| !url.is_empty())
                .unwrap_or_default()
                .to_owned(),
            emails,
            business_phones,
            home_phones,
            mobile,
            home_address,
            business_address,
            other_address,
            birthday: match fields.birthday {
                Some(date) if date.year.is_some() => Some(date),
                // Graph has no birthday without a year.
                Some(_) => have.birthday,
                None => None,
            },
            categories: distinct(
                fields
                    .categories
                    .iter()
                    .map(|category| category.trim().to_owned()),
            ),
        }
    }

    /// The fields of the engine this stands for, with the contact's
    /// `photo`.
    fn fields(&self, photo: Option<ContactPhoto>) -> ContactFields {
        let mut phones = Vec::new();
        for (numbers, label) in [
            (std::slice::from_ref(&self.mobile), "cell"),
            (self.business_phones.as_slice(), "work"),
            (self.home_phones.as_slice(), "home"),
        ] {
            phones.extend(
                numbers
                    .iter()
                    .filter(|number| !number.is_empty())
                    .map(|number| ContactPhone {
                        number: number.clone(),
                        label: Some(label.to_owned()),
                    }),
            );
        }
        let addresses = [
            (&self.home_address, "home"),
            (&self.business_address, "work"),
            (&self.other_address, "other"),
        ]
        .into_iter()
        .filter(|(place, _)| !place.is_empty())
        .map(|(place, label)| ContactAddress {
            label: Some(label.to_owned()),
            street: place.street.clone(),
            locality: place.city.clone(),
            region: place.state.clone(),
            postal_code: place.postal_code.clone(),
            country: place.country.clone(),
            ..ContactAddress::default()
        })
        .collect();
        ContactFields {
            name: self.name.clone(),
            emails: self
                .emails
                .iter()
                .map(|address| ContactEmail {
                    address: address.clone(),
                    label: None,
                })
                .collect(),
            phones,
            organization: self.company.clone(),
            department: (!self.department.is_empty()).then(|| self.department.clone()),
            notes: self.notes.clone(),
            given_name: self.given.clone(),
            family_name: self.family.clone(),
            nickname: self.nickname.clone(),
            title: self.title.clone(),
            addresses,
            birthday: self.birthday,
            anniversary: None,
            urls: if self.page.is_empty() {
                Vec::new()
            } else {
                vec![ContactUrl {
                    url: self.page.clone(),
                    label: Some("work".to_owned()),
                }]
            },
            photo,
            categories: self.categories.clone(),
        }
    }
}

/// The fields of the engine that `contact` holds, with its `photo`.
pub(super) fn fields_of(contact: &Value, photo: Option<ContactPhoto>) -> ContactFields {
    Form::read(contact).fields(photo)
}

/// When `contact` was last changed, in Unix seconds (0 when it does not
/// say).
pub(super) fn updated(contact: &Value) -> i64 {
    contact
        .get("lastModifiedDateTime")
        .and_then(Value::as_str)
        .and_then(stamp::parse)
        .unwrap_or_default()
}

/// The version of `contact`: its `changeKey`, else the tag of its
/// `@odata.etag` (`W/"…"`).
pub(super) fn etag_of(contact: &Value) -> Option<String> {
    let key = clean(contact.get("changeKey"));
    if !key.is_empty() {
        return Some(key);
    }
    let tag = contact.get("@odata.etag")?.as_str()?;
    let tag = tag.strip_prefix("W/").unwrap_or(tag).trim_matches('"');
    (!tag.is_empty()).then(|| tag.to_owned())
}

/// A property that holds `text`, or nothing.
fn text_value(text: &str) -> Value {
    if text.is_empty() {
        Value::Null
    } else {
        json!(text)
    }
}

/// The properties to write to bring `current` (a contact as Graph has it,
/// `{}` for a contact to make) to what `fields` says: those whose value
/// differs, each with its whole new value. Empty when nothing does.
pub(super) fn patch(current: &Value, fields: &ContactFields) -> Map<String, Value> {
    let have = Form::read(current);
    let want = Form::wanted(fields, &have);
    let mut body = Map::new();
    let mut set = |key: &str, changed: bool, value: &dyn Fn() -> Value| {
        if changed {
            body.insert(key.to_owned(), value());
        }
    };

    // Graph may build the display name anew when the given or family name
    // changes, so the one wanted goes along whenever either does.
    let renamed = have.given != want.given || have.family != want.family;
    if (renamed || have.name != want.name) && !want.name.is_empty() {
        set("displayName", true, &|| json!(want.name));
    }
    set("givenName", have.given != want.given, &|| {
        text_value(&want.given)
    });
    set("surname", have.family != want.family, &|| {
        text_value(&want.family)
    });
    set("nickName", have.nickname != want.nickname, &|| {
        text_value(&want.nickname)
    });
    set("companyName", have.company != want.company, &|| {
        text_value(&want.company)
    });
    set("department", have.department != want.department, &|| {
        text_value(&want.department)
    });
    set("jobTitle", have.title != want.title, &|| {
        text_value(&want.title)
    });
    set("personalNotes", have.notes != want.notes, &|| {
        text_value(&want.notes)
    });
    set("businessHomePage", have.page != want.page, &|| {
        text_value(&want.page)
    });
    set("emailAddresses", have.emails != want.emails, &|| {
        let held = current.get("emailAddresses").and_then(Value::as_array);
        let entries: Vec<Value> = want
            .emails
            .iter()
            .map(|address| {
                held.into_iter()
                    .flatten()
                    .find(|entry| clean(entry.get("address")) == *address)
                    .cloned()
                    .unwrap_or_else(|| {
                        let name = if want.name.is_empty() {
                            address
                        } else {
                            &want.name
                        };
                        json!({ "name": name, "address": address })
                    })
            })
            .collect();
        Value::Array(entries)
    });
    set(
        "businessPhones",
        have.business_phones != want.business_phones,
        &|| json!(want.business_phones),
    );
    set("homePhones", have.home_phones != want.home_phones, &|| {
        json!(want.home_phones)
    });
    set("mobilePhone", have.mobile != want.mobile, &|| {
        text_value(&want.mobile)
    });
    set(
        "homeAddress",
        have.home_address != want.home_address,
        &|| want.home_address.write(),
    );
    set(
        "businessAddress",
        have.business_address != want.business_address,
        &|| want.business_address.write(),
    );
    set(
        "otherAddress",
        have.other_address != want.other_address,
        &|| want.other_address.write(),
    );
    set(
        "birthday",
        have.birthday != want.birthday,
        &|| match want.birthday {
            Some(ContactDate {
                year: Some(year),
                month,
                day,
            }) => json!(format!("{year:04}-{month:02}-{day:02}T00:00:00Z")),
            _ => Value::Null,
        },
    );
    set("categories", have.categories != want.categories, &|| {
        json!(want.categories)
    });
    body
}
