//! vCard 2.1, 3.0 and 4.0 (RFC 2426, RFC 6350): reading cards into the
//! fields the address book keeps, writing cards, and editing a card without
//! losing the properties the address book does not model (vendor
//! extensions, a photo that is only a link).
//!
//! Content lines are unfolded on read and folded at 75 octets on write; text
//! values are escaped as RFC 6350 §3.4 says and parameter values as RFC 6868
//! says. A version 2.1 card (quoted-printable text with a `CHARSET`, base64
//! photos, bare parameters, soft line breaks) is read into the 3.0 form and
//! is written as 3.0; a new card is 4.0.
//!
//! A group is a card with `KIND:group` and `MEMBER` lines (RFC 6350), or
//! Apple's `X-ADDRESSBOOKSERVER-KIND:group` and
//! `X-ADDRESSBOOKSERVER-MEMBER`. A member is named by the `UID` of its
//! card, as a `urn:uuid:` URI or bare; [`member_key`] makes the two the
//! same.

use base64::Engine as _;
use base64::alphabet;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use fluxmail_proto::{
    Bytes, ContactAddress, ContactDate, ContactEmail, ContactFields, ContactPhone, ContactPhoto,
    ContactUrl,
};
use mail_parser::Charset;

/// Base64 as photos in the wild have it: padded or not.
const LENIENT: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// The `TYPE`s of an `ADR` every address has.
const ADDRESS_DEFAULTS: [&str; 5] = ["pref", "postal", "parcel", "dom", "intl"];

/// The longest physical line, in octets, without its line break.
const FOLD_AT: usize = 75;

/// Why text is not vCard.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VCardError {
    #[error("line {line} is not a vCard property")]
    Malformed { line: usize },
    #[error("the card that starts at line {line} never ends")]
    Unterminated { line: usize },
    #[error("line {line} ends a card that never started")]
    Stray { line: usize },
}

/// One parameter of a property: `TYPE=work,voice` is `TYPE` with two values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Param {
    /// Uppercase.
    pub name: String,
    pub values: Vec<String>,
}

/// One content line of a card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Property {
    /// The group (`item1` in `item1.EMAIL`), as written.
    pub group: Option<String>,
    /// Uppercase.
    pub name: String,
    pub params: Vec<Param>,
    /// The value as written, still escaped.
    pub value: String,
}

impl Property {
    fn new(name: &str, value: String) -> Self {
        Self {
            group: None,
            name: name.to_owned(),
            params: Vec::new(),
            value,
        }
    }

    fn with_type(mut self, label: Option<&str>) -> Self {
        if let Some(label) = label.filter(|label| !label.is_empty()) {
            self.params.push(Param {
                name: "TYPE".to_owned(),
                values: vec![label.to_owned()],
            });
        }
        self
    }

    /// The value as text.
    fn text(&self) -> String {
        unescape(&self.value)
    }

    /// The `TYPE` values, lowercase, in order. A quoted value may be a list of
    /// its own: `TYPE="voice,home"` (RFC 6350 section 6.4.1).
    fn types(&self) -> impl Iterator<Item = String> + '_ {
        self.params
            .iter()
            .filter(|param| param.name == "TYPE")
            .flat_map(|param| &param.values)
            .flat_map(|value| value.split(','))
            .map(|value| value.trim().to_lowercase())
            .filter(|value| !value.is_empty())
    }

    /// The first `TYPE` that says what the value is for, skipping `ignored`
    /// (the ones every value has).
    fn label(&self, ignored: &[&str]) -> Option<String> {
        self.types()
            .find(|label| !ignored.contains(&label.as_str()))
    }
}

/// One card.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VCard {
    /// The lines between `BEGIN:VCARD` and `END:VCARD`.
    properties: Vec<Property>,
}

impl VCard {
    /// Every card in `text`, in order. Text with no card is an empty list.
    pub fn parse_all(text: &str) -> Result<Vec<Self>, VCardError> {
        Self::parse_bytes(text.as_bytes())
    }

    /// Reads vCard text, including the per-property character sets of 2.1.
    pub fn parse_bytes(text: &[u8]) -> Result<Vec<Self>, VCardError> {
        let mut cards = Vec::new();
        let mut open: Option<(usize, Vec<Property>)> = None;
        for (line, content) in unfold(text) {
            let property = parse_line(&content).ok_or(VCardError::Malformed { line })?;
            let is_card = property.group.is_none() && property.value.eq_ignore_ascii_case("VCARD");
            match (property.name.as_str(), is_card) {
                ("BEGIN", true) => {
                    if let Some((start, _)) = open {
                        return Err(VCardError::Unterminated { line: start });
                    }
                    open = Some((line, Vec::new()));
                }
                ("END", true) => match open.take() {
                    Some((_, properties)) => cards.push(Self::read(properties)),
                    None => return Err(VCardError::Stray { line }),
                },
                _ => {
                    // Text between cards is not part of any.
                    if let Some((_, properties)) = open.as_mut() {
                        properties.push(property);
                    }
                }
            }
        }
        match open {
            Some((line, _)) => Err(VCardError::Unterminated { line }),
            None => Ok(cards),
        }
    }

    /// A new 4.0 card for `fields`, written at `now` (Unix seconds).
    pub fn new(uid: &str, fields: &ContactFields, now: i64) -> Self {
        let mut card = Self {
            properties: vec![
                Property::new("VERSION", "4.0".to_owned()),
                Property::new("UID", escape(uid)),
            ],
        };
        card.apply(fields, now);
        card
    }

    /// A new 4.0 group card named `name` that lists `members` (see
    /// [`member_key`]), written at `now`.
    pub fn new_group(uid: &str, name: &str, members: &[String], now: i64) -> Self {
        let mut card = Self {
            properties: vec![
                Property::new("VERSION", "4.0".to_owned()),
                Property::new("UID", escape(uid)),
                Property::new("KIND", "group".to_owned()),
                Property::new("FN", escape(name)),
            ],
        };
        card.set_members(members, now);
        card
    }

