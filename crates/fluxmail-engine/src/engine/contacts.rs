//! The address book: the contacts a person keeps, the ones the engine
//! collects from mail, and the CardDAV server an account syncs them with.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::Arc;

use fluxmail_proto::{
    AccountId, Bytes, CardDavSettings, Contact, ContactAddress, ContactDate, ContactEmail,
    ContactFields, ContactGroup, ContactId, ContactPhone, ContactPhoto, ContactSource,
    ContactSummary, ContactUrl, EmailAddress, Event, MailboxRole, MessageId, MessageSummary,
    ServerSettings,
};
use sha2::{Digest, Sha256};

use super::Engine;
use super::outgoing::made_by_engine;
use crate::driver;
use crate::shared::Shared;
use crate::vcard::{self, VCard};
use crate::{
    ContactState, CryptoError, Error, GeneratedAddress, OutboxEntry, RemoteError, RemoteErrorKind,
    SecretSlot, Storage, StoredContact,
};

mod discovery;
mod import;
mod merge;
mod queries;
mod review;
mod roster;
pub(super) use roster::key as roster_address;
mod sync;

pub(super) use merge::MergeCheck;
pub(crate) use sync::{Claim, Claims, start_sync, sync_account};

/// How many messages one history scan step reads.
const CONTACT_SCAN_BATCH: u32 = 200;

/// How long a name, an organization or a login name may be, in characters.
const MAX_TEXT: usize = 512;
/// How long a contact's notes may be, in characters.
const MAX_NOTES: usize = 64 * 1024;
/// How many addresses, phone numbers, postal addresses, web addresses and
/// categories a contact may have.
const MAX_ENTRIES: usize = 64;
/// The largest photo a contact keeps, in bytes.
const MAX_PHOTO: usize = 5 * 1024 * 1024;
/// How long a CardDAV address may be.
const MAX_URL: usize = 2048;

const DAY: i64 = 86_400;

impl Engine {
    pub(super) fn remember_recipients(&self) -> Result<bool, Error> {
        Ok(self.shared.lock()?.remember_recipients()?)
    }

    pub(super) fn set_remember_recipients(&self, enabled: bool) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        storage.set_remember_recipients(enabled)?;
        storage.publish(Event::ContactsChanged);
        Ok(())
    }

    pub(super) fn forgotten_addresses(&self) -> Result<Vec<String>, Error> {
        Ok(self.shared.lock()?.forgotten_addresses()?)
    }

    /// Lets mail collect `addresses` again and collects them at once from
    /// the mail already on this device, as history would have.
    pub(super) fn restore_forgotten_addresses(&self, addresses: &[String]) -> Result<(), Error> {
        let only: HashSet<String> = addresses
            .iter()
            .map(|address| address.trim().to_lowercase())
            .filter(|address| !address.is_empty())
            .collect();
        if only.is_empty() {
            return Ok(());
        }
        let list: Vec<String> = only.iter().cloned().collect();
        let (accounts, collect) = {
            let mut storage = self.shared.lock()?;
            storage.unforget_addresses(&list)?;
            (storage.accounts()?, storage.remember_recipients()?)
        };
        if collect {
            let now = self.shared.clock.now();
            let batch = usize::try_from(CONTACT_SCAN_BATCH).unwrap_or(usize::MAX);
            for account in accounts {
                let mut cursor = MessageId::new(0);
                loop {
                    // One batch per lock, so syncing goes on between them.
                    let mut storage = self.shared.lock()?;
                    let messages = storage.contact_mail(account.id, cursor, CONTACT_SCAN_BATCH)?;
                    let Some(last) = messages.last().map(|message| message.id) else {
                        break;
                    };
                    record_messages(&mut *storage, &messages, now, Collection::Seed, Some(&only))?;
                    if messages.len() < batch {
                        break;
                    }
                    cursor = last;
                }
            }
        }
        self.shared.lock()?.publish(Event::ContactsChanged);
        Ok(())
    }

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
            all.extend(storage.contact_groups()?);
            all.sort_by_key(|stored| stored.contact.id);
            all
        } else {
            ids.iter()
                .map(|&id| stored_visible(&*storage, id))
                .collect::<Result<Vec<_>, _>>()?
        };
        drop(storage);
        let now = self.shared.clock.now();
        let cards: Vec<VCard> = contacts.iter().map(|stored| card_of(stored, now)).collect();
        Ok(Bytes(vcard::serialize_all(&cards).into_bytes()))
    }

    pub(super) fn card_dav(&self, account: AccountId) -> Result<Option<CardDavSettings>, Error> {
        let storage = self.shared.lock()?;
        if storage.account(account)?.is_none() {
            return Err(Error::AccountNotFound(account));
        }
        Ok(storage.card_dav(account)?)
    }

    /// Adds a contact and returns its UID: `uid`, which no contact or group
    /// may have yet, else a new one.
    pub(super) fn add_contact(
        &self,
        fields: ContactFields,
        account: Option<AccountId>,
        group: Option<ContactId>,
        uid: Option<String>,
    ) -> Result<String, Error> {
        let fields = normalize(fields, true)?;
        if fields.name.is_empty() && fields.emails.is_empty() {
            return Err(Error::InvalidContact(
                "a contact needs a name or an address".to_owned(),
            ));
        }
        let uid = match uid {
            Some(uid) => uid,
            None => new_uid()?,
        };
        let now = self.shared.clock.now();
        let mut storage = self.shared.lock()?;
        let group = group.map(|id| visible_group(&*storage, id)).transpose()?;
        let source = match group
            .as_ref()
            .and_then(|group| group.contact.source.clone())
        {
            Some(source) if Some(source.account) == account => Some(source),
            Some(_) => {
                return Err(Error::InvalidContact(
                    "the group is in another address book".to_owned(),
                ));
            }
            None => new_source(&*storage, account, false)?,
        };
        let state = if source.is_some() {
            ContactState::Created
        } else {
            ContactState::Clean
        };
        let vcard = source
            .as_ref()
            .map(|_| VCard::new(&uid, &fields, now).serialize());
        let mut stored = StoredContact {
            state,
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
            members: None,
        };
        absorb_collected(&mut *storage, &mut stored)?;
        storage.insert_contact(&stored)?;
        if let Some(group) = group {
            let mut keys = group.members.clone().unwrap_or_default();
            keys.push(vcard::member_key(&stored.contact.uid));
            write_members(&mut *storage, group, keys, now)?;
        }
        storage.publish(Event::ContactsChanged);
        Ok(stored.contact.uid)
    }

    pub(super) fn update_contact(
        &self,
        id: ContactId,
        original: Option<&Contact>,
        mut fields: ContactFields,
    ) -> Result<(), Error> {
        let now = self.shared.clock.now();
        let mut storage = self.shared.lock()?;
        let mut stored = contact_for_mutation(&*storage, id, original)?;
        let held = &stored.contact.fields;
        // Editing another field from a client that predates departments
        // must not erase a unit already saved on this device.
        if fields.department.is_none() {
            fields.department.clone_from(&held.department);
        }
        // A name edited alone gives the person the given and family name
        // that go with it.
        if fields.name.trim() != held.name
            && fields.given_name == held.given_name
            && fields.family_name == held.family_name
        {
            fields.given_name.clear();
            fields.family_name.clear();
        }
        let fields = normalize(fields, true)?;
        if fields.name.is_empty() && fields.emails.is_empty() {
            return Err(Error::InvalidContact(
                "a contact needs a name or an address".to_owned(),
            ));
        }
        let kept_by_server = stored.link.is_some() || stored.contact.source.is_some();
        stored.vcard = match stored.vcard.take() {
            Some(text) => Some(edited(&text, &stored.contact.uid, &fields, now)?),
            None if kept_by_server => {
                Some(VCard::new(&stored.contact.uid, &fields, now).serialize())
            }
            None => None,
        };
        stored.contact.fields = fields;
        stored.contact.collected = false;
        touched(&mut stored);
        absorb_collected(&mut *storage, &mut stored)?;
        storage.update_contact(&stored)?;
        storage.publish(Event::ContactsChanged);
        Ok(())
    }

    pub(super) fn remove_contact(
        &self,
        id: ContactId,
        original: Option<&Contact>,
    ) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let stored = contact_for_mutation(&*storage, id, original)?;
        self.remove_held(&mut *storage, stored)?;
        storage.publish(Event::ContactsChanged);
        Ok(())
    }

    /// Removes each of `ids` that is still there, under one lock, and tells
    /// of it once.
    pub(super) fn remove_contacts(&self, ids: &[ContactId]) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        if self.remove_batch(&mut *storage, ids.iter().copied())? {
            storage.publish(Event::ContactsChanged);
        }
        Ok(())
    }

    pub(super) fn contact_removal_review(
        &self,
        mut people: Vec<ContactSummary>,
    ) -> Result<Vec<Bytes>, Error> {
        removal_versions(&*self.shared.lock()?, &mut people)
    }

    pub(super) fn remove_contacts_checked(
        &self,
        mut people: Vec<ContactSummary>,
        expected: Vec<Bytes>,
    ) -> Result<(), Error> {
        if expected.len() != people.len() {
            return Err(Error::InvalidContact("missing contact versions".to_owned()));
        }
        // Keep the same lock until removal. A conflict on even the last
        // card must not remove the first card or alter its memberships.
        let mut storage = self.shared.lock()?;
        let current = removal_versions(&*storage, &mut people)?;
        for ((row, version), reviewed) in people.iter().zip(current).zip(expected) {
            if version != reviewed {
                return Err(Error::ContactChanged(row.id));
            }
        }
        if self.remove_batch(&mut *storage, people.into_iter().map(|row| row.id))? {
            storage.publish(Event::ContactsChanged);
        }
        Ok(())
    }

    fn remove_batch(
        &self,
        storage: &mut dyn Storage,
        ids: impl IntoIterator<Item = ContactId>,
    ) -> Result<bool, Error> {
        let mut removed = false;
        for id in ids {
            let stored = match visible(storage, id) {
                Ok(stored) => stored,
                Err(Error::ContactNotFound(_)) => continue,
                Err(error) => return Err(error),
            };
            self.remove_held(storage, stored)?;
            removed = true;
        }
        Ok(removed)
    }

    fn remove_held(&self, storage: &mut dyn Storage, stored: StoredContact) -> Result<(), Error> {
        // A collected contact the person removes stays removed: mail no
        // longer collects its addresses until the person saves one.
        if stored.contact.collected {
            let addresses: Vec<String> = stored
                .contact
                .fields
                .emails
                .iter()
                .map(|email| email.address.trim().to_lowercase())
                .collect();
            storage.forget_addresses(&addresses)?;
        }
        // Synced contacts are hidden while awaiting removal. Keep their
        // memberships until the server accepts the deletion.
        if stored.link.is_none() {
            leave_groups(storage, &stored, self.shared.clock.now())?;
        }
        remove_stored(storage, stored)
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
        // A sync under way finishes first: it must not pair one server with
        // the password of the other. A removal does not wait: the sync finds
        // its server gone and stores nothing more.
        let _claim = settings.is_some().then(|| Claim::wait(shared, account));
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
        // would be signed in to with the mail credentials, and another
        // server must never be sent the password saved for this one.
        let same_server = held
            .as_ref()
            .is_some_and(|held| same_origin(&held.url, &new.url));
        let previous = match &password {
            Some(password) => {
                let previous = shared.secrets.get(slot)?;
                shared.secrets.set(slot, password)?;
                Some(previous)
            }
            None if !same_server => {
                let previous = shared.secrets.get(slot)?;
                if previous.is_some() {
                    shared.secrets.delete(slot)?;
                }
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
            if !has_book_server(&*storage, account)? {
                return Err(no_book_server());
            }
        }
        let outcome = sync_account(&self.shared, account)?;
        if outcome.conflicted {
            return Err(Error::ContactSyncConflict);
        }
        outcome.put_off.map_or(Ok(()), |error| Err(error.into()))
    }
}

