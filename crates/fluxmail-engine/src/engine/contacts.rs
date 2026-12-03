//! The address book: the contacts a person keeps, the ones the engine
//! collects from the mail they send, and the CardDAV server an account
//! syncs them with.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;

use fluxmail_proto::{
    AccountId, Bytes, CardDavSettings, Contact, ContactEmail, ContactFields, ContactId,
    ContactPhone, ContactSource, EmailAddress, Event,
};

use super::Engine;
use crate::vcard::{self, VCard};
use crate::{ContactState, CryptoError, Error, OutboxEntry, SecretSlot, Storage, StoredContact};

mod sync;

pub(crate) use sync::sync_account;

/// How long a name, an organization or a login name may be, in characters.
const MAX_TEXT: usize = 512;
/// How long a contact's notes may be, in characters.
const MAX_NOTES: usize = 64 * 1024;
/// How many addresses and how many phone numbers a contact may have.
const MAX_ENTRIES: usize = 64;
/// How long a CardDAV address may be.
const MAX_URL: usize = 2048;
/// The largest vCard text an import reads.
const MAX_IMPORT: usize = 32 * 1024 * 1024;

const DAY: i64 = 86_400;

impl Engine {
    pub(super) fn contacts(&self, search: &str, limit: u32) -> Result<Vec<Contact>, Error> {
        let terms: Vec<String> = search.split_whitespace().map(str::to_lowercase).collect();
        let found = self.shared.lock()?.contacts(&terms)?;
        let now = self.shared.clock.now();
        Ok(rank(found, &terms, now, limit))
    }

    pub(super) fn contact(&self, id: ContactId) -> Result<Contact, Error> {
        visible(&*self.shared.lock()?, id).map(|stored| stored.contact)
    }

    pub(super) fn export_vcard(&self, ids: &[ContactId]) -> Result<Bytes, Error> {
        let storage = self.shared.lock()?;
        let contacts = if ids.is_empty() {
            let mut all = storage.contacts(&[])?;
            all.retain(|stored| !stored.contact.collected);
            all.sort_by_key(|stored| stored.contact.id);
            all
        } else {
            ids.iter()
                .map(|&id| visible(&*storage, id))
                .collect::<Result<Vec<_>, _>>()?
        };
        drop(storage);
        let now = self.shared.clock.now();
        let cards: Vec<VCard> = contacts
            .iter()
            .map(|stored| card_of(stored, now))
            .collect();
        Ok(Bytes(vcard::serialize_all(&cards).into_bytes()))
    }

    pub(super) fn card_dav(&self, account: AccountId) -> Result<Option<CardDavSettings>, Error> {
        let storage = self.shared.lock()?;
        if storage.account(account)?.is_none() {
            return Err(Error::AccountNotFound(account));
        }
        Ok(storage.card_dav(account)?)
    }

    pub(super) fn add_contact(
        &self,
        fields: ContactFields,
        account: Option<AccountId>,
    ) -> Result<(), Error> {
        let fields = normalize(fields, true)?;
        if fields.name.is_empty() && fields.emails.is_empty() {
            return Err(Error::InvalidContact(
                "a contact needs a name or an address".to_owned(),
            ));
        }
        let uid = new_uid()?;
        let now = self.shared.clock.now();
        let mut storage = self.shared.lock()?;
        let (source, vcard) = match account {
            Some(account) => {
                if storage.account(account)?.is_none() {
                    return Err(Error::AccountNotFound(account));
                }
                if storage.card_dav(account)?.is_none() {
                    return Err(no_card_dav());
                }
                let addressbook = storage
                    .address_books(account)?
                    .into_iter()
                    .next()
                    .map(|book| book.name)
                    .unwrap_or_default();
                let card = VCard::new(&uid, &fields, now).serialize();
                (Some(ContactSource { account, addressbook }), Some(card))
            }
            None => (None, None),
        };
        let mut stored = StoredContact {
            state: if source.is_some() {
                ContactState::Created
            } else {
                ContactState::Clean
            },
            contact: Contact {
                id: ContactId::new(0),
                fields,
                uid,
                collected: false,
                uses: 0,
                last_used: None,
                source,
            },
            link: None,
            vcard,
        };
        absorb_collected(&mut *storage, &mut stored)?;
        storage.insert_contact(&stored)?;
        storage.publish(Event::ContactsChanged);
        Ok(())
    }

