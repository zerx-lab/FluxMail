use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    rc::Rc,
};

use fluxmail_proto::{
    ContactAddress, ContactDate, ContactEmail, ContactFields, ContactPhone, ContactUrl,
    EmailAddress,
};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    ui::{self, Icon, Variant},
};

const MAX_ENTRIES: usize = 64;
const LABEL_WIDTH: Points = px(108.0);

#[derive(Clone, Copy)]
pub(super) struct Form {
    extra: Signal<bool>,
    name: Signal<String>,
    photo: Signal<Option<fluxmail_proto::ContactPhoto>>,
    given_name: Signal<String>,
    family_name: Signal<String>,
    nickname: Signal<String>,
    organization: Signal<String>,
    department: Signal<String>,
    title: Signal<String>,
    notes: Signal<String>,
    birthday: Signal<String>,
    anniversary: Signal<String>,
    emails: Rows<Labeled>,
    phones: Rows<Labeled>,
    urls: Rows<Labeled>,
    addresses: Rows<Postal>,
    categories: Rows<Signal<String>>,
}

impl Form {
    pub(super) fn new(fields: &ContactFields) -> Self {
        let emails = Rows::new(
            fields
                .emails
                .iter()
                .map(|email| Labeled::new(&email.address, email.label.as_deref())),
        );
        if fields.emails.is_empty() {
            emails.push(Labeled::empty());
        }
        Self {
            extra: signal(false),
            name: field(&fields.name),
            photo: signal(fields.photo.clone()),
            given_name: field(&fields.given_name),
            family_name: field(&fields.family_name),
            nickname: field(&fields.nickname),
            organization: field(&fields.organization),
            department: field(fields.department.as_deref().unwrap_or_default()),
            title: field(&fields.title),
            notes: field(&fields.notes),
            birthday: signal(date_text(fields.birthday)),
            anniversary: signal(date_text(fields.anniversary)),
            emails,
            phones: Rows::new(
                fields
                    .phones
                    .iter()
                    .map(|phone| Labeled::new(&phone.number, phone.label.as_deref())),
            ),
            urls: Rows::new(
                fields
                    .urls
                    .iter()
                    .map(|url| Labeled::new(&url.url, url.label.as_deref())),
            ),
            addresses: Rows::new(fields.addresses.iter().map(Postal::new)),
            categories: Rows::new(fields.categories.iter().map(|name| field(name))),
        }
    }

    pub(super) fn dirty(self, original: &ContactFields) -> bool {
        let current = self.fields(original);
        !same_fields(&current, original)
            || self.photo.with_untracked(|photo| photo != &original.photo)
            || self
                .birthday
                .with_untracked(|value| *value != date_text(original.birthday))
            || self
                .anniversary
                .with_untracked(|value| *value != date_text(original.anniversary))
    }