impl Engine {
    pub(super) fn contact_groups(&self) -> Result<Vec<ContactGroup>, Error> {
        let storage = self.shared.lock()?;
        let groups = storage.contact_groups()?;
        if groups.is_empty() {
            return Ok(Vec::new());
        }
        let groups = groups
            .into_iter()
            .map(|group| Ok((GroupBook::of(&*storage, &group)?, group)))
            .collect::<Result<Vec<_>, Error>>()?;
        let people = storage.contact_candidates(false)?;
        drop(storage);
        let ids = MemberIndex::new(&people);
        let mut found: Vec<ContactGroup> = groups
            .into_iter()
            .map(|(book, stored)| {
                let mut members: Vec<ContactId> = stored
                    .members
                    .iter()
                    .flatten()
                    .filter_map(|key| ids.resolve(&book, key, true))
                    .collect();
                members.sort_unstable();
                members.dedup();
                ContactGroup {
                    id: stored.contact.id,
                    uid: stored.contact.uid,
                    name: stored.contact.fields.name,
                    members,
                    source: stored.contact.source,
                    book: book.key,
                }
            })
            .collect();
        found.sort_by_cached_key(|group| (group.name.to_lowercase(), group.id));
        Ok(found)
    }

    pub(super) fn add_contact_group(
        &self,
        name: &str,
        members: &[ContactId],
        account: Option<AccountId>,
    ) -> Result<(), Error> {
        let name = group_name(name)?;
        let uid = new_uid()?;
        let now = self.shared.clock.now();
        let mut storage = self.shared.lock()?;
        let source = new_source(&*storage, account, true)?;
        let book = GroupBook::new(&*storage, source.as_ref(), None)?;
        let keys = member_keys(&*storage, members, &book, true)?;
        storage.insert_contact(&new_group(uid, name, keys, source, now))?;
        storage.publish(Event::ContactsChanged);
        Ok(())
    }