    pub(super) fn update_contact(&self, id: ContactId, fields: ContactFields) -> Result<(), Error> {
        let fields = normalize(fields, true)?;
        if fields.name.is_empty() && fields.emails.is_empty() {
            return Err(Error::InvalidContact(
                "a contact needs a name or an address".to_owned(),
            ));
        }
        let now = self.shared.clock.now();
        let mut storage = self.shared.lock()?;
        let mut stored = visible(&*storage, id)?;
        let kept_by_server = stored.link.is_some() || stored.contact.source.is_some();
        stored.vcard = match stored.vcard.take() {
            Some(text) => Some(edited(&text, &stored.contact.uid, &fields, now)),
            None if kept_by_server => {
                Some(VCard::new(&stored.contact.uid, &fields, now).serialize())
            }
            None => None,
        };
        stored.contact.fields = fields;
        stored.contact.collected = false;
        if stored.state == ContactState::Clean && stored.link.is_some() {
            stored.state = ContactState::Modified;
        }
        absorb_collected(&mut *storage, &mut stored)?;
        storage.update_contact(&stored)?;
        storage.publish(Event::ContactsChanged);
        Ok(())
    }

    pub(super) fn remove_contact(&self, id: ContactId) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let mut stored = visible(&*storage, id)?;
        if stored.link.is_some() {
            stored.state = ContactState::Deleted;
            storage.update_contact(&stored)?;
        } else {
            storage.delete_contact(id)?;
        }
        storage.publish(Event::ContactsChanged);
        Ok(())
    }

    pub(super) fn import_vcard(&self, data: Bytes) -> Result<(), Error> {
        if data.0.len() > MAX_IMPORT {
            return Err(Error::InvalidContact(
                "the vCard file is too large to import".to_owned(),
            ));
        }
        let text = std::str::from_utf8(&data.0)
            .map_err(|_| Error::InvalidContact("a vCard file is UTF-8 text".to_owned()))?;
        let cards = VCard::parse_all(text).map_err(|error| Error::InvalidContact(error.to_string()))?;
        let mut incoming = Vec::new();
        for mut card in cards {
            let fields = normalize(card.fields(), false)?;
            if fields.name.is_empty() && fields.emails.is_empty() {
                continue;
            }
            if card.uid().is_none() {
                card.ensure_uid(&new_uid()?);
            }
            incoming.push((card, fields));
        }
        if incoming.is_empty() {
            return Err(Error::InvalidContact(
                "the file holds no contact".to_owned(),
            ));
        }
        let mut storage = self.shared.lock()?;
        let mut by_uid: HashMap<String, StoredContact> = storage
            .contacts(&[])?
            .into_iter()
            .map(|stored| (stored.contact.uid.clone(), stored))
            .collect();
        for (card, fields) in incoming {
            let uid = card.uid().unwrap_or_default();
            let text = card.serialize();
            let mut stored = match by_uid.remove(&uid) {
                Some(mut held) => {
                    held.contact.fields = fields;
                    held.contact.collected = false;
                    held.vcard = Some(text);
                    if held.state == ContactState::Clean && held.link.is_some() {
                        held.state = ContactState::Modified;
                    }
                    held
                }
                None => StoredContact {
                    contact: Contact {
                        id: ContactId::new(0),
                        fields,
                        uid: uid.clone(),
                        collected: false,
                        uses: 0,
                        last_used: None,
                        source: None,
                    },
                    link: None,
                    vcard: Some(text),
                    state: ContactState::Clean,
                },
            };
            absorb_collected(&mut *storage, &mut stored)?;
            if stored.contact.id == ContactId::new(0) {
                stored.contact.id = storage.insert_contact(&stored)?;
            } else {
                storage.update_contact(&stored)?;
            }
            by_uid.insert(uid, stored);
        }
        storage.publish(Event::ContactsChanged);
        Ok(())
    }

    pub(super) fn set_card_dav(
        &self,
        account: AccountId,
        settings: Option<CardDavSettings>,
        password: Option<String>,
    ) -> Result<(), Error> {
        let shared = &self.shared;
        let settings = settings.map(checked_settings).transpose()?;
        if password.as_deref().is_some_and(str::is_empty) {
            return Err(Error::EmptyPassword);
        }
        if settings.is_none() && password.is_some() {
            return Err(Error::InvalidContact(
                "a password needs a CardDAV server".to_owned(),
            ));
        }
        let slot = SecretSlot::CardDavPassword(account);
        let held = {
            let storage = shared.lock()?;
            if storage.account(account)?.is_none() {
                return Err(Error::AccountNotFound(account));
            }
            storage.card_dav(account)?
        };
        let Some(new) = settings else {
            let mut storage = shared.lock()?;
            storage.set_card_dav(account, None)?;
            storage.publish(Event::CardDavChanged {
                account,
                settings: None,
            });
            storage.publish(Event::ContactsChanged);
            drop(storage);
            if held.is_some()
                && let Err(error) = shared.secrets.delete(slot)
            {
                log::warn!("cannot delete the CardDAV password of account {account}: {error}");
            }
            return Ok(());
        };
        // The password first: a server that is kept without its password
        // would be signed in to with the mail credentials.
        let previous = match &password {
            Some(password) => {
                let previous = shared.secrets.get(slot)?;
                shared.secrets.set(slot, password)?;
                Some(previous)
            }
            None => None,
        };
        let moved = held
            .as_ref()
            .is_some_and(|held| held.url != new.url || held.username != new.username);
        let stored = (|| -> Result<(), Error> {
            let mut storage = shared.lock()?;
            if moved {
                // Another server: what the old one held is not this one's.
                storage.set_card_dav(account, None)?;
            }
            storage.set_card_dav(account, Some(&new))?;
            storage.publish(Event::CardDavChanged {
                account,
                settings: Some(new.clone()),
            });
            if moved {
                storage.publish(Event::ContactsChanged);
            }
            Ok(())
        })();
        if let (Err(_), Some(previous)) = (&stored, previous) {
            let restored = match previous {
                Some(previous) => shared.secrets.set(slot, &previous),
                None => shared.secrets.delete(slot),
            };
            if let Err(error) = restored {
                log::warn!("cannot restore the CardDAV password of account {account}: {error}");
            }
        }
        stored
    }

    pub(super) fn sync_contacts(&self, account: AccountId) -> Result<(), Error> {
        {
            let storage = self.shared.lock()?;
            if storage.account(account)?.is_none() {
                return Err(Error::AccountNotFound(account));
            }
            if storage.card_dav(account)?.is_none() {
                return Err(no_card_dav());
            }
        }
        sync_account(&self.shared, account).map(|_| ())
    }
}