    /// The card of `properties` as the engine reads it: a version 2.1 card is
    /// brought to version 3.0, the encodings of its values undone.
    fn read(mut properties: Vec<Property>) -> Self {
        let legacy = properties
            .iter()
            .any(|property| property.name == "VERSION" && property.value.trim() == "2.1");
        for property in &mut properties {
            decode_encoding(property);
            if legacy && property.name == "VERSION" {
                property.value = "3.0".to_owned();
            }
        }
        Self { properties }
    }

    /// Whether the card is a group (`KIND:group`, or Apple's
    /// `X-ADDRESSBOOKSERVER-KIND:group`).
    pub fn is_group(&self) -> bool {
        self.properties.iter().any(|property| {
            matches!(property.name.as_str(), "KIND" | "X-ADDRESSBOOKSERVER-KIND")
                && property.value.trim().eq_ignore_ascii_case("group")
        })
    }

    /// The members of a group, as [`member_key`]s, in order and without
    /// repeats.
    pub fn members(&self) -> Vec<String> {
        let mut keys: Vec<String> = Vec::new();
        for property in self
            .properties
            .iter()
            .filter(|property| is_member(&property.name))
        {
            let key = member_key(&property.value);
            if !key.is_empty() && !keys.contains(&key) {
                keys.push(key);
            }
        }
        keys
    }

    /// Makes the group list exactly `members` ([`member_key`]s). A member
    /// that stays keeps its line as it was; a new one is written the way the
    /// card writes members (Apple's lines on a card that has them or is not
    /// 4.0, else `MEMBER`). Everything else on the card stays.
    pub fn set_members(&mut self, members: &[String], now: i64) {
        let apple = self.first("X-ADDRESSBOOKSERVER-KIND").is_some()
            || self
                .first("VERSION")
                .is_some_and(|version| version.value.trim() != "4.0");
        let name = if apple {
            "X-ADDRESSBOOKSERVER-MEMBER"
        } else {
            "MEMBER"
        };
        let (mut old, rest): (Vec<Property>, Vec<Property>) = std::mem::take(&mut self.properties)
            .into_iter()
            .partition(|property| is_member(&property.name));
        self.properties = rest;
        let mut written: Vec<&str> = Vec::with_capacity(members.len());
        for key in members {
            if written.contains(&key.as_str()) {
                continue;
            }
            written.push(key);
            match old
                .iter()
                .position(|property| member_key(&property.value) == *key)
            {
                Some(at) => self.properties.push(old.remove(at)),
                None => self
                    .properties
                    .push(Property::new(name, format!("urn:uuid:{key}"))),
            }
        }
        self.set("REV", Some(revision(now)));
    }

    #[cfg(test)]
    pub fn properties(&self) -> &[Property] {
        &self.properties
    }

    fn first(&self, name: &str) -> Option<&Property> {
        self.properties
            .iter()
            .find(|property| property.name == name)
    }

    /// The card's `UID`, if it has a non-empty one.
    pub fn uid(&self) -> Option<String> {
        let uid = self.first("UID")?.text();
        let uid = uid.trim();
        (!uid.is_empty()).then(|| uid.to_owned())
    }

    pub(crate) fn has_conflicting_uids(&self) -> bool {
        let mut values = self
            .properties
            .iter()
            .filter(|property| property.name == "UID")
            .map(Property::text);
        values
            .next()
            .is_some_and(|first| values.any(|next| next.trim() != first.trim()))
    }

    /// Compare repeated cards after the importer has checked their visible
    /// fields and identity. Line order, producer and revision are incidental.
    /// Preserve differences the editor cannot show, such as vendor fields.
    pub(crate) fn same_import_properties(&self, other: &Self) -> bool {
        fn lines(card: &VCard) -> Vec<String> {
            let mut lines: Vec<_> = card
                .properties
                .iter()
                .filter(|property| {
                    !matches!(property.name.as_str(), "VERSION" | "UID" | "PRODID" | "REV")
                })
                .map(|property| {
                    if is_member(&property.name)
                        && property.group.is_none()
                        && property.params.is_empty()
                    {
                        format!("MEMBER:{}", member_key(&property.value))
                    } else {
                        line_of(property)
                    }
                })
                .collect();
            lines.sort_unstable();
            lines
        }
        self == other || lines(self) == lines(other)
    }

    /// Gives the card `uid` unless it has one.
    pub fn ensure_uid(&mut self, uid: &str) {
        if self.uid().is_none() {
            self.set("UID", Some(escape(uid)));
        }
    }

    /// Replaces the card's `UID`.
    pub(crate) fn set_uid(&mut self, uid: &str) {
        self.set("UID", Some(escape(uid)));
    }

    /// Gives a local recovery card its own identity and visible name,
    /// leaving its structured name and every other property intact.
    pub(crate) fn mark_sync_conflict(&mut self, uid: &str, name: &str, original_name: &str) {
        self.set_uid(uid);
        self.set("FN", Some(escape(name)));
        self.set("X-FLUXMAIL-ORIGINAL-FN", Some(escape(original_name)));
    }