    /// The reviewed rows and all current UID references are checked under
    /// the same lock as the only write. A local group may reference any
    /// physical book, so every member UID must be unambiguous globally.
    pub(super) fn create_contact_group_checked(
        &self,
        name: &str,
        people: &[ContactSummary],
    ) -> Result<(), Error> {
        let name = group_name(name)?;
        if people.is_empty() {
            return Err(Error::InvalidContact(
                "select at least one saved contact".into(),
            ));
        }
        let uid = new_uid()?;
        let now = self.shared.clock.now();
        let mut storage = self.shared.lock()?;
        let folded = name.to_lowercase();
        if storage.contact_groups()?.iter().any(|group| {
            group.contact.source.is_none()
                && group.contact.fields.name.trim().to_lowercase() == folded
        }) {
            return Err(Error::InvalidContact(
                "a local group already has this name".into(),
            ));
        }
        let candidates = storage.contact_candidates(false)?;
        let index = MemberIndex::new(&candidates);
        let mut seen = HashSet::new();
        let mut keys = Vec::with_capacity(people.len());
        for row in people {
            let key = vcard::member_key(&row.uid);
            let Some([current]) = index.by_uid.get(&key).map(Vec::as_slice) else {
                return Err(Error::ContactChanged(row.id));
            };
            if key.is_empty() || !seen.insert(row.id) || !current.same_recipient(row) {
                return Err(Error::ContactChanged(row.id));
            }
            keys.push(key);
        }
        storage.insert_contact(&new_group(uid, name, keys, None, now))?;
        storage.publish(Event::ContactsChanged);
        Ok(())
    }

    /// Puts a group of this device back from a backup, its members given as
    /// [`vcard::member_key`]s: `held`, when it is still here, gets the
    /// members it lacks; else the group is made.
    pub(super) fn restore_contact_group(
        &self,
        held: Option<ContactId>,
        name: &str,
        keys: Vec<String>,
    ) -> Result<(), Error> {
        let name = group_name(name)?;
        let uid = new_uid()?;
        let now = self.shared.clock.now();
        let mut storage = self.shared.lock()?;
        let held = held.map(|id| visible_group(&*storage, id)).transpose()?;
        let mut members = held
            .as_ref()
            .and_then(|group| group.members.clone())
            .unwrap_or_default();
        let before = members.len();
        for key in keys {
            if !members.contains(&key) {
                members.push(key);
            }
        }
        match held {
            Some(_) if members.len() == before => return Ok(()),
            Some(group) => write_members(&mut *storage, group, members, now)?,
            None => {
                storage.insert_contact(&new_group(uid, name, members, None, now))?;
            }
        }
        storage.publish(Event::ContactsChanged);
        Ok(())
    }

    /// Gives a group exactly the members `keys` ([`vcard::member_key`]s).
    pub(super) fn set_contact_group_keys(
        &self,
        id: ContactId,
        keys: Vec<String>,
    ) -> Result<(), Error> {
        let now = self.shared.clock.now();
        let mut storage = self.shared.lock()?;
        let group = visible_group(&*storage, id)?;
        write_members(&mut *storage, group, keys, now)?;
        storage.publish(Event::ContactsChanged);
        Ok(())
    }

    pub(super) fn rename_contact_group(&self, id: ContactId, name: &str) -> Result<(), Error> {
        let name = group_name(name)?;
        let now = self.shared.clock.now();
        let mut storage = self.shared.lock()?;
        let mut group = visible_group(&*storage, id)?;
        let mut card = card_of(&group, now);
        let mut fields = card.fields();
        fields.name.clone_from(&name);
        card.apply(&fields, now);
        group.vcard = Some(card.serialize());
        group.contact.fields.name = name;
        touched(&mut group);
        storage.update_contact(&group)?;
        storage.publish(Event::ContactsChanged);
        Ok(())
    }

    pub(super) fn add_contact_group_members(
        &self,
        id: ContactId,
        members: &[ContactId],
    ) -> Result<(), Error> {
        let now = self.shared.clock.now();
        let mut storage = self.shared.lock()?;
        let group = visible_group(&*storage, id)?;
        let mut keys = group.members.clone().unwrap_or_default();
        let book = GroupBook::of(&*storage, &group)?;
        for key in member_keys(&*storage, members, &book, group.link.is_none())? {
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        write_members(&mut *storage, group, keys, now)?;
        storage.publish(Event::ContactsChanged);
        Ok(())
    }

    pub(super) fn remove_contact_group_members(
        &self,
        id: ContactId,
        members: &[ContactId],
    ) -> Result<(), Error> {
        let now = self.shared.clock.now();
        let mut storage = self.shared.lock()?;
        let group = visible_group(&*storage, id)?;
        let book = GroupBook::of(&*storage, &group)?;
        let gone = member_keys(&*storage, members, &book, true)?;
        let keys: Vec<String> = group
            .members
            .iter()
            .flatten()
            .filter(|key| !gone.contains(key))
            .cloned()
            .collect();
        write_members(&mut *storage, group, keys, now)?;
        storage.publish(Event::ContactsChanged);
        Ok(())
    }

    pub(super) fn remove_contact_group(&self, id: ContactId) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let group = visible_group(&*storage, id)?;
        remove_stored(&mut *storage, group)?;
        storage.publish(Event::ContactsChanged);
        Ok(())
    }
}

/// A group to insert, listing `keys`; one of a server's address book waits
/// for its first upload.
fn new_group(
    uid: String,
    name: String,
    keys: Vec<String>,
    source: Option<ContactSource>,
    now: i64,
) -> StoredContact {
    let card = VCard::new_group(&uid, &name, &keys, now).serialize();
    StoredContact {
        state: if source.is_some() {
            ContactState::Created
        } else {
            ContactState::Clean
        },
        contact: Contact {
            id: ContactId::new(0),
            fields: ContactFields {
                name,
                ..ContactFields::default()
            },
            uid,
            collected: false,
            uses: 0,
            last_used: None,
            source,
        },
        link: None,
        vcard: Some(card),
        members: Some(keys),
    }
}

/// A group's name as it is kept.
fn group_name(name: &str) -> Result<String, Error> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::InvalidContact("a group needs a name".to_owned()));
    }
    if name.chars().count() > MAX_TEXT {
        return Err(Error::InvalidContact(
            "the group name is too long".to_owned(),
        ));
    }
    Ok(name.to_owned())
}

/// The physical book of a group. A newly-created group will be uploaded
/// to the first book. Do not infer a pending target from an ambiguous label.
struct GroupBook {
    source: Option<ContactSource>,
    key: Option<String>,
}

impl GroupBook {
    fn of(storage: &dyn Storage, group: &StoredContact) -> Result<Self, Error> {
        Self::new(
            storage,
            group.contact.source.as_ref(),
            group.link.as_ref().map(|link| link.book.as_str()),
        )
    }

    fn new(
        storage: &dyn Storage,
        source: Option<&ContactSource>,
        href: Option<&str>,
    ) -> Result<Self, Error> {
        let mut key = crate::ContactCandidate::book_key(source, href);
        if let (Some(source), None) = (source, href) {
            let books = storage.address_books(source.account)?;
            if let Some(first) = books.first()
                && first.name == source.addressbook
                && !books.iter().skip(1).any(|book| book.name == first.name)
            {
                key = crate::ContactCandidate::book_key(Some(source), Some(&first.href));
            }
        }
        Ok(Self {
            source: source.cloned(),
            key,
        })
    }