fn no_card_dav() -> Error {
    Error::InvalidContact("the account has no CardDAV server".to_owned())
}

/// The contact with `id`, unless there is none or it waits to be removed
/// from its server.
fn visible(storage: &dyn Storage, id: ContactId) -> Result<StoredContact, Error> {
    storage
        .contact(id)?
        .filter(|stored| stored.state != ContactState::Deleted)
        .ok_or(Error::ContactNotFound(id))
}

/// A CardDAV server's settings as they are kept: a URL a login may be sent
/// to, and a login name that is either empty (the account's own) or set.
fn checked_settings(settings: CardDavSettings) -> Result<CardDavSettings, Error> {
    let url = settings.url.trim();
    let invalid = |message: &str| Error::InvalidContact(message.to_owned());
    if url.len() > MAX_URL {
        return Err(invalid("the CardDAV address is too long"));
    }
    let uri: http::Uri = url
        .parse()
        .map_err(|_| invalid("the CardDAV address is not a URL"))?;
    let host = uri
        .host()
        .ok_or_else(|| invalid("the CardDAV address names no server"))?;
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback());
    match uri.scheme_str() {
        Some("https") => {}
        Some("http") if loopback => {}
        _ => return Err(invalid("a CardDAV server needs an https address")),
    }
    let username = match settings.username.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(name) if name.chars().count() > MAX_TEXT => {
            return Err(invalid("the CardDAV login name is too long"));
        }
        Some(name) => Some(name.to_owned()),
    };
    Ok(CardDavSettings {
        url: url.to_owned(),
        username,
    })
}