    /// What the address book keeps of the card.
    pub fn fields(&self) -> ContactFields {
        let emails = self
            .properties
            .iter()
            .filter(|property| property.name == "EMAIL")
            .filter_map(|property| {
                let address = property.text().trim().to_owned();
                (!address.is_empty()).then(|| ContactEmail {
                    address,
                    label: property.label(&["internet", "pref"]),
                })
            })
            .collect();
        let phones = self
            .properties
            .iter()
            .filter(|property| property.name == "TEL")
            .filter_map(|property| {
                let text = property.text();
                let number = strip_tel(text.trim()).trim().to_owned();
                (!number.is_empty()).then(|| ContactPhone {
                    number,
                    label: property.label(&["voice", "pref"]),
                })
            })
            .collect();
        let organization = self.organization_parts();
        let name_parts = self
            .first("N")
            .map(|property| components(&property.value))
            .unwrap_or_default();
        // Family; given; additional; prefix; suffix.
        let name_part = |index: usize| {
            name_parts
                .get(index)
                .map(|part| part.trim().to_owned())
                .unwrap_or_default()
        };
        ContactFields {
            name: self.name(),
            emails,
            phones,
            organization: organization
                .first()
                .map(|s| s.trim().to_owned())
                .unwrap_or_default(),
            department: organization.get(1).map(|s| s.trim().to_owned()),
            notes: self
                .first("NOTE")
                .map(Property::text)
                .unwrap_or_default()
                .trim_end()
                .to_owned(),
            given_name: name_part(1),
            family_name: name_part(0),
            nickname: self
                .first("NICKNAME")
                .and_then(|property| {
                    split_escaped(&property.value, ',')
                        .into_iter()
                        .map(|nickname| nickname.trim().to_owned())
                        .find(|nickname| !nickname.is_empty())
                })
                .unwrap_or_default(),
            title: self.trimmed("TITLE"),
            addresses: self
                .properties
                .iter()
                .filter(|property| property.name == "ADR")
                .filter_map(address_of)
                .collect(),
            birthday: self
                .properties
                .iter()
                .filter(|property| property.name == "BDAY")
                .find_map(date_of),
            anniversary: self
                .properties
                .iter()
                .filter(|property| {
                    matches!(property.name.as_str(), "ANNIVERSARY" | "X-ANNIVERSARY")
                })
                .find_map(date_of),
            urls: self
                .properties
                .iter()
                .filter(|property| property.name == "URL")
                .filter_map(|property| {
                    let url = property.text().trim().to_owned();
                    (!url.is_empty()).then(|| ContactUrl {
                        url,
                        label: property.label(&["pref"]),
                    })
                })
                .collect(),
            photo: self
                .properties
                .iter()
                .filter(|property| property.name == "PHOTO")
                .find_map(photo_of),
            categories: self
                .properties
                .iter()
                .filter(|property| property.name == "CATEGORIES")
                .flat_map(|property| split_escaped(&property.value, ','))
                .map(|category| category.trim().to_owned())
                .filter(|category| !category.is_empty())
                .collect(),
        }
    }

    /// The text of the first property called `name`, trimmed; empty when
    /// there is none.
    fn trimmed(&self, name: &str) -> String {
        self.first(name)
            .map(|property| property.text().trim().to_owned())
            .unwrap_or_default()
    }