    fn matches(
        &self,
        source: Option<&ContactSource>,
        key: Option<&str>,
        allow_pending: bool,
    ) -> bool {
        let Some(owner) = &self.source else {
            return true;
        };
        match key {
            Some(key) => {
                self.key.as_deref() == Some(key)
                    && source.is_some_and(|source| source.account == owner.account)
            }
            // An existing group can already list a freshly created contact
            // whose upload goes to that very group. Do not admit new ones.
            None => allow_pending && source == Some(owner),
        }
    }

    fn lists(&self, stored: &StoredContact) -> bool {
        let source = stored.contact.source.as_ref();
        let book = crate::ContactCandidate::book_key(
            source,
            stored.link.as_ref().map(|link| link.book.as_str()),
        );
        self.matches(source, book.as_deref(), stored.link.is_none())
    }
}

/// A UID is meaningful within a remote book. Local groups may reference
/// another book, but never pick a mailbox arbitrarily if the UID collides.
struct MemberIndex<'a> {
    by_uid: HashMap<String, Vec<&'a fluxmail_proto::ContactSummary>>,
}

impl<'a> MemberIndex<'a> {
    fn new(people: &'a [crate::ContactCandidate]) -> Self {
        let mut index = Self {
            by_uid: HashMap::new(),
        };
        for candidate in people {
            let person = &candidate.summary;
            if !person.collected {
                index
                    .by_uid
                    .entry(vcard::member_key(&person.uid))
                    .or_default()
                    .push(person);
            }
        }
        index
    }

    fn resolve(&self, book: &GroupBook, key: &str, allow_pending: bool) -> Option<ContactId> {
        let mut matching = self.by_uid.get(key)?.iter().filter(|person| {
            book.matches(
                person.source.as_ref(),
                person.book.as_deref(),
                allow_pending,
            )
        });
        let first = matching.next()?;
        matching.next().is_none().then_some(first.id)
    }
}

/// What a group's card calls each of `ids`, once.
fn member_keys(
    storage: &dyn Storage,
    ids: &[ContactId],
    book: &GroupBook,
    allow_pending: bool,
) -> Result<Vec<String>, Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let people = storage.contact_candidates(false)?;
    let index = MemberIndex::new(&people);
    let mut keys: Vec<String> = Vec::with_capacity(ids.len());
    for &id in ids {
        let key = vcard::member_key(&visible(storage, id)?.contact.uid);
        if index.resolve(book, &key, allow_pending) != Some(id) {
            return Err(Error::InvalidContact(
                "save the contact in this address book and resolve any duplicate card IDs first"
                    .to_owned(),
            ));
        }
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    Ok(keys)
}

/// Makes `group` list `keys`, on its card too, and saves it.
fn write_members(
    storage: &mut dyn Storage,
    mut group: StoredContact,
    keys: Vec<String>,
    now: i64,
) -> Result<(), Error> {
    let mut card = card_of(&group, now);
    card.set_members(&keys, now);
    group.vcard = Some(card.serialize());
    group.members = Some(keys);
    touched(&mut group);
    storage.update_contact(&group)?;
    Ok(())
}

/// Takes the contact called `key` out of every group that lists it.
fn leave_groups(storage: &mut dyn Storage, stored: &StoredContact, now: i64) -> Result<(), Error> {
    let key = &vcard::member_key(&stored.contact.uid);
    for group in storage.contact_groups()? {
        let kept: Option<Vec<String>> = group
            .members
            .as_ref()
            .filter(|keys| keys.iter().any(|held| held == key))
            .map(|keys| keys.iter().filter(|held| *held != key).cloned().collect());
        if let Some(kept) = kept
            && GroupBook::of(storage, &group)?.lists(stored)
        {
            write_members(storage, group, kept, now)?;
        }
    }
    Ok(())
}

/// Calls the contact `old` by its new UID `new` in the groups that list it:
/// the remote groups of `stored`, when supplied, plus the local groups
/// that may list a contact of any book.
fn rename_member(
    storage: &mut dyn Storage,
    stored: Option<&StoredContact>,
    old: &str,
    new: &str,
    now: i64,
) -> Result<(), Error> {
    let (old, new) = (vcard::member_key(old), vcard::member_key(new));
    if old == new {
        return Ok(());
    }
    for group in storage.contact_groups()? {
        if group.contact.source.is_some() {
            let Some(stored) = stored else {
                continue;
            };
            if !GroupBook::of(storage, &group)?.lists(stored) {
                continue;
            }
        }
        let renamed: Option<Vec<String>> = group
            .members
            .as_ref()
            .filter(|keys| keys.contains(&old))
            .map(|keys| {
                keys.iter()
                    .map(|key| if *key == old { &new } else { key })
                    .cloned()
                    .collect()
            });
        if let Some(keys) = renamed {
            write_members(storage, group, keys, now)?;
        }
    }
    Ok(())
}

/// Gives `stored` the UID its server knows it by, on its card and in the
/// groups that list it. The caller saves `stored` itself.
fn adopt_uid(
    storage: &mut dyn Storage,
    stored: &mut StoredContact,
    uid: String,
    now: i64,
) -> Result<(), Error> {
    if stored.contact.uid == uid {
        return Ok(());
    }
    rename_member(storage, Some(stored), &stored.contact.uid, &uid, now)?;
    if stored.vcard.is_some() {
        let mut card = card_of(stored, now);
        card.set_uid(&uid);
        stored.vcard = Some(card.serialize());
    }
    stored.contact.uid = uid;
    Ok(())
}

/// Marks an edited contact that a server holds as one to upload again.
fn touched(stored: &mut StoredContact) {
    if stored.state == ContactState::Clean && stored.link.is_some() {
        stored.state = ContactState::Modified;
    }
}

/// Removes a contact or group: at once when no server holds it, else at the
/// next sync.
fn remove_stored(storage: &mut dyn Storage, mut stored: StoredContact) -> Result<(), Error> {
    if stored.link.is_some() {
        stored.state = ContactState::Deleted;
        storage.update_contact(&stored)?;
    } else {
        storage.delete_contact(stored.contact.id)?;
    }
    Ok(())
}

/// Whether `account` has a server that keeps contacts: a CardDAV server,
/// or a mail protocol with an address book of its own.
fn has_book_server(storage: &dyn Storage, account: AccountId) -> Result<bool, Error> {
    if storage.card_dav(account)?.is_some() {
        return Ok(true);
    }
    Ok(storage
        .account(account)?
        .and_then(|account| account.settings)
        .is_some_and(|settings| driver::keeps_contacts(&settings)))
}