/// `fields` as they are kept: text trimmed, labels lowercase, empty and
/// repeated entries gone. `strict` refuses what is not an address or is too
/// long; the lenient form (a card from a file or a server) leaves it out.
fn normalize(fields: ContactFields, strict: bool) -> Result<ContactFields, Error> {
    let invalid = |message: String| Error::InvalidContact(message);
    let text = |value: &str, limit: usize, what: &str| -> Result<String, Error> {
        let value = value.trim();
        if value.chars().count() <= limit {
            Ok(value.to_owned())
        } else if strict {
            Err(invalid(format!("the {what} is too long")))
        } else {
            Ok(value.chars().take(limit).collect())
        }
    };
    let label = |label: Option<String>| {
        label
            .map(|label| label.trim().to_lowercase())
            .filter(|label| !label.is_empty())
    };
    let mut emails: Vec<ContactEmail> = Vec::new();
    for email in fields.emails {
        let address = email.address.trim();
        if address.is_empty() {
            continue;
        }
        if EmailAddress::parse(address).is_err() {
            if strict {
                return Err(invalid(format!("{address} is not an email address")));
            }
            continue;
        }
        if emails
            .iter()
            .any(|kept| kept.address.eq_ignore_ascii_case(address))
        {
            continue;
        }
        emails.push(ContactEmail {
            address: address.to_owned(),
            label: label(email.label),
        });
    }
    let mut phones: Vec<ContactPhone> = Vec::new();
    for phone in fields.phones {
        let number = phone.number.trim();
        if number.is_empty() || phones.iter().any(|kept| kept.number == number) {
            continue;
        }
        phones.push(ContactPhone {
            number: number.to_owned(),
            label: label(phone.label),
        });
    }
    if strict && (emails.len() > MAX_ENTRIES || phones.len() > MAX_ENTRIES) {
        return Err(invalid("a contact has too many addresses or numbers".to_owned()));
    }
    emails.truncate(MAX_ENTRIES);
    phones.truncate(MAX_ENTRIES);
    let notes = if fields.notes.chars().count() <= MAX_NOTES {
        fields.notes
    } else if strict {
        return Err(invalid("the notes are too long".to_owned()));
    } else {
        fields.notes.chars().take(MAX_NOTES).collect()
    };
    Ok(ContactFields {
        name: text(&fields.name, MAX_TEXT, "name")?,
        emails,
        phones,
        organization: text(&fields.organization, MAX_TEXT, "organization")?,
        notes,
    })
}

/// The first card of `text` with `fields` applied, or a new card when `text`
/// holds none that can be read.
fn edited(text: &str, uid: &str, fields: &ContactFields, now: i64) -> String {
    match VCard::parse_all(text)
        .ok()
        .and_then(|cards| cards.into_iter().next())
    {
        Some(mut card) => {
            card.ensure_uid(uid);
            card.apply(fields, now);
            card.serialize()
        }
        None => VCard::new(uid, fields, now).serialize(),
    }
}

/// The card to write for `stored`: the one kept with it, which carries the
/// properties the address book does not model, else a new one.
fn card_of(stored: &StoredContact, now: i64) -> VCard {
    stored
        .vcard
        .as_deref()
        .and_then(|text| VCard::parse_all(text).ok())
        .and_then(|cards| cards.into_iter().next())
        .map(|mut card| {
            card.ensure_uid(&stored.contact.uid);
            card
        })
        .unwrap_or_else(|| VCard::new(&stored.contact.uid, &stored.contact.fields, now))
}

/// A card's UID for a contact made here: a random UUID (RFC 4122, version
/// 4) as a URN, as RFC 6350 recommends.
fn new_uid() -> Result<String, Error> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|error| CryptoError::Failed(format!("no random numbers: {error}")))?;
    let mut uid = String::from("urn:uuid:");
    for (index, byte) in bytes.iter().enumerate() {
        let byte = match index {
            6 => (byte & 0x0f) | 0x40,
            8 => (byte & 0x3f) | 0x80,
            _ => *byte,
        };
        if matches!(index, 4 | 6 | 8 | 10) {
            uid.push('-');
        }
        for digit in [byte >> 4, byte & 0x0f] {
            // A nibble is a hexadecimal digit.
            uid.push(char::from_digit(u32::from(digit), 16).unwrap_or('0'));
        }
    }
    Ok(uid)
}