    pub(super) fn finish(self, original: &ContactFields) -> Result<ContactFields, &'static str> {
        let mut fields = self.fields(original);
        validate(&mut fields, original)?;
        self.finish_details(&mut fields, original)
            .inspect_err(|_| self.extra.set(true))?;
        fields.photo = self.photo.get_untracked();
        Ok(fields)
    }

    fn finish_details(
        self,
        fields: &mut ContactFields,
        original: &ContactFields,
    ) -> Result<(), &'static str> {
        validate_details(fields)?;
        fields.birthday = self
            .birthday
            .with_untracked(|value| edited_date(value, original.birthday))
            .map_err(|()| "contact_editor.invalid_birthday")?;
        fields.anniversary = self
            .anniversary
            .with_untracked(|value| edited_date(value, original.anniversary))
            .map_err(|()| "contact_editor.invalid_anniversary")?;
        Ok(())
    }

    fn fields(self, original: &ContactFields) -> ContactFields {
        let unit = self.department.get_untracked();
        ContactFields {
            name: self.name.get_untracked(),
            given_name: self.given_name.get_untracked(),
            family_name: self.family_name.get_untracked(),
            nickname: self.nickname.get_untracked(),
            organization: self.organization.get_untracked(),
            department: (original.department.is_some() || !unit.trim().is_empty()).then_some(unit),
            title: self.title.get_untracked(),
            notes: self.notes.get_untracked(),
            emails: self.emails.collect(|row| {
                row.value()
                    .map(|(address, label)| ContactEmail { address, label })
            }),
            phones: self.phones.collect(|row| {
                row.value()
                    .map(|(number, label)| ContactPhone { number, label })
            }),
            urls: self
                .urls
                .collect(|row| row.value().map(|(url, label)| ContactUrl { url, label })),
            addresses: self.addresses.collect(Postal::value),
            categories: self.categories.collect(|row| {
                row.with_untracked(|value| (!value.trim().is_empty()).then(|| value.clone()))
            }),
            ..ContactFields::default()
        }
    }

    pub(super) fn content(
        self,
        locked: impl Fn() -> bool + Copy + 'static,
        edited: impl Fn() + Copy + 'static,
        submit: Rc<dyn Fn()>,
    ) -> impl IntoElement {
        let extra = self.extra;
        let submit = stored(submit);
        let field = move |label, value| {
            ui::text_field(label, value)
                .disabled(locked)
                .on_edit(edited)
                .on_submit(move || (submit.get())())
        };
        view()
            .gap_5()
            .child(
                view()
                    .gap_3()
                    .child(super::photo::picker(self.photo, locked, edited))
                    .child(field("contact_editor.name", self.name).auto_focus())
                    .child(field("contact_editor.organization", self.organization))
                    .child(pair(
                        field("contacts.team.department", self.department),
                        field("contact_editor.title", self.title),
                    )),
            )
            .child(self.emails.content(
                RowLabels::new(
                    "contact_editor.emails",
                    "contact_editor.add_email",
                    "contact_editor.remove_email",
                ),
                locked,
                edited,
                Labeled::empty,
                move |row| {
                    labeled(
                        field("contact_editor.email", row.value).email(),
                        field("contact_editor.label", row.label),
                    )
                },
            ))
            .child(self.phones.content(
                RowLabels::new(
                    "contact_editor.phones",
                    "contact_editor.add_phone",
                    "contact_editor.remove_phone",
                ),
                locked,
                edited,
                Labeled::empty,
                move |row| {
                    labeled(
                        field("contact_editor.phone", row.value).phone(),
                        field("contact_editor.label", row.label),
                    )
                },
            ))
            // Return breaks the line here, so it does not save.
            .child(
                ui::text_field("contact_editor.notes", self.notes)
                    .disabled(locked)
                    .on_edit(edited)
                    .multiline(),
            )
            .child(
                view()
                    .gap_4()
                    .child(
                        ui::button(Variant::Ghost, move || {
                            if extra.get() {
                                nsh_core::t!("contact_editor.hide_details")
                            } else {
                                nsh_core::t!("contact_editor.show_details")
                            }
                        })
                        .self_start()
                        .disabled(locked)
                        .on_press(move || extra.update(|open| *open = !*open)),
                    )
                    .child(when(extra, move || {
                        view()
                            .gap_5()
                            .child(pair(
                                field("contact_editor.given_name", self.given_name),
                                field("contact_editor.family_name", self.family_name),
                            ))
                            .child(field("contact_editor.nickname", self.nickname))
                            .child(pair(
                                field("contact_editor.birthday", self.birthday)
                                    .placeholder("contact_editor.date_format"),
                                field("contact_editor.anniversary", self.anniversary)
                                    .placeholder("contact_editor.date_format"),
                            ))
                            .child(self.urls.content(
                                RowLabels::new(
                                    "contact_editor.websites",
                                    "contact_editor.add_website",
                                    "contact_editor.remove_website",
                                ),
                                locked,
                                edited,
                                Labeled::empty,
                                move |row| {
                                    labeled(
                                        field("contact_editor.website", row.value).code(),
                                        field("contact_editor.label", row.label),
                                    )
                                },
                            ))
                            .child(self.addresses.content(
                                RowLabels::new(
                                    "contact_editor.addresses",
                                    "contact_editor.add_address",
                                    "contact_editor.remove_address",
                                ),
                                locked,
                                edited,
                                || Postal::new(&ContactAddress::default()),
                                move |row| row.content(field),
                            ))
                            .child(self.categories.content(
                                RowLabels::new(
                                    "contact_editor.categories",
                                    "contact_editor.add_category",
                                    "contact_editor.remove_category",
                                ),
                                locked,
                                edited,
                                || signal(String::new()),
                                move |value| field("contact_editor.category", value),
                            ))
                    })),
            )
    }
}

fn field(value: &str) -> Signal<String> {
    signal(value.to_owned())
}

fn pair(left: impl IntoElement, right: impl IntoElement) -> View {
    let wide = || !ui::is_compact();
    view()
        .gap_3()
        .style_when(wide, |s| s.flex_row())
        .child(view().style_when(wide, |s| s.flex_1()).child(left))
        .child(view().style_when(wide, |s| s.flex_1()).child(right))
}