    /// `FN`; a card without one shows the parts of `N`.
    fn name(&self) -> String {
        let formatted = self.first("FN").map(Property::text).unwrap_or_default();
        let formatted = formatted.trim();
        if !formatted.is_empty() {
            return formatted.to_owned();
        }
        let parts = self
            .first("N")
            .map(|property| components(&property.value))
            .unwrap_or_default();
        // Family; given; additional; prefix; suffix.
        let part = |index: usize| parts.get(index).map(|part| part.trim()).unwrap_or("");
        [part(3), part(1), part(2), part(0), part(4)]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Changes the card to hold `fields`, keeping everything else on it.
    /// Only what differs from what the card holds is rewritten, so a card
    /// edited without a change round-trips untouched but for `REV`.
    pub fn apply(&mut self, fields: &ContactFields, now: i64) {
        let held = self.fields();
        let parts_changed =
            fields.given_name != held.given_name || fields.family_name != held.family_name;
        if parts_changed {
            self.set_name_parts(&fields.family_name, &fields.given_name);
        }
        if fields.name != held.name {
            let display = display_name(fields);
            self.set("FN", Some(escape(&display)));
            if !parts_changed {
                let value = self.derived_name(&display);
                self.set("N", Some(value));
            }
        } else if self.first("FN").is_none() {
            // A card needs a formatted name (RFC 6350 §6.2.1).
            let display = display_name(fields);
            self.set("FN", Some(escape(&display)));
        }
        if self.version_is_3() && self.first("N").is_none() {
            let value = self.derived_name(&display_name(fields));
            self.set("N", Some(value));
        }
        if fields.emails != held.emails {
            self.replace_list("EMAIL", &fields.emails, |card, email| {
                let address = email.address.trim();
                let reused = card.take_matching("EMAIL", |property| {
                    property.text().trim().eq_ignore_ascii_case(address)
                });
                match reused {
                    Some(property) => {
                        relabel(property, email.label.as_deref(), &["internet", "pref"])
                    }
                    None => {
                        Property::new("EMAIL", escape(address)).with_type(email.label.as_deref())
                    }
                }
            });
        }
        if fields.phones != held.phones {
            self.replace_list("TEL", &fields.phones, |card, phone| {
                let number = phone.number.trim();
                let reused = card.take_matching("TEL", |property| {
                    let text = property.text();
                    strip_tel(text.trim()).trim() == number
                });
                match reused {
                    Some(property) => relabel(property, phone.label.as_deref(), &["voice", "pref"]),
                    None => Property::new("TEL", escape(number)).with_type(phone.label.as_deref()),
                }
            });
        }
        if fields.organization != held.organization || fields.department != held.department {
            self.set_organization(
                &fields.organization,
                fields.department.as_deref(),
                self.organization_parts().get(2..).unwrap_or_default(),
            );
        }
        if fields.notes != held.notes {
            let value = (!fields.notes.is_empty()).then(|| escape(&fields.notes));
            self.set("NOTE", value);
        }
        if fields.nickname != held.nickname {
            self.set_nickname(&fields.nickname);
        }
        if fields.title != held.title {
            let value = (!fields.title.is_empty()).then(|| escape(&fields.title));
            self.set("TITLE", value);
        }
        if fields.addresses != held.addresses {
            self.replace_list("ADR", &fields.addresses, |card, address| {
                let reused = card.take_matching("ADR", |property| {
                    address_of(property).is_some_and(|held| same_place(&held, address))
                });
                match reused {
                    Some(property) => {
                        relabel(property, address.label.as_deref(), &ADDRESS_DEFAULTS)
                    }
                    None => Property::new("ADR", address_value(address))
                        .with_type(address.label.as_deref()),
                }
            });
        }
        if fields.birthday != held.birthday {
            self.set_date(&["BDAY"], "BDAY", fields.birthday);
        }
        if fields.anniversary != held.anniversary {
            let name = if self.is_legacy() {
                "X-ANNIVERSARY"
            } else {
                "ANNIVERSARY"
            };
            self.set_date(&["ANNIVERSARY", "X-ANNIVERSARY"], name, fields.anniversary);
        }
        if fields.urls != held.urls {
            self.replace_list("URL", &fields.urls, |card, url| {
                let reused =
                    card.take_matching("URL", |property| property.text().trim() == url.url);
                match reused {
                    Some(property) => relabel(property, url.label.as_deref(), &["pref"]),
                    None => Property::new("URL", url.url.clone()).with_type(url.label.as_deref()),
                }
            });
        }
        if fields.photo != held.photo {
            self.properties
                .retain(|property| property.name != "PHOTO" || photo_of(property).is_none());
            if let Some(photo) = &fields.photo {
                let property = self.photo_property(photo);
                self.properties.push(property);
            }
        }
        if fields.categories != held.categories {
            self.properties
                .retain(|property| property.name != "CATEGORIES");
            if !fields.categories.is_empty() {
                let value = fields
                    .categories
                    .iter()
                    .map(|category| escape(category))
                    .collect::<Vec<_>>()
                    .join(",");
                self.properties.push(Property::new("CATEGORIES", value));
            }
        }
        self.set("REV", Some(revision(now)));
    }

    /// `N` for a card whose name is `display`: a group's name has no
    /// parts, a person's last word is the family name.
    fn derived_name(&self, display: &str) -> String {
        if self.is_group() {
            format!("{};;;;", escape(display))
        } else {
            structured_name(display)
        }
    }

    /// Sets the family and given name of `N`, keeping its other
    /// components.
    fn set_name_parts(&mut self, family: &str, given: &str) {
        let mut parts = self
            .first("N")
            .map(|property| components(&property.value))
            .unwrap_or_default();
        parts.resize(parts.len().max(5), String::new());
        for (slot, value) in parts.iter_mut().zip([family, given]) {
            *slot = value.trim().to_owned();
        }
        let value = parts
            .iter()
            .map(|part| escape(part))
            .collect::<Vec<_>>()
            .join(";");
        self.set("N", Some(value));
    }

    /// The first ORG as its name followed by each unit in descending order.
    pub fn organization_parts(&self) -> Vec<String> {
        self.first("ORG")
            .map(|property| components(&property.value))
            .unwrap_or_default()
    }

    /// Write the first ORG without dropping its parameters or other ORGs.
    /// Keep an empty department in place so subunits retain their levels.
    pub fn set_organization(&mut self, name: &str, department: Option<&str>, subunits: &[String]) {
        if name.is_empty()
            && department.is_none()
            && subunits.is_empty()
            && self.properties.iter().filter(|p| p.name == "ORG").count() <= 1
        {
            self.set("ORG", None);
            return;
        }
        let mut value = escape(name);
        if department.is_some() || !subunits.is_empty() {
            value.push(';');
            value.push_str(&escape(department.unwrap_or_default()));
        }
        for unit in subunits {
            value.push(';');
            value.push_str(&escape(unit));
        }
        self.set("ORG", Some(value));
    }

    /// Replaces the nickname the address book shows, the first of
    /// `NICKNAME`, keeping the others. Emptying it removes them all: the
    /// next one would otherwise show up in its place.
    fn set_nickname(&mut self, nickname: &str) {
        if nickname.is_empty() {
            self.set("NICKNAME", None);
            return;
        }
        let mut names = self
            .first("NICKNAME")
            .map(|property| split_escaped(&property.value, ','))
            .unwrap_or_default();
        match names.iter_mut().find(|name| !name.trim().is_empty()) {
            Some(shown) => nickname.clone_into(shown),
            None => names = vec![nickname.to_owned()],
        }
        let value = names
            .iter()
            .map(|name| escape(name))
            .collect::<Vec<_>>()
            .join(",");
        self.set("NICKNAME", Some(value));
    }

    /// Whether the card is written the way version 3.0 has it (also a
    /// card brought from 2.1): extended dates, `ENCODING=b` photos.
    fn is_legacy(&self) -> bool {
        self.first("VERSION")
            .is_some_and(|version| version.value.trim() != "4.0")
    }

    /// Replaces every property called one of `names` by one `name` that
    /// holds `date`, or removes them when there is none.
    fn set_date(&mut self, names: &[&str], name: &str, date: Option<ContactDate>) {
        self.properties
            .retain(|property| !names.contains(&property.name.as_str()));
        if let Some(date) = date {
            self.properties
                .push(Property::new(name, format_date(date, self.is_legacy())));
        }
    }

    /// The `PHOTO` line for `photo`: a data URI in 4.0, `ENCODING=b` before.
    fn photo_property(&self, photo: &ContactPhoto) -> Property {
        let data = base64::engine::general_purpose::STANDARD.encode(&photo.data.0);
        if !self.is_legacy() {
            return Property::new("PHOTO", format!("data:{};base64,{data}", photo.media_type));
        }
        let mut property = Property::new("PHOTO", data);
        property.params.push(Param {
            name: "ENCODING".to_owned(),
            values: vec!["b".to_owned()],
        });
        if let Some((_, subtype)) = photo.media_type.split_once('/') {
            property.params.push(Param {
                name: "TYPE".to_owned(),
                values: vec![subtype.to_ascii_uppercase()],
            });
        }
        property
    }

    fn version_is_3(&self) -> bool {
        self.first("VERSION")
            .is_some_and(|version| version.value.trim() == "3.0")
    }

    /// Sets the first property called `name` to `value` (keeping its group
    /// and parameters), adds it when there is none, or removes every one
    /// called `name` when `value` is `None`.
    fn set(&mut self, name: &str, value: Option<String>) {
        match value {
            Some(value) => match self
                .properties
                .iter_mut()
                .find(|property| property.name == name)
            {
                Some(property) => property.value = value,
                None => self.properties.push(Property::new(name, value)),
            },
            None => self.properties.retain(|property| property.name != name),
        }
    }

    /// Takes out the first property called `name` that `matches`.
    fn take_matching(
        &mut self,
        name: &str,
        matches: impl Fn(&Property) -> bool,
    ) -> Option<Property> {
        let index = self
            .properties
            .iter()
            .position(|property| property.name == name && matches(property))?;
        Some(self.properties.remove(index))
    }

    /// Replaces the properties called `name` with one `make` builds for
    /// each of `items`, at the place the first old one was.
    fn replace_list<T>(
        &mut self,
        name: &str,
        items: &[T],
        make: impl Fn(&mut Self, &T) -> Property,
    ) {
        let at = self
            .properties
            .iter()
            .position(|property| property.name == name)
            .unwrap_or(self.properties.len());
        let mut old = Vec::new();
        let mut kept = Vec::with_capacity(self.properties.len());
        for property in std::mem::take(&mut self.properties) {
            if property.name == name {
                old.push(property);
            } else {
                kept.push(property);
            }
        }
        // The new properties are made from the old ones (a kept address
        // keeps its group and parameters), taken out of `old` as they are
        // matched.
        self.properties = old;
        let made: Vec<Property> = items.iter().map(|item| make(self, item)).collect();
        let before = at.min(kept.len());
        let tail = kept.split_off(before);
        kept.extend(made);
        kept.extend(tail);
        self.properties = kept;
    }

    /// The card as text: CRLF line breaks, folded at 75 octets.
    pub fn serialize(&self) -> String {
        let mut out = String::new();
        fold("BEGIN:VCARD", &mut out);
        // VERSION must come first (RFC 6350 §6.7.9).
        let version = self.first("VERSION");
        if version.is_none() {
            fold("VERSION:4.0", &mut out);
        }
        for property in version
            .into_iter()
            .chain(self.properties.iter().filter(|p| p.name != "VERSION"))
        {
            fold(&line_of(property), &mut out);
        }
        fold("END:VCARD", &mut out);
        out
    }
}

/// The name to show for `fields`: its name, else what identifies it.
fn display_name(fields: &ContactFields) -> String {
    let name = fields.name.trim();
    if !name.is_empty() {
        return name.to_owned();
    }
    let parts = [fields.given_name.trim(), fields.family_name.trim()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if !parts.is_empty() {
        return parts;
    }
    fields
        .emails
        .first()
        .map(|email| email.address.clone())
        .or_else(|| fields.phones.first().map(|phone| phone.number.clone()))
        .unwrap_or_else(|| fields.organization.clone())
}

/// The given and family name of a name written "Given Additional Family":
/// the last word is the family name.
pub fn split_name(display: &str) -> (String, String) {
    let mut words: Vec<&str> = display.split_whitespace().collect();
    let family = if words.len() > 1 { words.pop() } else { None };
    (words.join(" "), family.unwrap_or("").to_owned())
}

/// `N` for a name written "Given Additional Family".
fn structured_name(display: &str) -> String {
    let (given, family) = split_name(display);
    format!("{};{};;;", escape(&family), escape(&given))
}

/// The `REV` value for a time: `19961022T140000Z`.
fn revision(now: i64) -> String {
    let days = now.div_euclid(86_400);
    let seconds = now.rem_euclid(86_400);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        seconds / 3_600,
        seconds % 3_600 / 60,
        seconds % 60
    )
}

/// `tel:+1-555` is `+1-555`; the URI form of vCard 4.0.
fn strip_tel(value: &str) -> &str {
    match value.get(..4) {
        Some(prefix) if prefix.eq_ignore_ascii_case("tel:") => value.get(4..).unwrap_or(value),
        _ => value,
    }
}

/// The logical lines of `text` with the number of the physical line each
/// starts on. A line that begins with a space or a tab continues the
/// previous one (RFC 6350 §3.2); so does the line after a quoted-printable
/// soft break (a line that ends in `=`, version 2.1). Version 2.1 can also
/// carry unindented base64 lines following the property's header.
fn unfold(text: &[u8]) -> Vec<(usize, Vec<u8>)> {
    let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(text);
    let mut lines: Vec<(usize, Vec<u8>)> = Vec::new();
    let mut binary = false;
    let mut quoted_printable = false;
    for (index, raw) in text.split(|byte| *byte == b'\n').enumerate() {
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        let folded = raw.strip_prefix(b" ").or_else(|| raw.strip_prefix(b"\t"));
        if quoted_printable
            && let Some((_, last)) = lines.last_mut()
            && last.ends_with(b"=")
        {
            last.pop();
            last.extend_from_slice(folded.unwrap_or(raw));
        } else if let Some(rest) = folded
            && let Some((_, last)) = lines.last_mut()
        {
            last.extend_from_slice(rest);
        } else if binary
            && !raw.trim_ascii().is_empty()
            && raw
                .trim_ascii()
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'=' | b'+' | b'/'))
            && let Some((_, last)) = lines.last_mut()
        {
            last.extend_from_slice(raw.trim_ascii());
        } else {
            let header = raw.split(|byte| *byte == b':').next().unwrap_or_default();
            let has_param = |name: &[u8]| {
                header.split(|byte| *byte == b';').skip(1).any(|param| {
                    let param = param.trim_ascii();
                    let param = param
                        .get(9..)
                        .filter(|_| {
                            param
                                .get(..9)
                                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"ENCODING="))
                        })
                        .unwrap_or(param);
                    param.eq_ignore_ascii_case(name)
                })
            };
            binary = has_param(b"BASE64");
            quoted_printable = has_param(b"QUOTED-PRINTABLE") || has_param(b"QP");
            if !raw.trim_ascii().is_empty() {
                lines.push((index + 1, raw.to_vec()));
            }
        }
    }
    lines
}