// ------------------------------------------------------------------ ranking

/// How much a contact's use counts, by how long ago it was last used: the
/// weights of Firefox's frecency.
fn recency_weight(age: i64) -> u64 {
    match age {
        age if age <= 4 * DAY => 100,
        age if age <= 14 * DAY => 70,
        age if age <= 31 * DAY => 50,
        age if age <= 90 * DAY => 30,
        _ => 10,
    }
}

/// How often and how recently the person wrote to `contact`.
fn frecency(contact: &Contact, now: i64) -> u64 {
    let Some(last) = contact.last_used else {
        return 0;
    };
    u64::from(contact.uses).saturating_mul(recency_weight(now.saturating_sub(last).max(0)))
}

/// The lowercase text a search looks in.
struct Haystack {
    name: String,
    addresses: Vec<String>,
    organization: String,
    phones: Vec<String>,
}

impl Haystack {
    fn of(fields: &ContactFields) -> Self {
        Self {
            name: fields.name.to_lowercase(),
            addresses: fields
                .emails
                .iter()
                .map(|email| email.address.to_lowercase())
                .collect(),
            organization: fields.organization.to_lowercase(),
            phones: fields
                .phones
                .iter()
                .map(|phone| phone.number.to_lowercase())
                .collect(),
        }
    }

    /// How well `term` matches: 3 when the name or an address starts with
    /// it, 2 when a word of the name or a part of an address does (an
    /// address splits at `.`, `-`, `_`, `+` and `@`), 1 when a word of the
    /// organization or a phone number does, `None` when nothing does.
    fn tier(&self, term: &str) -> Option<u32> {
        let words = |text: &str| -> bool {
            text.split(|c: char| !c.is_alphanumeric())
                .any(|word| word.starts_with(term))
        };
        if self.name.starts_with(term)
            || self.addresses.iter().any(|address| address.starts_with(term))
        {
            Some(3)
        } else if words(&self.name)
            || self.addresses.iter().any(|address| {
                address
                    .split(['.', '-', '_', '+', '@'])
                    .any(|part| part.starts_with(term))
            })
        {
            Some(2)
        } else if words(&self.organization)
            || self.phones.iter().any(|phone| phone.starts_with(term))
        {
            Some(1)
        } else {
            None
        }
    }
}

/// `found` that every one of `terms` matches, best first: a contact the
/// person saved before a collected one, then the one a term matches closest,
/// then by frecency, then by name. At most `limit` of them.
fn rank(found: Vec<StoredContact>, terms: &[String], now: i64, limit: u32) -> Vec<Contact> {
    let limit = if limit == 0 || limit > Engine::MAX_PAGE_SIZE {
        Engine::MAX_PAGE_SIZE
    } else {
        limit
    };
    let mut ranked: Vec<_> = found
        .into_iter()
        .filter(|stored| stored.state != ContactState::Deleted)
        .filter_map(|stored| {
            let contact = stored.contact;
            let haystack = Haystack::of(&contact.fields);
            let mut relevance = 0u32;
            for term in terms {
                relevance = relevance.saturating_add(haystack.tier(term)?);
            }
            let key = (
                contact.collected,
                Reverse(relevance),
                Reverse(frecency(&contact, now)),
                haystack.name,
                contact.id,
            );
            Some((key, contact))
        })
        .collect();
    ranked.sort_by(|(left, _), (right, _)| left.cmp(right));
    ranked
        .into_iter()
        .take(usize::try_from(limit).unwrap_or(usize::MAX))
        .map(|(_, contact)| contact)
        .collect()
}

// --------------------------------------------------------------- collecting