/// The address book a contact (or, with `group`, a group) made for
/// `account` goes to: the first its server has. A CardDAV server names none
/// until the first sync; a mail server's address books are known by then,
/// and an account whose server has none cannot keep contacts. Microsoft
/// Graph has no contact groups.
fn new_source(
    storage: &dyn Storage,
    account: Option<AccountId>,
    group: bool,
) -> Result<Option<ContactSource>, Error> {
    let Some(account) = account else {
        return Ok(None);
    };
    if storage.account(account)?.is_none() {
        return Err(Error::AccountNotFound(account));
    }
    if group
        && storage.card_dav(account)?.is_none()
        && matches!(
            storage.account(account)?.and_then(|row| row.settings),
            Some(ServerSettings::Graph(_))
        )
    {
        return Err(Error::Remote(RemoteError::new(
            RemoteErrorKind::Unsupported,
            "Microsoft Graph has no contact groups",
        )));
    }
    let book = storage.address_books(account)?.into_iter().next();
    if storage.card_dav(account)?.is_none()
        && (book.is_none() || !has_book_server(storage, account)?)
    {
        return Err(no_book_server());
    }
    Ok(Some(ContactSource {
        account,
        addressbook: book.map(|book| book.name).unwrap_or_default(),
    }))
}

fn no_book_server() -> Error {
    Error::InvalidContact("the account has no address book server".to_owned())
}

/// The contact or group with `id`, unless there is none or it waits to be
/// removed from its server.
fn stored_visible(storage: &dyn Storage, id: ContactId) -> Result<StoredContact, Error> {
    storage
        .contact(id)?
        .filter(|stored| stored.state != ContactState::Deleted)
        .ok_or(Error::ContactNotFound(id))
}

/// The contact with `id`, unless there is none, it is a group, or it waits
/// to be removed from its server.
fn visible(storage: &dyn Storage, id: ContactId) -> Result<StoredContact, Error> {
    let stored = stored_visible(storage, id)?;
    if stored.members.is_none() {
        Ok(stored)
    } else {
        Err(Error::ContactNotFound(id))
    }
}

/// A UID that is the server's name for the card is no change: the first
/// upload puts it there while the person edits, and they never see it.
fn same_uid(stored: &StoredContact, uid: &str) -> bool {
    stored.contact.uid == uid
        || stored
            .link
            .as_ref()
            .is_some_and(|link| link.href == stored.contact.uid)
}

/// Check the visible selection first, then bind each version to the
/// complete editable fields. Hash one structured value per card to keep
/// photos and notes out of the response, even for a large address book.
fn removal_versions(
    storage: &dyn Storage,
    people: &mut [ContactSummary],
) -> Result<Vec<Bytes>, Error> {
    people.sort_unstable_by_key(|row| row.id);
    let mut previous = None;
    let mut versions = Vec::with_capacity(people.len());
    for row in people {
        if previous.replace(row.id) == Some(row.id) {
            return Err(Error::InvalidContact(
                "duplicate contact selection".to_owned(),
            ));
        }
        let stored = match visible(storage, row.id) {
            Ok(stored) => stored,
            Err(Error::ContactNotFound(_)) => return Err(Error::ContactChanged(row.id)),
            Err(error) => return Err(error),
        };
        let card = &stored.contact;
        if !same_uid(&stored, &row.uid)
            || card.source != row.source
            || crate::ContactCandidate::book_key(
                card.source.as_ref(),
                stored.link.as_ref().map(|link| link.book.as_str()),
            ) != row.book
            || card.collected != row.collected
            || card.fields.name != row.name
            || card.fields.organization != row.organization
            || card.fields.department.as_deref().unwrap_or_default() != row.department
            || card.fields.title != row.title
            || card.fields.emails != row.emails
        {
            return Err(Error::ContactChanged(row.id));
        }
        // Use the reviewed UID, as a single checked removal does. Usage
        // counters can change as mail arrives while the dialog is open.
        let data = serde_json::to_vec(&(
            card.id,
            &row.uid,
            &card.source,
            &row.book,
            card.collected,
            &card.fields,
        ))
        .map_err(|error| Error::InvalidContact(error.to_string()))?;
        versions.push(Bytes(Sha256::digest(data).to_vec()));
    }
    Ok(versions)
}

/// Reads and compares the original under the same lock as the mutation.
fn contact_for_mutation(
    storage: &dyn Storage,
    id: ContactId,
    original: Option<&Contact>,
) -> Result<StoredContact, Error> {
    let Some(original) = original else {
        return visible(storage, id);
    };
    match visible(storage, id) {
        Ok(stored)
            if stored.contact.fields == original.fields
                && same_uid(&stored, &original.uid)
                && stored.contact.source == original.source
                && stored.contact.collected == original.collected =>
        {
            Ok(stored)
        }
        Ok(_) | Err(Error::ContactNotFound(_)) => Err(Error::ContactChanged(id)),
        Err(error) => Err(error),
    }
}