fn labeled(value: impl IntoElement, label: impl IntoElement) -> View {
    view()
        .flex_row()
        .gap_2()
        .items_start()
        .child(view().flex_1().min_w(px(0.0)).child(value))
        .child(view().w(LABEL_WIDTH).child(label))
}

#[derive(Clone, Copy, PartialEq)]
struct Labeled {
    value: Signal<String>,
    label: Signal<String>,
}

impl Labeled {
    fn new(value: &str, label: Option<&str>) -> Self {
        Self {
            value: field(value),
            label: field(label.unwrap_or_default()),
        }
    }

    fn empty() -> Self {
        Self::new("", None)
    }

    fn value(self) -> Option<(String, Option<String>)> {
        self.value.with_untracked(|value| {
            let label = self
                .label
                .with_untracked(|label| (!label.trim().is_empty()).then(|| label.clone()));
            (!value.trim().is_empty() || label.is_some()).then(|| (value.clone(), label))
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Postal {
    label: Signal<String>,
    street: Signal<String>,
    extended: Signal<String>,
    po_box: Signal<String>,
    locality: Signal<String>,
    region: Signal<String>,
    postal_code: Signal<String>,
    country: Signal<String>,
}

impl Postal {
    fn new(address: &ContactAddress) -> Self {
        Self {
            label: field(address.label.as_deref().unwrap_or_default()),
            street: field(&address.street),
            extended: field(&address.extended),
            po_box: field(&address.po_box),
            locality: field(&address.locality),
            region: field(&address.region),
            postal_code: field(&address.postal_code),
            country: field(&address.country),
        }
    }

    fn value(self) -> Option<ContactAddress> {
        let label = self
            .label
            .with_untracked(|value| (!value.trim().is_empty()).then(|| value.clone()));
        let row = ContactAddress {
            label,
            street: self.street.get_untracked(),
            extended: self.extended.get_untracked(),
            po_box: self.po_box.get_untracked(),
            locality: self.locality.get_untracked(),
            region: self.region.get_untracked(),
            postal_code: self.postal_code.get_untracked(),
            country: self.country.get_untracked(),
        };
        (!row.is_empty() || row.label.is_some()).then_some(row)
    }

    fn content<E: IntoElement>(self, field: impl Fn(&'static str, Signal<String>) -> E) -> View {
        view()
            .gap_3()
            .child(labeled(
                field("contact_editor.street", self.street),
                field("contact_editor.label", self.label),
            ))
            .child(pair(
                field("contact_editor.extended", self.extended),
                field("contact_editor.po_box", self.po_box),
            ))
            .child(pair(
                field("contact_editor.locality", self.locality),
                field("contact_editor.region", self.region),
            ))
            .child(pair(
                field("contact_editor.postal_code", self.postal_code),
                field("contact_editor.country", self.country),
            ))
    }
}

#[derive(Clone, Copy)]
struct Rows<T: 'static> {
    items: Signal<Vec<(usize, T)>>,
    next: Stored<usize>,
    owner: Owner,
}

#[derive(Clone, Copy)]
struct RowLabels {
    heading: &'static str,
    add: &'static str,
    remove: &'static str,
}

impl RowLabels {
    const fn new(heading: &'static str, add: &'static str, remove: &'static str) -> Self {
        Self {
            heading,
            add,
            remove,
        }
    }
}

impl<T: Copy + PartialEq + 'static> Rows<T> {
    fn new(values: impl Iterator<Item = T>) -> Self {
        let items: Vec<_> = values.enumerate().collect();
        Self {
            next: stored(items.len()),
            items: signal(items),
            owner: Owner::current(),
        }
    }

    fn push(self, value: T) {
        let id = self.next.with(|next| {
            let id = *next;
            *next += 1;
            id
        });
        self.items.update(|items| items.push((id, value)));
    }

    fn collect<V>(self, map: impl Fn(T) -> Option<V>) -> Vec<V> {
        self.items
            .with_untracked(|items| items.iter().filter_map(|(_, value)| map(*value)).collect())
    }

    fn content<E: IntoElement + 'static>(
        self,
        labels: RowLabels,
        locked: impl Fn() -> bool + Copy + 'static,
        edited: impl Fn() + Copy + 'static,
        seed: impl Fn() -> T + 'static,
        render: impl Fn(T) -> E + 'static,
    ) -> View {
        view()
            .gap_3()
            .child(ui::caption(tr(labels.heading)).role(AccessibilityRole::Header))
            .child(each(
                self.items,
                |(id, _)| *id,
                move |item, index| {
                    let (id, value) = item.get_untracked();
                    view()
                        .flex_row()
                        .items_end()
                        .gap_2()
                        .child(view().flex_1().min_w(px(0.0)).child(render(value)))
                        .child(
                            ui::header_button(Icon::Close, "contact_editor.remove_row", || false)
                                .accessibility_label(move || {
                                    let number = index.get() + 1;
                                    Some(nsh_core::t!(labels.remove, number = number).into())
                                })
                                .disabled(locked)
                                .on_press(move || {
                                    if !locked() {
                                        self.items
                                            .update(|items| items.retain(|(key, _)| *key != id));
                                        edited();
                                    }
                                }),
                        )
                },
            ))
            .child(
                ui::icon_label_button(Variant::Ghost, Icon::Plus, tr(labels.add))
                    .self_start()
                    .disabled(move || {
                        locked() || self.items.with(|items| items.len() >= MAX_ENTRIES)
                    })
                    .on_press(move || {
                        if !locked() && self.items.with_untracked(|items| items.len() < MAX_ENTRIES)
                        {
                            self.push(self.owner.run(&seed));
                            edited();
                        }
                    }),
            )
    }
}

fn same_fields(fields: &ContactFields, original: &ContactFields) -> bool {
    fields.name == original.name
        && fields.given_name == original.given_name
        && fields.family_name == original.family_name
        && fields.nickname == original.nickname
        && fields.organization == original.organization
        && fields.department == original.department
        && fields.title == original.title
        && fields.notes == original.notes
        && fields.emails == original.emails
        && fields.phones == original.phones
        && fields.urls == original.urls
        && fields.addresses == original.addresses
        && fields.categories == original.categories
}

fn validate(fields: &mut ContactFields, original: &ContactFields) -> Result<(), &'static str> {
    if [&fields.name, &fields.given_name, &fields.family_name]
        .into_iter()
        .all(|name| name.trim().is_empty())
        && fields.emails.is_empty()
    {
        return Err("contact_editor.name_or_email");
    }
    let mut emails = HashSet::new();
    for email in &mut fields.emails {
        let address = email.address.trim();
        let local_ok = address.split_once('@').is_some_and(|(local, _)| {
            local.split('.').all(|atom| {
                !atom.is_empty()
                    && atom.chars().all(|ch| {
                        ch.is_alphanumeric()
                            || "!#$%&'*+-/=?^_`{|}~".contains(ch)
                            || (!ch.is_ascii() && !ch.is_whitespace() && !ch.is_control())
                    })
            })
        });
        let existing = original.emails.iter().any(|old| old.address == address);
        if !existing && (!local_ok || EmailAddress::parse(address).is_err()) {
            return Err("contact_editor.invalid_email");
        }
        if !emails.insert(address.to_ascii_lowercase()) {
            return Err("contact_editor.duplicate_email");
        }
        trim(&mut email.address);
    }
    let mut phones = HashMap::new();
    for phone in &fields.phones {
        let number = phone.number.trim();
        let existing = original.phones.iter().any(|old| old.number == number);
        if !existing
            && (!number.chars().any(char::is_numeric) || number.chars().any(char::is_control))
        {
            return Err("contact_editor.invalid_phone");
        }
        match phones.entry(phone_key(number)) {
            Entry::Vacant(entry) => {
                entry.insert(1);
            }
            Entry::Occupied(mut entry) => {
                *entry.get_mut() += 1;
                let inherited = original
                    .phones
                    .iter()
                    .filter(|old| phone_key(&old.number) == *entry.key())
                    .count();
                if *entry.get() > inherited {
                    return Err("contact_editor.duplicate_phone");
                }
            }
        }
    }
    Ok(())
}

fn validate_details(fields: &ContactFields) -> Result<(), &'static str> {
    let mut urls = HashSet::new();
    for url in &fields.urls {
        let address = url.url.trim();
        if address.is_empty()
            || address
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
        {
            return Err("contact_editor.invalid_website");
        }
        if !urls.insert(address) {
            return Err("contact_editor.duplicate_website");
        }
    }
    if fields.addresses.iter().any(|address| address.is_empty()) {
        return Err("contact_editor.invalid_postal");
    }
    let mut categories = HashSet::new();
    for category in &fields.categories {
        if !categories.insert(category.trim().to_ascii_lowercase()) {
            return Err("contact_editor.duplicate_category");
        }
    }
    Ok(())
}