/// The contact that holds `address` (compared without regard to case): the
/// one the person saved, else the first collected.
fn holder(storage: &dyn Storage, address: &str) -> Result<Option<StoredContact>, Error> {
    let mut holders: Vec<StoredContact> = storage
        .contacts(&[address.to_lowercase()])?
        .into_iter()
        .filter(|stored| {
            stored
                .contact
                .fields
                .emails
                .iter()
                .any(|email| email.address.eq_ignore_ascii_case(address))
        })
        .collect();
    holders.sort_by_key(|stored| (stored.contact.collected, stored.contact.id));
    Ok(holders.into_iter().next())
}

/// Folds the contacts the engine collected for an address `stored` holds
/// into `stored`, which the person made or a server sent: the person has
/// one contact for the address, with the uses it had collected.
fn absorb_collected(storage: &mut dyn Storage, stored: &mut StoredContact) -> Result<(), Error> {
    for email in stored.contact.fields.emails.clone() {
        let collected: Vec<StoredContact> = storage
            .contacts(&[email.address.to_lowercase()])?
            .into_iter()
            .filter(|other| {
                other.contact.collected
                    && other.contact.id != stored.contact.id
                    && other
                        .contact
                        .fields
                        .emails
                        .iter()
                        .any(|held| held.address.eq_ignore_ascii_case(&email.address))
            })
            .collect();
        for other in collected {
            stored.contact.uses = stored.contact.uses.saturating_add(other.contact.uses);
            stored.contact.last_used = stored.contact.last_used.max(other.contact.last_used);
            storage.delete_contact(other.contact.id)?;
        }
    }
    Ok(())
}

/// Records that the person sent `entry`: every recipient, and the sender of
/// the message it answers, gets a use now. A person without a contact gets
/// a collected one. Returns whether any contact changed. The person's own
/// addresses are not collected.
pub(crate) fn record_sent(
    storage: &mut dyn Storage,
    entry: &OutboxEntry,
    now: i64,
) -> Result<bool, Error> {
    let mut people: Vec<(String, Option<String>)> = Vec::new();
    let mut add = |address: &str, name: Option<&str>| {
        let address = address.trim();
        if !address.is_empty()
            && !people
                .iter()
                .any(|(known, _)| known.eq_ignore_ascii_case(address))
        {
            let name = name
                .map(str::trim)
                .filter(|name| !name.is_empty() && name.chars().count() <= MAX_TEXT)
                .map(str::to_owned);
            people.push((address.to_owned(), name));
        }
    };
    for address in &entry.envelope.recipients {
        let name = entry
            .item
            .to
            .iter()
            .find(|to| to.address.eq_ignore_ascii_case(address))
            .and_then(|to| to.name.as_deref());
        add(address, name);
    }
    if let Some(original) = entry.reply_of
        && let Some(from) = storage
            .summaries(&[original])?
            .into_iter()
            .next()
            .and_then(|summary| summary.from)
    {
        add(&from.address, from.name.as_deref());
    }
    if people.is_empty() {
        return Ok(false);
    }
    let mut own: HashSet<String> = storage
        .accounts()?
        .into_iter()
        .map(|account| account.address.as_str().to_lowercase())
        .collect();
    own.extend(
        storage
            .identities(None)?
            .into_iter()
            .map(|identity| identity.address.as_str().to_lowercase()),
    );
    let mut changed = false;
    for (address, name) in people {
        if own.contains(&address.to_lowercase()) {
            continue;
        }
        match holder(storage, &address)? {
            Some(mut stored) => {
                stored.contact.uses = stored.contact.uses.saturating_add(1);
                stored.contact.last_used = Some(now);
                if stored.contact.collected
                    && stored.contact.fields.name.is_empty()
                    && let Some(name) = name
                {
                    stored.contact.fields.name = name;
                }
                storage.update_contact(&stored)?;
            }
            None => {
                let fields = ContactFields {
                    name: name.unwrap_or_default(),
                    emails: vec![ContactEmail {
                        address,
                        label: None,
                    }],
                    ..ContactFields::default()
                };
                storage.insert_contact(&StoredContact {
                    contact: Contact {
                        id: ContactId::new(0),
                        fields,
                        uid: new_uid()?,
                        collected: true,
                        uses: 1,
                        last_used: Some(now),
                        source: None,
                    },
                    link: None,
                    vcard: None,
                    state: ContactState::Clean,
                })?;
            }
        }
        changed = true;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests;