/// `group.NAME;PARAM=value:value` as a property.
fn parse_line(line: &[u8]) -> Option<Property> {
    let end = line.iter().position(|byte| matches!(byte, b':' | b';'))?;
    let head = std::str::from_utf8(line.get(..end)?).ok()?;
    let rest = line.get(end..)?;
    let (group, name) = match head.split_once('.') {
        Some((group, name)) => (Some(group), name),
        None => (None, head),
    };
    let word = |text: &str| {
        !text.is_empty()
            && text
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
    };
    if !word(name) || group.is_some_and(|group| !word(group)) {
        return None;
    }
    // The parameters end at the first colon outside quotes.
    let mut quoted = false;
    let mut start = 0;
    let mut params = Vec::new();
    let mut value = None;
    for (index, byte) in rest.iter().copied().enumerate() {
        match byte {
            b'"' => quoted = !quoted,
            b';' if !quoted => {
                params.push(std::str::from_utf8(rest.get(start..index)?).ok()?);
                start = index + 1;
            }
            b':' if !quoted => {
                params.push(std::str::from_utf8(rest.get(start..index)?).ok()?);
                value = rest.get(index + 1..);
                break;
            }
            _ => {}
        }
    }
    let mut params: Vec<Param> = params
        .into_iter()
        .filter(|param| !param.is_empty())
        .map(parse_param)
        .collect();
    let raw = value?;
    // For quoted-printable, decode_encoding decodes the transfer encoding
    // before it uses the charset. An unencoded 2.1 value uses it directly.
    let encoded = params.iter().any(|param| {
        matches!(param.name.as_str(), "ENCODING" | "TYPE")
            && param.values.iter().any(|value| {
                ["QUOTED-PRINTABLE", "QP", "BASE64", "b"]
                    .into_iter()
                    .any(|encoding| value.eq_ignore_ascii_case(encoding))
            })
    });
    let charset = (!encoded)
        .then(|| {
            let at = params.iter().position(|param| param.name == "CHARSET")?;
            let label = params.get(at)?.values.first()?.trim();
            Some((at, Charset::from_label(label.as_bytes())?))
        })
        .flatten();
    let value = if let Some((at, charset)) = charset {
        params.remove(at);
        charset.decode_checked(raw).0.into_owned()
    } else {
        std::str::from_utf8(raw).ok()?.to_owned()
    };
    Some(Property {
        group: group.map(str::to_owned),
        name: name.to_ascii_uppercase(),
        params,
        value,
    })
}