fn phone_key(number: &str) -> String {
    number
        .chars()
        .filter(|ch| !ch.is_whitespace() && !matches!(ch, '-' | '.' | '(' | ')'))
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

fn trim(value: &mut String) {
    let end = value.trim_end().len();
    let start = end - value.trim().len();
    value.truncate(end);
    drop(value.drain(..start));
}

fn date_text(date: Option<ContactDate>) -> String {
    date.map_or_else(String::new, |ContactDate { year, month, day }| match year {
        Some(year) => format!("{year:04}-{month:02}-{day:02}"),
        None => format!("{month:02}-{day:02}"),
    })
}

fn edited_date(raw: &str, original: Option<ContactDate>) -> Result<Option<ContactDate>, ()> {
    if raw == date_text(original) {
        return Ok(original);
    }
    parse_date(raw)
}

fn parse_date(raw: &str) -> Result<Option<ContactDate>, ()> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let mut parts = raw.rsplit('-');
    let short = |part: &str| -> Option<u8> {
        (part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| part.parse::<u8>().ok())
            .flatten()
    };
    let day = parts.next().and_then(short).ok_or(())?;
    let month = parts.next().and_then(short).ok_or(())?;
    let year = match parts.next() {
        None => None,
        Some(value) if value.len() == 4 && value.bytes().all(|byte| byte.is_ascii_digit()) => {
            Some(value.parse::<u16>().map_err(|_| ())?)
        }
        Some(_) => return Err(()),
    };
    let date = ContactDate { year, month, day };
    let leap_day = month == 2 && day == 29;
    if parts.next().is_some()
        || !date.is_valid()
        || year == Some(0)
        || (leap_day
            && year.is_some_and(|y| {
                !y.is_multiple_of(4) || (y.is_multiple_of(100) && !y.is_multiple_of(400))
            }))
    {
        return Err(());
    }
    Ok(Some(date))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn different_labels_cannot_hide_a_duplicate_email() {
        let mut fields = ContactFields {
            emails: vec![
                ContactEmail {
                    address: "Ada@Example.com".to_owned(),
                    label: Some("work".to_owned()),
                },
                ContactEmail {
                    address: " ada@example.COM ".to_owned(),
                    label: Some("home".to_owned()),
                },
            ],
            ..Default::default()
        };
        assert_eq!(
            validate(&mut fields, &ContactFields::default()),
            Err("contact_editor.duplicate_email")
        );
    }

    #[test]
    fn an_address_must_not_contain_mailbox_display_syntax() {
        let mut fields = ContactFields {
            emails: vec![ContactEmail {
                address: "<ada@example.com".to_owned(),
                label: None,
            }],
            ..Default::default()
        };
        assert_eq!(
            validate(&mut fields, &ContactFields::default()),
            Err("contact_editor.invalid_email")
        );
    }

    #[test]
    fn phone_formatting_does_not_hide_a_duplicate_but_extensions_do() {
        let mut fields = ContactFields {
            name: "Ada".to_owned(),
            phones: vec![
                ContactPhone {
                    number: "+1 (202) 555-0114".to_owned(),
                    label: None,
                },
                ContactPhone {
                    number: "+12025550114".to_owned(),
                    label: None,
                },
            ],
            ..Default::default()
        };
        let original = ContactFields::default();
        assert_eq!(
            validate(&mut fields, &original),
            Err("contact_editor.duplicate_phone")
        );
        fields.phones.last_mut().unwrap().number.push_str(" ext. 5");
        assert_eq!(validate(&mut fields, &original), Ok(()));
    }

    #[test]
    fn importing_an_existing_number_does_not_allow_adding_a_duplicate() {
        let original = ContactFields {
            name: "Ada".into(),
            phones: vec![ContactPhone {
                number: "202-555-0114".into(),
                label: Some("home".into()),
            }],
            ..Default::default()
        };
        let mut edited = original.clone();
        edited.phones.push(ContactPhone {
            number: "202-555-0114".into(),
            label: Some("work".into()),
        });

        assert_eq!(
            validate(&mut edited, &original),
            Err("contact_editor.duplicate_phone"),
        );
    }

    #[test]
    fn yearless_leap_birthdays_remain_distinct_from_dated_birthdays() {
        assert_eq!(
            parse_date("02-29"),
            Ok(Some(ContactDate {
                year: None,
                month: 2,
                day: 29
            }))
        );
        assert_eq!(parse_date("1900-02-29"), Err(()));
        assert_eq!(
            parse_date("2000-02-29"),
            Ok(Some(ContactDate {
                year: Some(2000),
                month: 2,
                day: 29
            }))
        );
        assert_eq!(parse_date("1980-04-31"), Err(()));
    }
}
