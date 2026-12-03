//! vCard 3.0 and 4.0 (RFC 2426, RFC 6350): reading cards into the fields
//! the address book keeps, writing cards, and editing a card without losing
//! the properties the address book does not model (photos, addresses,
//! birthdays, vendor extensions).
//!
//! Content lines are unfolded on read and folded at 75 octets on write; text
//! values are escaped as RFC 6350 §3.4 says and parameter values as RFC 6868
//! says. Version 2.1 (quoted-printable, bare parameters over several
//! lines) is not read.

use fluxmail_proto::{ContactEmail, ContactFields, ContactPhone};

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

    /// The `TYPE` values, lowercase, in order.
    fn types(&self) -> impl Iterator<Item = String> + '_ {
        self.params
            .iter()
            .filter(|param| param.name == "TYPE")
            .flat_map(|param| &param.values)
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
                    Some((_, properties)) => cards.push(Self { properties }),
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

    #[cfg(test)]
    pub fn properties(&self) -> &[Property] {
        &self.properties
    }

    fn first(&self, name: &str) -> Option<&Property> {
        self.properties.iter().find(|property| property.name == name)
    }

    /// The card's `UID`, if it has a non-empty one.
    pub fn uid(&self) -> Option<String> {
        let uid = self.first("UID")?.text();
        let uid = uid.trim();
        (!uid.is_empty()).then(|| uid.to_owned())
    }

    /// Gives the card `uid` unless it has one.
    pub fn ensure_uid(&mut self, uid: &str) {
        if self.uid().is_none() {
            self.set("UID", Some(escape(uid)));
        }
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
        let organization = self
            .first("ORG")
            .and_then(|property| components(&property.value).into_iter().next())
            .unwrap_or_default()
            .trim()
            .to_owned();
        ContactFields {
            name: self.name(),
            emails,
            phones,
            organization,
            notes: self
                .first("NOTE")
                .map(Property::text)
                .unwrap_or_default()
                .trim_end()
                .to_owned(),
        }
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
        if fields.name != held.name {
            let display = display_name(fields);
            self.set("FN", Some(escape(&display)));
            self.set("N", Some(structured_name(&display)));
        } else if self.first("FN").is_none() {
            // A card needs a formatted name (RFC 6350 §6.2.1).
            let display = display_name(fields);
            self.set("FN", Some(escape(&display)));
        }
        if self.version_is_3() && self.first("N").is_none() {
            self.set("N", Some(structured_name(&display_name(fields))));
        }
        if fields.emails != held.emails {
            self.replace_list("EMAIL", &fields.emails, |card, email| {
                let address = email.address.trim();
                let reused = card.take_matching("EMAIL", |property| {
                    property.text().trim().eq_ignore_ascii_case(address)
                });
                match reused {
                    Some(mut property) => {
                        let wanted = email.label.as_deref();
                        if property.label(&["internet", "pref"]).as_deref() != wanted {
                            property.params.retain(|param| param.name != "TYPE");
                            property = property.with_type(wanted);
                        }
                        property
                    }
                    None => Property::new("EMAIL", escape(address))
                        .with_type(email.label.as_deref()),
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
                    Some(mut property) => {
                        let wanted = phone.label.as_deref();
                        if property.label(&["voice", "pref"]).as_deref() != wanted {
                            property.params.retain(|param| param.name != "TYPE");
                            property = property.with_type(wanted);
                        }
                        property
                    }
                    None => Property::new("TEL", escape(number)).with_type(phone.label.as_deref()),
                }
            });
        }
        if fields.organization != held.organization {
            let value = (!fields.organization.is_empty()).then(|| escape(&fields.organization));
            self.set("ORG", value);
        }
        if fields.notes != held.notes {
            let value = (!fields.notes.is_empty()).then(|| escape(&fields.notes));
            self.set("NOTE", value);
        }
        self.set("REV", Some(revision(now)));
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
    fields
        .emails
        .first()
        .map(|email| email.address.clone())
        .or_else(|| fields.phones.first().map(|phone| phone.number.clone()))
        .unwrap_or_else(|| fields.organization.clone())
}

/// `N` for a name written "Given Additional Family": the last word is the
/// family name.
fn structured_name(display: &str) -> String {
    let mut words: Vec<&str> = display.split_whitespace().collect();
    let family = if words.len() > 1 { words.pop() } else { None };
    let given = words.join(" ");
    format!("{};{};;;", escape(family.unwrap_or("")), escape(&given))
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
/// previous one (RFC 6350 §3.2); empty lines are dropped.
fn unfold(text: &str) -> Vec<(usize, String)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines: Vec<(usize, String)> = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        if let Some(rest) = raw.strip_prefix([' ', '\t'])
            && let Some((_, last)) = lines.last_mut()
        {
            last.push_str(rest);
        } else if !raw.trim().is_empty() {
            lines.push((index + 1, raw.to_owned()));
        }
    }
    lines
}

/// `group.NAME;PARAM=value:value` as a property.
fn parse_line(line: &str) -> Option<Property> {
    let end = line.find([':', ';'])?;
    let head = line.get(..end)?;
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
    for (index, ch) in rest.char_indices() {
        match ch {
            '"' => quoted = !quoted,
            ';' if !quoted => {
                params.push(rest.get(start..index)?);
                start = index + 1;
            }
            ':' if !quoted => {
                params.push(rest.get(start..index)?);
                value = rest.get(index + 1..);
                break;
            }
            _ => {}
        }
    }
    let params = params
        .into_iter()
        .filter(|param| !param.is_empty())
        .map(parse_param)
        .collect();
    Some(Property {
        group: group.map(str::to_owned),
        name: name.to_ascii_uppercase(),
        params,
        value: value?.to_owned(),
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
            ';' => parts.push(unescape(&std::mem::take(&mut current))),
            _ => current.push(ch),
        }
    }
    parts.push(unescape(&current));
    parts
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
fn fold(line: &str, out: &mut String) {
    let mut width = 0;
    for ch in line.chars() {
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