fn parse_param(text: &str) -> Param {
    match text.split_once('=') {
        Some((name, values)) => Param {
            name: name.trim().to_ascii_uppercase(),
            values: split_unquoted(values, ',')
                .into_iter()
                .map(|value| decode_param(value.trim().trim_matches('"')))
                .collect(),
        },
        // `TEL;WORK;VOICE:`, as vCard 2.1 and some 3.0 writers have it.
        None => Param {
            name: "TYPE".to_owned(),
            values: vec![text.trim().to_owned()],
        },
    }
}

/// `text` cut at every `separator` outside double quotes.
fn split_unquoted(text: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut quoted = false;
    let mut start = 0;
    for (index, ch) in text.char_indices() {
        if ch == '"' {
            quoted = !quoted;
        } else if ch == separator
            && !quoted
            && let Some(part) = text.get(start..index)
        {
            parts.push(part);
            start = index + ch.len_utf8();
        }
    }
    if let Some(part) = text.get(start..) {
        parts.push(part);
    }
    parts
}

/// RFC 6868: `^n` is a line break, `^'` a double quote and `^^` a caret.
fn decode_param(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '^' {
            out.push(ch);
            continue;
        }
        match chars.clone().next() {
            Some('n') => {
                out.push('\n');
                chars.next();
            }
            Some('\'') => {
                out.push('"');
                chars.next();
            }
            Some('^') => {
                out.push('^');
                chars.next();
            }
            _ => out.push('^'),
        }
    }
    out
}

fn encode_param(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '^' => out.push_str("^^"),
            '"' => out.push_str("^'"),
            '\n' => out.push_str("^n"),
            '\r' => {}
            _ => out.push(ch),
        }
    }
    if out.contains([',', ';', ':', ' ']) {
        format!("\"{out}\"")
    } else {
        out
    }
}

/// The text a value stands for: `\n` is a line break; `\\`, `\,` and `\;`
/// are the characters themselves; any other escaped character is itself.
pub fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// `text` as a value: the inverse of [`unescape`].
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ',' => out.push_str("\\,"),
            ';' => out.push_str("\\;"),
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    out.push_str("\\n");
                }
            }
            '\n' => out.push_str("\\n"),
            _ => out.push(ch),
        }
    }
    out
}