/// The group with `id`, unless there is none, it is a contact, or it waits
/// to be removed from its server.
fn visible_group(storage: &dyn Storage, id: ContactId) -> Result<StoredContact, Error> {
    let stored = stored_visible(storage, id)?;
    if stored.members.is_some() {
        Ok(stored)
    } else {
        Err(Error::ContactNotFound(id))
    }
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

/// Whether two CardDAV addresses are on one server: the same scheme, host
/// and port.
fn same_origin(one: &str, other: &str) -> bool {
    let origin = |url: &str| {
        let uri: http::Uri = url.parse().ok()?;
        let scheme = uri.scheme_str()?.to_ascii_lowercase();
        let standard = if scheme == "https" { 443 } else { 80 };
        let port = uri.port_u16().unwrap_or(standard);
        Some((scheme, uri.host()?.to_ascii_lowercase(), port))
    };
    let first = origin(one);
    first.is_some() && first == origin(other)
}

/// `fields` as they are kept: text trimmed, labels lowercase, empty and
/// repeated entries gone. `strict` refuses what is not an address, a date
/// or a picture, or is too long, and fills in the given and family name
/// from a name that has none; the lenient form (a card from a file or a
/// server) leaves what is wrong out and takes the card as it is.
pub(super) fn normalize(fields: ContactFields, strict: bool) -> Result<ContactFields, Error> {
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
    let date = |date: Option<ContactDate>, what: &str| -> Result<Option<ContactDate>, Error> {
        match date {
            Some(date) if !date.is_valid() => {
                if strict {
                    Err(invalid(format!("the {what} is not a date")))
                } else {
                    Ok(None)
                }
            }
            other => Ok(other),
        }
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
    let mut addresses: Vec<ContactAddress> = Vec::new();
    for address in fields.addresses {
        let address = ContactAddress {
            label: label(address.label),
            po_box: text(&address.po_box, MAX_TEXT, "postal address")?,
            extended: text(&address.extended, MAX_TEXT, "postal address")?,
            street: text(&address.street, MAX_TEXT, "postal address")?,
            locality: text(&address.locality, MAX_TEXT, "postal address")?,
            region: text(&address.region, MAX_TEXT, "postal address")?,
            postal_code: text(&address.postal_code, MAX_TEXT, "postal address")?,
            country: text(&address.country, MAX_TEXT, "postal address")?,
        };
        if !address.is_empty() && !addresses.contains(&address) {
            addresses.push(address);
        }
    }
    let mut urls: Vec<ContactUrl> = Vec::new();
    for url in fields.urls {
        let address = url.url.trim();
        if address.is_empty() {
            continue;
        }
        if address.chars().count() > MAX_URL
            || address
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
        {
            if strict {
                return Err(invalid(
                    "a web address is too long or holds a space".to_owned(),
                ));
            }
            continue;
        }
        if urls.iter().any(|kept| kept.url == address) {
            continue;
        }
        urls.push(ContactUrl {
            url: address.to_owned(),
            label: label(url.label),
        });
    }
    let mut categories: Vec<String> = Vec::new();
    for category in &fields.categories {
        let category = text(category, MAX_TEXT, "category")?;
        if !category.is_empty()
            && !categories
                .iter()
                .any(|kept| kept.eq_ignore_ascii_case(&category))
        {
            categories.push(category);
        }
    }
    if strict
        && [
            emails.len(),
            phones.len(),
            addresses.len(),
            urls.len(),
            categories.len(),
        ]
        .into_iter()
        .any(|count| count > MAX_ENTRIES)
    {
        return Err(invalid(
            "a contact has too many addresses, numbers or categories".to_owned(),
        ));
    }
    emails.truncate(MAX_ENTRIES);
    phones.truncate(MAX_ENTRIES);
    addresses.truncate(MAX_ENTRIES);
    urls.truncate(MAX_ENTRIES);
    categories.truncate(MAX_ENTRIES);
    let notes = if fields.notes.chars().count() <= MAX_NOTES {
        fields.notes
    } else if strict {
        return Err(invalid("the notes are too long".to_owned()));
    } else {
        fields.notes.chars().take(MAX_NOTES).collect()
    };
    let photo = match fields.photo {
        Some(photo) if photo.data.is_empty() => None,
        Some(photo) => {
            let media_type = photo.media_type.trim().to_lowercase();
            if photo.data.len() > MAX_PHOTO {
                if strict {
                    return Err(invalid("the photo is too large".to_owned()));
                }
                None
            } else if strict && !media_type.starts_with("image/") {
                return Err(invalid("the photo is not an image".to_owned()));
            } else {
                Some(ContactPhoto {
                    media_type,
                    data: photo.data,
                })
            }
        }
        None => None,
    };
    let mut given_name = text(&fields.given_name, MAX_TEXT, "given name")?;
    let mut family_name = text(&fields.family_name, MAX_TEXT, "family name")?;
    let mut name = text(&fields.name, MAX_TEXT, "name")?;
    if name.is_empty() {
        name = [given_name.as_str(), family_name.as_str()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
    } else if strict && given_name.is_empty() && family_name.is_empty() {
        (given_name, family_name) = vcard::split_name(&name);
    }
    Ok(ContactFields {
        name,
        emails,
        phones,
        organization: text(&fields.organization, MAX_TEXT, "organization")?,
        department: fields
            .department
            .as_deref()
            .map(|unit| text(unit, MAX_TEXT, "department"))
            .transpose()?,
        notes,
        given_name,
        family_name,
        nickname: text(&fields.nickname, MAX_TEXT, "nickname")?,
        title: text(&fields.title, MAX_TEXT, "title")?,
        addresses,
        birthday: date(fields.birthday, "birthday")?,
        anniversary: date(fields.anniversary, "anniversary")?,
        urls,
        photo,
        categories,
    })
}

/// The first card of `text` with `fields` applied, or a new card when `text`
/// holds none that can be read.
fn edited(text: &str, uid: &str, fields: &ContactFields, now: i64) -> Result<String, Error> {
    Ok(
        match VCard::parse_all(text)
            .ok()
            .and_then(|cards| cards.into_iter().next())
        {
            Some(mut card) => {
                card.ensure_uid(uid);
                let fields = keeping(card.fields(), fields)?;
                card.apply(&fields, now);
                card.serialize()
            }
            None => VCard::new(uid, fields, now).serialize(),
        },
    )
}

/// `wanted`, with the card's own value (`held`) for every field that
/// `wanted` leaves as the address book showed it: what [`normalize`] left
/// out or cut on the way in (the same number under a second label, an
/// address that does not parse, a picture over the size limit) stays on the
/// card when something else is edited. An edited list keeps the entries the
/// address book did not show (see [`keeping_list`]).
fn keeping(held: ContactFields, wanted: &ContactFields) -> Result<ContactFields, Error> {
    fn pick<T: PartialEq + Clone>(wanted: &T, shown: &T, held: T) -> T {
        if wanted == shown {
            held
        } else {
            wanted.clone()
        }
    }
    /// What the address book shows of a card holding only `fields`.
    fn alone(fields: ContactFields) -> Option<ContactFields> {
        normalize(fields, false).ok()
    }
    let shown = normalize(held.clone(), false)?;
    Ok(ContactFields {
        name: pick(&wanted.name, &shown.name, held.name),
        emails: keeping_list(
            &wanted.emails,
            &shown.emails,
            held.emails,
            |email| {
                let fields = ContactFields {
                    emails: vec![email.clone()],
                    ..ContactFields::default()
                };
                alone(fields)?.emails.pop()
            },
            |a, b| a.address.eq_ignore_ascii_case(&b.address),
        ),
        phones: keeping_list(
            &wanted.phones,
            &shown.phones,
            held.phones,
            |phone| {
                let fields = ContactFields {
                    phones: vec![phone.clone()],
                    ..ContactFields::default()
                };
                alone(fields)?.phones.pop()
            },
            |a, b| a.number == b.number,
        ),
        organization: pick(&wanted.organization, &shown.organization, held.organization),
        department: pick(&wanted.department, &shown.department, held.department),
        notes: pick(&wanted.notes, &shown.notes, held.notes),
        given_name: pick(&wanted.given_name, &shown.given_name, held.given_name),
        family_name: pick(&wanted.family_name, &shown.family_name, held.family_name),
        nickname: pick(&wanted.nickname, &shown.nickname, held.nickname),
        title: pick(&wanted.title, &shown.title, held.title),
        addresses: keeping_list(
            &wanted.addresses,
            &shown.addresses,
            held.addresses,
            |address| {
                let fields = ContactFields {
                    addresses: vec![address.clone()],
                    ..ContactFields::default()
                };
                alone(fields)?.addresses.pop()
            },
            PartialEq::eq,
        ),
        birthday: pick(&wanted.birthday, &shown.birthday, held.birthday),
        anniversary: pick(&wanted.anniversary, &shown.anniversary, held.anniversary),
        urls: keeping_list(
            &wanted.urls,
            &shown.urls,
            held.urls,
            |url| {
                let fields = ContactFields {
                    urls: vec![url.clone()],
                    ..ContactFields::default()
                };
                alone(fields)?.urls.pop()
            },
            |a, b| a.url == b.url,
        ),
        photo: pick(&wanted.photo, &shown.photo, held.photo),
        categories: keeping_list(
            &wanted.categories,
            &shown.categories,
            held.categories,
            |category| {
                let fields = ContactFields {
                    categories: vec![category.clone()],
                    ..ContactFields::default()
                };
                alone(fields)?.categories.pop()
            },
            |a, b| a.eq_ignore_ascii_case(b),
        ),
    })
}

/// [`keeping`] for a list: the card's own (`held`) while it is still as
/// `shown`, else `wanted` and the entries of `held` the address book did not
/// show. `listed` is how it shows one entry, `same` whether two are of one
/// value. An entry it cannot show (an address that does not parse) or had no
/// room for stays; a second one under a value it shows stays for as long as
/// that value does.
fn keeping_list<T: PartialEq + Clone>(
    wanted: &[T],
    shown: &[T],
    held: Vec<T>,
    listed: impl Fn(&T) -> Option<T>,
    same: impl Fn(&T, &T) -> bool,
) -> Vec<T> {
    if wanted == shown {
        return held;
    }
    // The shown entries whose own entry of the card is not found yet.
    let mut unmatched: Vec<&T> = shown.iter().collect();
    let hidden = held.into_iter().filter(|entry| {
        let Some(entry) = listed(entry) else {
            return true;
        };
        if let Some(at) = unmatched.iter().position(|shown| **shown == entry) {
            unmatched.swap_remove(at);
            return false;
        }
        let kept = wanted.iter().any(|wanted| same(wanted, &entry));
        kept == shown.iter().any(|shown| same(shown, &entry))
    });
    wanted.iter().cloned().chain(hidden).collect()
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
        .unwrap_or_else(|| match &stored.members {
            Some(members) => VCard::new_group(
                &stored.contact.uid,
                &stored.contact.fields.name,
                members,
                now,
            ),
            None => VCard::new(&stored.contact.uid, &stored.contact.fields, now),
        })
}

/// A card's UID for a contact made here: a random UUID (RFC 4122, version
/// 4) as a URN, as RFC 6350 recommends.
fn new_uid() -> Result<String, Error> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|error| CryptoError::Failed(format!("no random numbers: {error}")))?;
    Ok(uuid_urn(&bytes, 0x40))
}

/// The UID of an imported card that has none: a UUID (RFC 9562, version 8)
/// made from what the card says, so the same card has the same one each
/// time.
fn content_uid(fields: &ContactFields, members: Option<&[String]>) -> Result<String, Error> {
    let text = serde_json::to_vec(&(fields, members))
        .map_err(|error| Error::InvalidContact(error.to_string()))?;
    Ok(uuid_urn(&Sha256::digest(text), 0x80))
}

/// The first 16 of `bytes` as the URN of a UUID whose version is the high
/// nibble `version`.
fn uuid_urn(bytes: &[u8], version: u8) -> String {
    let mut uid = String::from("urn:uuid:");
    for (index, byte) in bytes.iter().take(16).enumerate() {
        let byte = match index {
            6 => (byte & 0x0f) | version,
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
    uid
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

/// A contact's use count, weighted by how recently the person wrote to it.
fn frecency(uses: u32, last_used: Option<i64>, now: i64) -> u64 {
    last_used.map_or(0, |last| {
        u64::from(uses) * recency_weight(now.saturating_sub(last).max(0))
    })
}

/// The lowercase text a search looks in.
struct Haystack {
    name: String,
    nickname: String,
    addresses: Vec<String>,
    organization: String,
    department: String,
    title: String,
    categories: Vec<String>,
    phones: Vec<String>,
}

impl Haystack {
    fn of(fields: &ContactFields) -> Self {
        Self {
            name: fields.name.to_lowercase(),
            nickname: fields.nickname.to_lowercase(),
            addresses: fields
                .emails
                .iter()
                .map(|email| email.address.to_lowercase())
                .collect(),
            organization: fields.organization.to_lowercase(),
            department: fields
                .department
                .as_deref()
                .unwrap_or_default()
                .to_lowercase(),
            title: fields.title.to_lowercase(),
            categories: fields
                .categories
                .iter()
                .map(|category| category.to_lowercase())
                .collect(),
            phones: fields
                .phones
                .iter()
                .map(|phone| phone.number.to_lowercase())
                .collect(),
        }
    }

    /// How well `term` matches: 3 when the name or an address starts with
    /// it, 2 when a word of the name or nickname or a part of an address
    /// does (an address splits at `.`, `-`, `_`, `+` and `@`), 1 when a word
    /// of the organization, department, title, category or phone number does,
    /// `None` when nothing does.
    fn tier(&self, term: &str) -> Option<u32> {
        let words = |text: &str| -> bool {
            text.split(|c: char| !c.is_alphanumeric())
                .any(|word| word.starts_with(term))
        };
        if self.name.starts_with(term)
            || self
                .addresses
                .iter()
                .any(|address| address.starts_with(term))
        {
            Some(3)
        } else if words(&self.name)
            || words(&self.nickname)
            || self.addresses.iter().any(|address| {
                address
                    .split(['.', '-', '_', '+', '@'])
                    .any(|part| part.starts_with(term))
            })
        {
            Some(2)
        } else if words(&self.organization)
            || words(&self.department)
            || words(&self.title)
            || self.categories.iter().any(|category| words(category))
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
                Reverse(frecency(contact.uses, contact.last_used, now)),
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
/// one contact for the address, with the uses it had collected. Mail may
/// collect the addresses of a kept contact again.
fn absorb_collected(storage: &mut dyn Storage, stored: &mut StoredContact) -> Result<(), Error> {
    absorb_collected_except(storage, stored, &HashSet::new())
}

fn absorb_collected_except(
    storage: &mut dyn Storage,
    stored: &mut StoredContact,
    matched: &HashSet<ContactId>,
) -> Result<(), Error> {
    let addresses: Vec<String> = stored
        .contact
        .fields
        .emails
        .iter()
        .map(|email| email.address.trim().to_lowercase())
        .collect();
    storage.unforget_addresses(&addresses)?;
    for email in stored.contact.fields.emails.clone() {
        let collected: Vec<StoredContact> = storage
            .contacts(&[email.address.to_lowercase()])?
            .into_iter()
            .filter(|other| {
                other.contact.collected
                    && other.contact.id != stored.contact.id
                    && !matched.contains(&other.contact.id)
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

/// Records the people in messages that reached the account: the sender,
/// recipients and copied addresses of each message get a use now. A person
/// without a contact gets a collected one, then subscribers are notified.
/// The person's own addresses, generated ones and messages in junk, trash,
/// drafts, scheduled and memo folders are not collected.
pub(crate) fn collect_arrivals(
    shared: &Arc<Shared>,
    account: AccountId,
    arrivals: &[MessageId],
    now: i64,
) -> Result<(), Error> {
    if arrivals.is_empty() {
        return Ok(());
    }
    let mut storage = shared.lock()?;
    if !storage.remember_recipients()? {
        return Ok(());
    }
    let mut seen = HashSet::new();
    let summaries: Vec<MessageSummary> = storage
        .summaries(arrivals)?
        .into_iter()
        .filter(|summary| summary.account == account && !summary.flags.draft)
        .filter(|summary| seen.insert(summary.id))
        .collect();
    let mut visible = Vec::with_capacity(summaries.len());
    for summary in summaries {
        let skip = match storage.mailbox(summary.mailbox)? {
            Some(mailbox) => excluded_mailbox(mailbox.mailbox.role),
            None => true,
        };
        if !skip {
            visible.push(summary);
        }
    }
    if record_messages(&mut *storage, &visible, now, Collection::Count, None)? {
        storage.publish(Event::ContactsChanged);
    }
    Ok(())
}

/// Reads the next batch of the account's mail history into collected
/// contacts. Existing contacts are left as they are: history only adds the
/// people it never saw. Returns whether another batch may follow.
pub(crate) fn scan_history(
    shared: &Arc<Shared>,
    account: AccountId,
    now: i64,
) -> Result<bool, Error> {
    let mut storage = shared.lock()?;
    if !storage.remember_recipients()? {
        return Ok(false);
    }
    let cursor = storage.contact_scan_cursor(account)?;
    let messages = storage.contact_mail(account, cursor, CONTACT_SCAN_BATCH)?;
    let Some(last) = messages.last().map(|message| message.id) else {
        return Ok(false);
    };
    let full = messages.len() == usize::try_from(CONTACT_SCAN_BATCH).unwrap_or(usize::MAX);
    let changed = record_messages(&mut *storage, &messages, now, Collection::Seed, None)?;
    storage.set_contact_scan_cursor(account, last)?;
    if changed {
        storage.publish(Event::ContactsChanged);
    }
    Ok(full)
}

#[derive(Clone, Copy)]
enum Collection {
    /// A new message: count another use for each person.
    Count,
    /// Mail history: only add people without a contact.
    Seed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ContactUpdate {
    /// Create a collected contact for the address.
    Add,
    /// Add one use to the contact that already holds the address.
    Count,
    /// Leave the contact that already holds the address unchanged.
    Keep,
}

/// Chooses how a new message or a piece of mail history treats one person.
/// A person without a contact is always added; history leaves existing
/// contacts as they are, while a new message adds a use.
fn contact_update(collection: Collection, existing: bool) -> ContactUpdate {
    match (collection, existing) {
        (_, false) => ContactUpdate::Add,
        (Collection::Count, true) => ContactUpdate::Count,
        (Collection::Seed, true) => ContactUpdate::Keep,
    }
}

fn excluded_mailbox(role: MailboxRole) -> bool {
    matches!(
        role,
        MailboxRole::Junk
            | MailboxRole::Trash
            | MailboxRole::Drafts
            | MailboxRole::Scheduled
            | MailboxRole::Memos
    )
}

pub(super) fn own_addresses(storage: &dyn Storage) -> Result<HashSet<String>, Error> {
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
    Ok(own)
}

fn clean_name(name: Option<&str>) -> Option<String> {
    name.map(str::trim)
        .filter(|name| !name.is_empty() && name.chars().count() <= MAX_TEXT)
        .map(str::to_owned)
}

/// Whether the person sent `summary`, here or with another mail program, to
/// leave a mailing list. Its recipient is whatever the list named for that,
/// so the message is no correspondence with anyone.
fn leaves_list(summary: &MessageSummary, own: &HashSet<String>) -> bool {
    summary
        .from
        .as_ref()
        .is_some_and(|from| own.contains(&from.address.trim().to_lowercase()))
        && summary
            .subject
            .split(|c: char| !c.is_alphanumeric())
            .find(|word| !word.is_empty())
            .is_some_and(|word| word.eq_ignore_ascii_case("unsubscribe"))
}

/// Records the people of `summaries`, or with `only` just those of its
/// lowercase addresses. Addresses the person removed are never added, and
/// generated ones only when `only` asks for them by name.
fn record_messages(
    storage: &mut dyn Storage,
    summaries: &[MessageSummary],
    now: i64,
    collection: Collection,
    only: Option<&HashSet<String>>,
) -> Result<bool, Error> {
    let own = own_addresses(storage)?;
    let forgotten: HashSet<String> = storage.forgotten_addresses()?.into_iter().collect();
    let mut changed = false;
    for summary in summaries {
        if summary.flags.draft || (only.is_none() && leaves_list(summary, &own)) {
            continue;
        }
        let at = match collection {
            Collection::Count => now,
            Collection::Seed => summary.date,
        };
        let mut people: Vec<(&str, Option<String>)> = Vec::new();
        for person in summary
            .from
            .iter()
            .chain(summary.to.iter())
            .chain(summary.cc.iter())
        {
            let address = person.address.trim();
            if address.is_empty()
                || people
                    .iter()
                    .any(|(known, _)| known.eq_ignore_ascii_case(address))
            {
                continue;
            }
            people.push((address, clean_name(person.name.as_deref())));
        }
        for (address, name) in people {
            let lower = address.to_lowercase();
            if own.contains(&lower) || only.is_some_and(|only| !only.contains(&lower)) {
                continue;
            }
            let existing = holder(storage, address)?;
            match (contact_update(collection, existing.is_some()), existing) {
                (ContactUpdate::Count, Some(mut stored)) => {
                    stored.contact.uses = stored.contact.uses.saturating_add(1);
                    stored.contact.last_used = Some(at);
                    if stored.contact.collected
                        && stored.contact.fields.name.is_empty()
                        && let Some(name) = name
                    {
                        stored.contact.fields.name = name;
                    }
                    storage.update_contact(&stored)?;
                }
                (ContactUpdate::Add, None)
                    if !forgotten.contains(&lower)
                        && (only.is_some() || GeneratedAddress::of(address).is_none()) =>
                {
                    let fields = ContactFields {
                        name: name.unwrap_or_default(),
                        emails: vec![ContactEmail {
                            address: address.to_owned(),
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
                            last_used: Some(at),
                            source: None,
                        },
                        link: None,
                        vcard: None,
                        members: None,
                        state: ContactState::Clean,
                    })?;
                }
                _ => continue,
            }
            changed = true;
        }
    }
    Ok(changed)
}

/// Whether the recipient `address` of `entry` is a generated one that came
/// with the mail. A reply takes its recipients from the message it answers;
/// in any other message the person named them, as they do to write to the
/// random address of their task list or board.
fn made_up_for(entry: &OutboxEntry, address: &str) -> bool {
    match GeneratedAddress::of(address) {
        Some(GeneratedAddress::Command) => true,
        Some(GeneratedAddress::Random) => entry.reply_of.is_some(),
        None => false,
    }
}

/// Records that the person sent `entry`: every recipient, and the sender of
/// the message it answers, gets a use now. A person without a contact gets
/// a collected one. Returns whether any contact changed. The person's own
/// addresses and generated ones are not collected, and mail the engine made
/// itself is not recorded.
pub(crate) fn record_sent(
    storage: &mut dyn Storage,
    entry: &OutboxEntry,
    now: i64,
) -> Result<bool, Error> {
    if made_by_engine(entry) || !storage.remember_recipients()? {
        return Ok(false);
    }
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
    let copies = entry
        .copies
        .iter()
        .filter(|copy| copy.state != crate::CopyState::Discarded)
        .map(|copy| &copy.recipient);
    for address in entry.envelope.recipients.iter().chain(copies) {
        let name = entry
            .item
            .to
            .iter()
            .find(|to| crate::compose::same_address(&to.address, address))
            .and_then(|to| to.name.as_deref());
        add(&crate::compose::shown_address(address), name);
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
    let forgotten: HashSet<String> = storage.forgotten_addresses()?.into_iter().collect();
    let mut changed = false;
    for (address, name) in people {
        let lower = address.to_lowercase();
        if own.contains(&lower) {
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
            None if forgotten.contains(&lower) || made_up_for(entry, &address) => continue,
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
                    members: None,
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