/// The components of a structured value (`N`, `ORG`), cut at every `;` that
/// is not escaped, each unescaped.
fn components(value: &str) -> Vec<String> {
    split_escaped(value, ';')
}

/// `value` cut at every `separator` that is not escaped, each part
/// unescaped.
fn split_escaped(value: &str, separator: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                current.push('\\');
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            ch if ch == separator => parts.push(unescape(&std::mem::take(&mut current))),
            _ => current.push(ch),
        }
    }
    parts.push(unescape(&current));
    parts
}

/// What a group's `MEMBER` names: the `UID` it points at, lowercase,
/// without a `urn:uuid:` prefix. A card's `UID` gives the same key, so a
/// member written `urn:uuid:ABC` finds the card with `UID:abc`.
pub fn member_key(value: &str) -> String {
    let value = value.trim();
    let value = match value.get(..9) {
        Some(prefix) if prefix.eq_ignore_ascii_case("urn:uuid:") => value.get(9..).unwrap_or(value),
        _ => value,
    };
    value.trim().to_lowercase()
}

fn is_member(name: &str) -> bool {
    matches!(name, "MEMBER" | "X-ADDRESSBOOKSERVER-MEMBER")
}

/// Undoes the encoding a property says its value has: quoted-printable
/// text (with its `CHARSET`) becomes plain text, a base64 value loses its
/// white space and is marked `ENCODING=b` (the 3.0 spelling). The encoding
/// may be written `ENCODING=…` or, in version 2.1, as a bare parameter.
fn decode_encoding(property: &mut Property) {
    let mut quoted_printable = false;
    let mut base64 = false;
    for param in &mut property.params {
        let encoding = param.name == "ENCODING";
        if !encoding && param.name != "TYPE" {
            continue;
        }
        param
            .values
            .retain(|value| match value.trim().to_ascii_uppercase().as_str() {
                "QUOTED-PRINTABLE" | "QP" => {
                    quoted_printable = true;
                    false
                }
                "BASE64" => {
                    base64 = true;
                    false
                }
                "8BIT" | "7BIT" => !encoding,
                _ => true,
            });
    }
    property.params.retain(|param| {
        !(matches!(param.name.as_str(), "ENCODING" | "TYPE") && param.values.is_empty())
    });
    if quoted_printable {
        let charset = property
            .params
            .iter()
            .position(|param| param.name == "CHARSET")
            .map(|at| property.params.remove(at))
            .and_then(|param| param.values.into_iter().next());
        let bytes = quoted_printable_bytes(&property.value);
        let text = match charset
            .as_deref()
            .filter(|label| !label.trim().eq_ignore_ascii_case("utf-8"))
            .and_then(|label| Charset::from_label(label.trim().as_bytes()))
        {
            Some(charset) => charset.decode_checked(&bytes).0.into_owned(),
            None => String::from_utf8_lossy(&bytes).into_owned(),
        };
        // Line breaks inside a value are `\n` in 3.0.
        property.value = text.replace("\r\n", "\\n").replace(['\r', '\n'], "\\n");
    }
    if base64 {
        property.value.retain(|ch| !ch.is_whitespace());
        property.params.push(Param {
            name: "ENCODING".to_owned(),
            values: vec!["b".to_owned()],
        });
    }
}

/// The bytes quoted-printable text stands for (RFC 2045 §6.7): `=41` is
/// `A`; an `=` that no two hexadecimal digits follow stays.
fn quoted_printable_bytes(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let decoded = (byte == b'=')
            .then(|| bytes.get(at + 1..at + 3))
            .flatten()
            .and_then(|pair| {
                let digit = |ch: u8| char::from(ch).to_digit(16);
                let [high, low] = pair else { return None };
                u8::try_from(digit(*high)? * 16 + digit(*low)?).ok()
            });
        match decoded {
            Some(decoded) => {
                out.push(decoded);
                at += 3;
            }
            None => {
                out.push(byte);
                at += 1;
            }
        }
    }
    out
}

/// `property` with its `TYPE` replaced by `wanted`, unless it already says
/// that (`ignored` are the types every such property has).
fn relabel(mut property: Property, wanted: Option<&str>, ignored: &[&str]) -> Property {
    if property.label(ignored).as_deref() != wanted {
        property.params.retain(|param| param.name != "TYPE");
        property = property.with_type(wanted);
    }
    property
}

/// The postal address of an `ADR`; `None` when every part is empty.
fn address_of(property: &Property) -> Option<ContactAddress> {
    let parts = components(&property.value);
    let part = |index: usize| {
        parts
            .get(index)
            .map(|part| part.trim().to_owned())
            .unwrap_or_default()
    };
    let address = ContactAddress {
        label: property.label(&ADDRESS_DEFAULTS),
        po_box: part(0),
        extended: part(1),
        street: part(2),
        locality: part(3),
        region: part(4),
        postal_code: part(5),
        country: part(6),
    };
    (!address.is_empty()).then_some(address)
}

/// The value of an `ADR` for `address`.
fn address_value(address: &ContactAddress) -> String {
    [
        &address.po_box,
        &address.extended,
        &address.street,
        &address.locality,
        &address.region,
        &address.postal_code,
        &address.country,
    ]
    .into_iter()
    .map(|part| escape(part))
    .collect::<Vec<_>>()
    .join(";")
}

/// Whether two addresses name the same place, whatever they are called.
fn same_place(a: &ContactAddress, b: &ContactAddress) -> bool {
    a.po_box == b.po_box
        && a.extended == b.extended
        && a.street == b.street
        && a.locality == b.locality
        && a.region == b.region
        && a.postal_code == b.postal_code
        && a.country == b.country
}

/// The date of a `BDAY` or `ANNIVERSARY`: `1996-04-15`, `19960415`, and
/// without a year `--04-15` or `--0415`; a time after the date is ignored.
/// Apple's `X-APPLE-OMIT-YEAR` names the placeholder year of a date that
/// has none. Text such as `circa 1800` is not a date.
fn date_of(property: &Property) -> Option<ContactDate> {
    let text = property.value.trim();
    let text = text.split(['T', 't']).next().unwrap_or(text);
    let (dated, digits) = match text.strip_prefix("--") {
        Some(rest) => (false, rest.replace('-', "")),
        None => (true, text.replace('-', "")),
    };
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number = |range: std::ops::Range<usize>| digits.get(range)?.parse::<u16>().ok();
    let (year, month, day) = match (dated, digits.len()) {
        (true, 8) => (number(0..4), number(4..6)?, number(6..8)?),
        (false, 4) => (None, number(0..2)?, number(2..4)?),
        _ => return None,
    };
    let (month, day) = (u8::try_from(month).ok()?, u8::try_from(day).ok()?);
    let omitted = property
        .params
        .iter()
        .find(|param| param.name == "X-APPLE-OMIT-YEAR")
        .and_then(|param| param.values.first()?.trim().parse::<u16>().ok());
    let date = ContactDate {
        year: year.filter(|year| Some(*year) != omitted),
        month,
        day,
    };
    date.is_valid().then_some(date)
}

/// `date` as a value: `1996-04-15` and `--04-15` in 3.0, `19960415` and
/// `--0415` in 4.0.
fn format_date(date: ContactDate, extended: bool) -> String {
    let ContactDate { year, month, day } = date;
    match (year, extended) {
        (Some(year), true) => format!("{year:04}-{month:02}-{day:02}"),
        (Some(year), false) => format!("{year:04}{month:02}{day:02}"),
        (None, true) => format!("--{month:02}-{day:02}"),
        (None, false) => format!("--{month:02}{day:02}"),
    }
}

/// The picture a `PHOTO` holds: base64 (whatever its `ENCODING` or
/// `VALUE` say, or none) or a `data:` URI. A link is not a picture here.
fn photo_of(property: &Property) -> Option<ContactPhoto> {
    let value = property.value.trim();
    let (declared, payload) = match value.get(..5) {
        Some(prefix) if prefix.eq_ignore_ascii_case("data:") => {
            let (meta, payload) = value.get(5..)?.split_once(',')?;
            let mut meta = meta.split(';');
            let media = meta.next().unwrap_or("").trim().to_ascii_lowercase();
            if !meta.any(|part| part.trim().eq_ignore_ascii_case("base64")) {
                return None;
            }
            ((!media.is_empty()).then_some(media), payload)
        }
        // Any other URI is a link; the engine downloads nothing.
        _ if value.contains(':') => return None,
        _ => (None, value),
    };
    let payload: String = payload.chars().filter(|ch| !ch.is_whitespace()).collect();
    let data = LENIENT
        .decode(payload)
        .ok()
        .filter(|data| !data.is_empty())?;
    let media_type = declared
        .or_else(|| declared_media_type(property))
        .or_else(|| sniff_media_type(&data).map(str::to_owned))
        .unwrap_or_else(|| "application/octet-stream".to_owned());
    Some(ContactPhoto {
        media_type,
        data: Bytes(data),
    })
}

/// The media type a `PHOTO` declares: `MEDIATYPE` (4.0), or a `TYPE` that
/// names an image format (`JPEG`).
fn declared_media_type(property: &Property) -> Option<String> {
    let media = property
        .params
        .iter()
        .filter(|param| param.name == "MEDIATYPE")
        .flat_map(|param| &param.values)
        .map(|value| value.trim().to_ascii_lowercase())
        .find(|value| !value.is_empty());
    media.or_else(|| {
        property.types().find_map(|kind| match kind.as_str() {
            "jpeg" | "jpg" => Some("image/jpeg".to_owned()),
            "png" | "gif" | "bmp" | "webp" | "tiff" | "heic" => Some(format!("image/{kind}")),
            _ if kind.starts_with("image/") => Some(kind),
            _ => None,
        })
    })
}

/// The media type of a picture by its first bytes.
fn sniff_media_type(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if data.starts_with(b"GIF8") {
        Some("image/gif")
    } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP".as_slice()) {
        Some("image/webp")
    } else if data.starts_with(b"BM") {
        Some("image/bmp")
    } else {
        None
    }
}

fn line_of(property: &Property) -> String {
    let mut line = String::new();
    if let Some(group) = &property.group {
        line.push_str(group);
        line.push('.');
    }
    line.push_str(&property.name);
    for param in &property.params {
        let values: Vec<String> = param.values.iter().map(|v| encode_param(v)).collect();
        line.push_str(&format!(";{}={}", param.name, values.join(",")));
    }
    line.push(':');
    line.push_str(&property.value);
    line
}

/// Appends `line` folded so that no physical line is over [`FOLD_AT`]
/// octets, never inside a UTF-8 sequence, and ends it with CRLF.
///
/// Control characters but tab are dropped: not every value is escaped (a web
/// address, a picture's media type, a member), and a line break in one, as a
/// server or another card may give it, would start a property of its own.
fn fold(line: &str, out: &mut String) {
    let mut width = 0;
    for ch in line.chars().filter(|&ch| ch == '\t' || !ch.is_control()) {
        let length = ch.len_utf8();
        if width + length > FOLD_AT {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(ch);
        width += length;
    }
    out.push_str("\r\n");
}

/// Cards as one file.
pub fn serialize_all<'a>(cards: impl IntoIterator<Item = &'a VCard>) -> String {
    cards.into_iter().map(VCard::serialize).collect()
}

#[cfg(test)]
mod tests;
