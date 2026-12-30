//! The settings a person's devices share: a copy kept elsewhere, merged with
//! this device's setting by setting.
//!
//! Every setting is one item, told by its kind, its account and its name.
//! The state of the last round holds two digests of each: how it was here,
//! and how it was in the copy. They need not agree (a device keeps its own
//! server settings, say), so each side is compared with its own past to see
//! which one changed. An item of a kind this version does not know passes
//! through the copy untouched.
//!
//! What stays out is told at [`Query::MergeSettings`].
//!
//! [`Query::MergeSettings`]: fluxmail_proto::Query::MergeSettings

use std::collections::{BTreeMap, BTreeSet, HashMap};

use fluxmail_proto::{
    Account, AccountId, Bytes, ContactId, EmailAddress, Event, KeywordHue, MailboxId, ProxyMode,
    ProxyRoute, RestoreReport, Rule, RuleAction, Search, SearchScope, SenderDecision,
    ServerSettings, SettingsApplied, SettingsMerge, Tag,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    AccountBackup, BackupReason, ContactBackup, KeyBackup, NetworkBackup, SearchBinding, Version,
    backup_format_supported, folder_backup, identity_backup, is_local, map_rule, new_route,
    own_addresses,
};
use crate::engine::Engine;
use crate::{Error, driver};

#[cfg(test)]
mod tests;

/// The version of the copy's layout. A new kind of item needs no new one.
const FORMAT: u32 = super::FORMAT;

const ACCOUNT: &str = "account";
const NAME: &str = "name";
const IDENTITY: &str = "identity";
const JUNK_FILTER: &str = "junk_filter";
const ACCOUNT_PROXY: &str = "account_proxy";
const FORGOTTEN: &str = "forgotten";
const CONTACT: &str = "contact";
const CONTACT_GROUP: &str = "contact_group";
const TAG: &str = "tag";
const SAVED_SEARCH: &str = "saved_search";
const PROXY: &str = "proxy";
const PROXY_MODE: &str = "proxy_mode";
const PROXY_BYPASS: &str = "proxy_bypass";
const KEY: &str = "key";
const FOLDER_NOTIFY: &str = "folder_notify";
const VIP: &str = "vip";
const SENDER: &str = "sender";
const SCREENING: &str = "screening";
const RULES: &str = "rules";

/// In the order they are applied: what others refer to comes first.
const KINDS: [&str; 19] = [
    ACCOUNT,
    NAME,
    IDENTITY,
    JUNK_FILTER,
    ACCOUNT_PROXY,
    FORGOTTEN,
    CONTACT,
    CONTACT_GROUP,
    TAG,
    SAVED_SEARCH,
    PROXY,
    PROXY_MODE,
    PROXY_BYPASS,
    KEY,
    FOLDER_NOTIFY,
    VIP,
    SENDER,
    SCREENING,
    RULES,
];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Key {
    kind: String,
    /// The lowercase address of the account it belongs to, or empty.
    account: String,
    name: String,
}

type Items = BTreeMap<Key, Value>;

#[derive(Serialize, Deserialize)]
struct Copy {
    format: u32,
    items: Vec<Item>,
}

#[derive(Serialize, Deserialize)]
struct Item {
    #[serde(flatten)]
    key: Key,
    value: Value,
}

/// How an item was when both sides were last looked at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Past {
    here: String,
    /// `None` for one the copy lacked and this device kept.
    cloud: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct State {
    /// The highest number an identity had. An account whose identities are
    /// all newer was made anew under its address and has no past; its own
    /// number can be one that was given out before.
    newest_identity: i64,
    items: Vec<PastItem>,
}

#[derive(Serialize, Deserialize)]
struct PastItem {
    #[serde(flatten)]
    key: Key,
    #[serde(flatten)]
    past: Past,
}

#[derive(Serialize, Deserialize)]
struct TagItem {
    name: String,
    color: KeywordHue,
}

#[derive(Serialize, Deserialize)]
struct GroupItem {
    /// Member keys, sorted.
    members: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct SearchItem {
    name: String,
    /// Without the numbers this device gave its accounts, folders and tags.
    search: Search,
    tag: Option<String>,
    path: Option<Vec<String>>,
}

/// This device's side.
struct Local {
    /// The oldest identity of each account.
    accounts: BTreeMap<String, i64>,
    newest_identity: i64,
    items: Items,
}

struct Change<'a> {
    key: &'a Key,
    /// `None` for one that was removed.
    value: Option<&'a Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Same,
    /// Different, and it stays so: nothing changed since, or nothing tells
    /// which one is newer.
    Settled,
    Here,
    Cloud,
}

impl Engine {
    pub(in crate::engine) fn settings_edited(
        &self,
        state: Option<&Bytes>,
        left_out: &[EmailAddress],
    ) -> Result<bool, Error> {
        let left_out = lowercase(left_out);
        let local = self.local_items(&left_out)?;
        let past = read_state(state, &local.accounts, &left_out)?;
        Ok(past.len() != local.items.len()
            || local.items.iter().any(|(key, value)| {
                past.get(key)
                    .is_none_or(|past| past.here != digest_of(value))
            }))
    }

    pub(in crate::engine) fn merge_settings(
        &self,
        cloud: Option<&Bytes>,
        state: Option<&Bytes>,
        left_out: &[EmailAddress],
        remove: &[EmailAddress],
    ) -> Result<SettingsMerge, Error> {
        let first = cloud.is_none();
        let cloud = cloud.map(read_copy).transpose()?.unwrap_or_default();
        let mut left_out = lowercase(left_out);
        let remove = lowercase(remove);
        let local = self.local_items(&left_out)?;
        let past = read_state(state, &local.accounts, &left_out)?;
        let withdrawn: BTreeSet<String> = if first {
            BTreeSet::new()
        } else {
            past.iter()
                .filter(|(key, past)| {
                    key.kind == ACCOUNT && past.cloud.is_some() && !cloud.contains_key(key)
                })
                .map(|(key, _)| key.account.clone())
                .collect()
        };
        left_out.extend(withdrawn.iter().cloned());

        let mut merged = Items::new();
        let keys: BTreeSet<&Key> = cloud.keys().chain(local.items.keys()).collect();
        for key in keys {
            if remove.contains(&key.account) {
                continue;
            }
            let (here, there) = (local.items.get(key), cloud.get(key));
            let taken = if local.shares(&key.account, &left_out)
                && verdict(here, there, past.get(key)) == Verdict::Here
            {
                here
            } else {
                there
            };
            if let Some(value) = taken {
                merged.insert(key.clone(), value.clone());
            }
        }
        let offered = merged
            .keys()
            .filter(|key| key.kind == ACCOUNT && !local.accounts.contains_key(&key.account))
            .filter_map(|key| EmailAddress::parse(&key.account).ok())
            .collect();
        Ok(SettingsMerge {
            changed: first || merged != cloud,
            data: write_copy(merged)?,
            offered,
            withdrawn: withdrawn
                .iter()
                .filter_map(|address| EmailAddress::parse(address).ok())
                .collect(),
        })
    }

    pub(in crate::engine) fn apply_settings(
        &self,
        data: &Bytes,
        state: Option<&Bytes>,
        left_out: &[EmailAddress],
        add: &[EmailAddress],
    ) -> Result<(), Error> {
        let cloud = read_copy(data)?;
        let left_out = lowercase(left_out);
        let add = lowercase(add);
        let before = self.local_items(&left_out)?;
        let mut past = read_state(state, &before.accounts, &left_out)?;

        let keys: BTreeSet<&Key> = cloud.keys().chain(before.items.keys()).collect();
        let mut changes: Vec<Change<'_>> = keys
            .into_iter()
            .filter(|key| {
                before.shares(&key.account, &left_out)
                    || (add.contains(&key.account) && !before.accounts.contains_key(&key.account))
            })
            .filter_map(|key| {
                let value = cloud.get(key);
                (verdict(before.items.get(key), value, past.get(key)) == Verdict::Cloud)
                    .then_some(Change { key, value })
            })
            .collect();
        // An account keeps one identity at any time, so removals come last.
        changes.sort_by_key(|change| change.value.is_none());
        let failed = self.take_changes(&changes, &cloud);
        let mut unfinished = !failed.is_empty();
        let taken: BTreeSet<&Key> = changes.iter().map(|change| change.key).collect();

        let after = self.local_items(&left_out)?;
        let mut items = Vec::with_capacity(after.items.len());
        for (key, now) in after.items {
            let there = cloud.get(&key);
            let settled = |value: &Value| {
                Some(Past {
                    here: digest_of(value),
                    cloud: there.map(digest_of),
                })
            };
            let entry = if failed.contains(&key) {
                past.remove(&key)
            } else if taken.contains(&key) {
                settled(&now)
            } else {
                // As it was before: a change made meanwhile is still to be
                // shared, and so is one the copy does not have yet.
                let was = before.items.get(&key);
                match (was, verdict(was, there, past.get(&key))) {
                    (Some(was), Verdict::Same | Verdict::Settled) => settled(was),
                    _ => {
                        unfinished = true;
                        past.remove(&key)
                    }
                }
            };
            if let Some(past) = entry {
                items.push(PastItem { key, past });
            }
        }
        let state = serde_json::to_vec(&State {
            newest_identity: after.newest_identity,
            items,
        })
        .map_err(invalid)?;
        self.shared
            .lock()?
            .publish(Event::SettingsApplied(SettingsApplied {
                state: Bytes(state),
                unfinished,
            }));
        Ok(())
    }

    // ------------------------------------------------- what is on this device

    fn local_items(&self, left_out: &BTreeSet<String>) -> Result<Local, Error> {
        let mut items = Items::new();
        let accounts = self.shared.lock()?.accounts()?;
        for account in &accounts {
            if !left_out.contains(&lower(&account.address)) {
                self.account_items(account, &mut items)?;
            }
        }
        self.key_items(&mut items)?;

        let storage = self.shared.lock()?;
        for stored in storage.contacts(&[])? {
            if is_local(&stored) && !stored.contact.collected {
                put(
                    &mut items,
                    (CONTACT, "", &stored.contact.uid),
                    &stored.contact.fields,
                )?;
            }
        }
        for stored in storage.contact_groups()? {
            if is_local(&stored) {
                let mut members = stored.members.unwrap_or_default();
                members.sort_unstable();
                let name = &stored.contact.fields.name;
                put(
                    &mut items,
                    (CONTACT_GROUP, "", name),
                    &GroupItem { members },
                )?;
            }
        }
        for address in storage.forgotten_addresses()? {
            put(&mut items, (FORGOTTEN, "", &address), &true)?;
        }
        let tags = storage.tags()?;
        for Tag { name, color, .. } in &tags {
            let item = TagItem {
                name: name.clone(),
                color: *color,
            };
            put(&mut items, (TAG, "", &name.to_lowercase()), &item)?;
        }
        let (new_mail, searches) = folder_backup(&*storage, &mut Vec::new())?;
        for saved in searches {
            let (account, path) = match saved.binding {
                Some(binding) => (lower(&binding.account), binding.path),
                None => (String::new(), None),
            };
            if left_out.contains(&account) {
                continue;
            }
            let mut search = saved.search;
            search.scope = match search.scope {
                SearchScope::Account(_) => SearchScope::Account(AccountId::new(0)),
                SearchScope::Mailbox(_) => SearchScope::Mailbox(MailboxId::new(0)),
                scope => scope,
            };
            let tag = search.criteria.tag.take().and_then(|id| {
                tags.iter()
                    .find(|tag| tag.id == id)
                    .map(|tag| tag.name.clone())
            });
            let key = saved.name.to_lowercase();
            let item = SearchItem {
                name: saved.name,
                search,
                tag,
                path,
            };
            put(&mut items, (SAVED_SEARCH, &account, &key), &item)?;
        }
        for folder in new_mail.folders {
            let account = lower(&folder.account);
            if !left_out.contains(&account) {
                let path = serde_json::to_string(&folder.path).map_err(invalid)?;
                put(&mut items, (FOLDER_NOTIFY, &account, &path), &folder.notify)?;
            }
        }
        for address in new_mail.vip {
            put(&mut items, (VIP, "", &lower(&address)), &true)?;
        }
        let network = storage.network()?;
        if let Some(proxy) = &network.proxy {
            put(&mut items, (PROXY, "", ""), proxy)?;
        }
        if network.options.mode != ProxyMode::default() {
            put(&mut items, (PROXY_MODE, "", ""), &network.options.mode)?;
        }
        if !network.options.bypass.is_empty() {
            put(&mut items, (PROXY_BYPASS, "", ""), &network.options.bypass)?;
        }
        let policies = storage.sender_policies()?;
        for (senders, decision) in [
            (&policies.accepted, SenderDecision::Accept),
            (&policies.blocked, SenderDecision::Block),
        ] {
            for sender in senders {
                put(&mut items, (SENDER, "", sender), &decision)?;
            }
        }
        if policies.screening {
            put(&mut items, (SCREENING, "", ""), &true)?;
        }
        let identities = storage.identities(None)?;
        let oldest = |id| {
            identities
                .iter()
                .filter(|identity| identity.account == id)
                .map(|identity| identity.id.get())
                .min()
                .unwrap_or(i64::MAX)
        };
        Ok(Local {
            accounts: accounts
                .iter()
                .map(|account| (lower(&account.address), oldest(account.id)))
                .collect(),
            newest_identity: identities
                .iter()
                .map(|identity| identity.id.get())
                .max()
                .unwrap_or(0),
            items,
        })
    }

    fn account_items(&self, account: &Account, items: &mut Items) -> Result<(), Error> {
        let (id, address) = (account.id, lower(&account.address));
        put(items, (ACCOUNT, &address, ""), &account.settings)?;
        put(items, (NAME, &address, ""), &account.display_name)?;
        let paths: HashMap<MailboxId, Vec<String>> = {
            let storage = self.shared.lock()?;
            if !keeps_identities_on_server(account) {
                for identity in storage.identities(Some(id))? {
                    if identity.remote_id.is_none() {
                        let name = lower(&identity.address);
                        put(
                            items,
                            (IDENTITY, &address, &name),
                            &identity_backup(&identity),
                        )?;
                    }
                }
            }
            if storage.junk_filter(id, &[])?.enabled {
                put(items, (JUNK_FILTER, &address, ""), &true)?;
            }
            if let Some(entry) = storage
                .network()?
                .account_proxies
                .iter()
                .find(|entry| entry.account == id)
            {
                put(items, (ACCOUNT_PROXY, &address, ""), &entry.route)?;
            }
            storage
                .mailboxes(Some(id))?
                .into_iter()
                .map(|stored| (stored.mailbox.id, stored.mailbox.path))
                .collect()
        };
        if account.settings.is_some() && self.runs_rules_here(id)? {
            let rules: Vec<Rule<Vec<String>>> = self
                .rules(id)?
                .rules
                .into_iter()
                .filter(|rule| !sends_mail(rule))
                .filter_map(|rule| map_rule(rule, &mut |folder| paths.get(&folder).cloned()))
                .map(|rule| Rule { id: None, ..rule })
                .collect();
            if !rules.is_empty() {
                put(items, (RULES, &address, ""), &rules)?;
            }
        }
        Ok(())
    }

    /// The keys of other people. Whether one was verified is for each
    /// device to say, and the person's own are of no use without their
    /// secret part.
    fn key_items(&self, items: &mut Items) -> Result<(), Error> {
        let keys = self.shared.lock()?.keys()?;
        for key in keys.into_iter().filter(|key| !key.pending && !key.secret) {
            match self.export_key(key.id) {
                Ok(text) => put(items, (KEY, "", &key.fingerprint.to_lowercase()), &text)?,
                Err(error) => log::warn!("a key is not shared: {error}"),
            }
        }
        Ok(())
    }

    // -------------------------------------------- what the shared copy changes

    /// Applies `changes` and returns those to be tried again.
    fn take_changes(&self, changes: &[Change<'_>], cloud: &Items) -> BTreeSet<Key> {
        let mut failed = BTreeSet::new();
        for kind in KINDS {
            let changes: Vec<&Change<'_>> = changes
                .iter()
                .filter(|change| change.key.kind == kind)
                .collect();
            if changes.is_empty() {
                continue;
            }
            let together = match kind {
                FORGOTTEN => self.take_forgotten(&changes),
                CONTACT => self.take_contacts(&changes),
                VIP => self.take_vips(&changes),
                SENDER => self.take_senders(&changes),
                _ => {
                    for change in changes {
                        let done = self.take_change(change, cloud).unwrap_or_else(|error| {
                            log::warn!("a shared {kind} is not applied: {error}");
                            false
                        });
                        if !done {
                            failed.insert(change.key.clone());
                        }
                    }
                    continue;
                }
            };
            if let Err(error) = together {
                log::warn!("shared {kind} items are not applied: {error}");
                failed.extend(changes.iter().map(|change| change.key.clone()));
            }
        }
        failed
    }

    /// Whether the change is dealt with, or has to wait for something that
    /// is not here yet.
    fn take_change(&self, change: &Change<'_>, cloud: &Items) -> Result<bool, Error> {
        let Change { key, value } = change;
        if !key.account.is_empty() {
            let address = EmailAddress::parse(&key.account)
                .map_err(|error| Error::InvalidBackup(error.to_string()))?;
            return match self.account_with_address(&address)? {
                Some(account) => self.take_account_change(&account, key, *value),
                None if key.kind == ACCOUNT => self.take_account(address, *value, cloud),
                // The account could not be made.
                None => Ok(false),
            };
        }
        match (key.kind.as_str(), *value) {
            (CONTACT_GROUP, value) => {
                let held = self
                    .shared
                    .lock()?
                    .contact_groups()?
                    .into_iter()
                    .find(|stored| is_local(stored) && stored.contact.fields.name == key.name)
                    .map(|stored| stored.contact.id);
                match (held, value) {
                    (Some(id), Some(value)) => {
                        self.set_contact_group_keys(id, read::<GroupItem>(value)?.members)?;
                    }
                    (None, Some(value)) => {
                        let members = read::<GroupItem>(value)?.members;
                        self.restore_contact_group(None, &key.name, members)?;
                    }
                    (Some(id), None) => self.remove_contact_group(id)?,
                    (None, None) => {}
                }
            }
            // Removing a tag takes it off the mail, on the server too, and a
            // renamed one looks removed from here.
            (TAG, Some(value)) => {
                let wanted: TagItem = read(value)?;
                match self.tag_named(&wanted.name)? {
                    Some(tag) => self.update_tag(tag.id, &wanted.name, wanted.color)?,
                    None => self.add_tag(&wanted.name, wanted.color)?,
                }
            }
            (SAVED_SEARCH, value) => return self.take_search(key, value),
            (PROXY, Some(value)) => self.take_network(NetworkBackup {
                proxy: Some(read(value)?),
                ..NetworkBackup::default()
            })?,
            (PROXY_MODE, Some(value)) => self.take_network(NetworkBackup {
                mode: read(value)?,
                ..NetworkBackup::default()
            })?,
            (PROXY_BYPASS, Some(value)) => self.take_network(NetworkBackup {
                bypass: read(value)?,
                ..NetworkBackup::default()
            })?,
            (KEY, Some(value)) => self.take_key(key, value)?,
            (SCREENING, value) => self.set_sender_screening(value.is_some())?,
            _ => {}
        }
        Ok(true)
    }

    fn take_account(
        &self,
        address: EmailAddress,
        settings: Option<&Value>,
        cloud: &Items,
    ) -> Result<bool, Error> {
        let Some(settings) = settings else {
            return Ok(true);
        };
        let settings: Option<ServerSettings> = read(settings)?;
        let display_name = cloud
            .get(&key_of((NAME, &lower(&address), "")))
            .and_then(Value::as_str)
            .unwrap_or(address.as_str())
            .to_owned();
        // The rest follows as changes of its own.
        self.restore_account(
            AccountBackup {
                address,
                display_name,
                settings,
                identities: Vec::new(),
                rules: None,
                vacation: None,
                junk_filter: false,
                proxy: None,
            },
            &mut RestoreReport::default(),
        )?;
        Ok(true)
    }

    /// A change to an account that is here. Its server settings stay: they
    /// say where its password goes.
    fn take_account_change(
        &self,
        account: &Account,
        key: &Key,
        value: Option<&Value>,
    ) -> Result<bool, Error> {
        let id = account.id;
        match (key.kind.as_str(), value) {
            (NAME, Some(value)) => self.update_account(id, &read::<String>(value)?)?,
            (IDENTITY, value) if !keeps_identities_on_server(account) => {
                let held = self
                    .shared
                    .lock()?
                    .identities(Some(id))?
                    .into_iter()
                    .find(|identity| lower(&identity.address) == key.name)
                    .map(|identity| identity.id);
                match (held, value) {
                    (Some(identity), Some(value)) => {
                        self.update_identity(identity, read(value)?)?
                    }
                    (None, Some(value)) => self.add_identity(id, read(value)?)?,
                    (Some(identity), None) => self.remove_identity(identity)?,
                    (None, None) => {}
                }
            }
            (JUNK_FILTER, value) => self.set_junk_filter(id, value.is_some())?,
            (ACCOUNT_PROXY, Some(value)) => {
                let routed = self
                    .shared
                    .lock()?
                    .network()?
                    .account_proxies
                    .iter()
                    .any(|entry| entry.account == id);
                // One with a password is the person's to enter.
                if !routed && let Some(route) = new_route(read::<ProxyRoute>(value)?) {
                    self.set_account_proxy(id, Some(route))?;
                }
            }
            (FOLDER_NOTIFY, value) => {
                let path: Vec<String> = serde_json::from_str(&key.name).map_err(invalid)?;
                let mailbox = self
                    .shared
                    .lock()?
                    .mailboxes(Some(id))?
                    .into_iter()
                    .find(|stored| stored.mailbox.path == path)
                    .map(|stored| stored.mailbox.id);
                match mailbox {
                    Some(mailbox) => {
                        self.set_mailbox_notify(mailbox, value.map(read).transpose()?)?;
                    }
                    None => return Ok(value.is_none()),
                }
            }
            (SAVED_SEARCH, value) => return self.take_search(key, value),
            (RULES, value) => return self.take_rules(account, value),
            _ => {}
        }
        Ok(true)
    }

    /// Replaces the account's rules, but for those that send mail: they are
    /// this device's own and keep their place.
    fn take_rules(&self, account: &Account, value: Option<&Value>) -> Result<bool, Error> {
        let id = account.id;
        if account.settings.is_none() || !self.runs_rules_here(id)? {
            return Ok(true);
        }
        let wanted: Vec<Rule<Vec<String>>> = value.map(read).transpose()?.unwrap_or_default();
        let ids: HashMap<Vec<String>, MailboxId> = self
            .shared
            .lock()?
            .mailboxes(Some(id))?
            .into_iter()
            .map(|stored| (stored.mailbox.path, stored.mailbox.id))
            .collect();
        let Some(mut rules) = wanted
            .into_iter()
            .map(|rule| map_rule(rule, &mut |path| ids.get(&path).copied()))
            .collect::<Option<Vec<Rule>>>()
        else {
            return Ok(false);
        };
        for (place, rule) in self.rules(id)?.rules.into_iter().enumerate() {
            if sends_mail(&rule) {
                rules.insert(place.min(rules.len()), rule);
            }
        }
        self.set_rules(id, rules)?;
        Ok(true)
    }

    fn take_search(&self, key: &Key, value: Option<&Value>) -> Result<bool, Error> {
        let held = self
            .saved_searches()?
            .into_iter()
            .find(|saved| saved.name.to_lowercase() == key.name)
            .map(|saved| saved.id);
        let Some(value) = value else {
            if let Some(id) = held {
                self.remove_saved_search(id)?;
            }
            return Ok(true);
        };
        let SearchItem {
            name,
            mut search,
            tag,
            path,
        } = read(value)?;
        if !key.account.is_empty() {
            let binding = SearchBinding {
                account: EmailAddress::parse(&key.account)
                    .map_err(|error| Error::InvalidBackup(error.to_string()))?,
                path,
            };
            search.scope = match self.resolve_search_binding(search.scope, binding)? {
                Ok(scope) => scope,
                Err(reason) => return Ok(reason != BackupReason::FolderMissing),
            };
        }
        if let Some(tag) = tag {
            let Some(tag) = self.tag_named(&tag)? else {
                return Ok(false);
            };
            search.criteria.tag = Some(tag.id);
        }
        match held {
            Some(id) => self.update_saved_search(id, &name, search)?,
            None => self.add_saved_search(&name, search)?,
        }
        Ok(true)
    }

    fn take_network(&self, network: NetworkBackup) -> Result<(), Error> {
        self.restore_network(network, &mut Vec::new())
    }

    fn take_key(&self, key: &Key, value: &Value) -> Result<(), Error> {
        let backup = KeyBackup {
            fingerprint: key.name.clone(),
            account: None,
            verified: false,
            data: Bytes(read::<String>(value)?.into_bytes()),
            secret: false,
        };
        self.restore_keys(vec![(backup, None)], &mut RestoreReport::default())
    }

    fn take_forgotten(&self, changes: &[&Change<'_>]) -> Result<(), Error> {
        let (forgotten, back) = names(changes);
        self.restore_forgotten(&forgotten)?;
        if back.is_empty() {
            return Ok(());
        }
        self.restore_forgotten_addresses(&back)
    }

    fn take_contacts(&self, changes: &[&Change<'_>]) -> Result<(), Error> {
        let held: HashMap<String, ContactId> = self
            .shared
            .lock()?
            .contacts(&[])?
            .into_iter()
            .filter(|stored| is_local(stored) && !stored.contact.collected)
            .map(|stored| (stored.contact.uid, stored.contact.id))
            .collect();
        let (mut added, mut removed) = (Vec::new(), Vec::new());
        for change in changes {
            match (held.get(&change.key.name), change.value) {
                (Some(id), Some(value)) => self.update_contact(*id, None, read(value)?)?,
                (None, Some(value)) => added.push(ContactBackup {
                    uid: Some(change.key.name.clone()),
                    fields: read(value)?,
                }),
                (Some(id), None) => removed.push(*id),
                (None, None) => {}
            }
        }
        self.restore_contacts(added, &mut RestoreReport::default())?;
        self.remove_contacts(&removed)
    }

    fn take_vips(&self, changes: &[&Change<'_>]) -> Result<(), Error> {
        let (added, removed) = names(changes);
        let mut vips: BTreeSet<String> = self.shared.lock()?.vip_senders()?.into_iter().collect();
        vips.extend(added);
        vips.retain(|address| !removed.contains(address));
        self.set_vip_senders(
            vips.iter()
                .filter_map(|address| EmailAddress::parse(address).ok())
                .collect(),
        )
    }

    fn take_senders(&self, changes: &[&Change<'_>]) -> Result<(), Error> {
        let own = own_addresses(&*self.shared.lock()?)?;
        let (mut accepted, mut blocked) = (Vec::new(), Vec::new());
        for change in changes {
            if let Some(value) = change.value
                && !own.contains(&change.key.name)
            {
                match read(value)? {
                    SenderDecision::Accept => accepted.push(change.key.name.clone()),
                    SenderDecision::Block => blocked.push(change.key.name.clone()),
                }
            }
        }
        for (senders, decision) in [
            (accepted, SenderDecision::Accept),
            (blocked, SenderDecision::Block),
        ] {
            if !senders.is_empty() {
                self.decide_senders(&senders, decision)?;
            }
        }
        let (_, undecided) = names(changes);
        if undecided.is_empty() {
            return Ok(());
        }
        self.forget_senders(&undecided)
    }

    fn tag_named(&self, name: &str) -> Result<Option<Tag>, Error> {
        let name = name.to_lowercase();
        Ok(self
            .tags()?
            .into_iter()
            .find(|tag| tag.name.to_lowercase() == name))
    }
}

impl Local {
    /// Whether what belongs to `account` (or to none) is merged at all.
    fn shares(&self, account: &str, left_out: &BTreeSet<String>) -> bool {
        account.is_empty() || (self.accounts.contains_key(account) && !left_out.contains(account))
    }
}

/// Which side a differing item comes from.
fn verdict(here: Option<&Value>, there: Option<&Value>, past: Option<&Past>) -> Verdict {
    if here == there {
        return Verdict::Same;
    }
    let Some(past) = past else {
        return match (here, there) {
            (Some(_), None) => Verdict::Here,
            (None, Some(_)) => Verdict::Cloud,
            _ => Verdict::Settled,
        };
    };
    let edited_here = here.map(digest_of).as_ref() != Some(&past.here);
    let edited_there = there.map(digest_of) != past.cloud;
    match (edited_here, edited_there) {
        (false, false) => Verdict::Settled,
        (true, false) => Verdict::Here,
        (false, true) => Verdict::Cloud,
        // An edit outlives a removal.
        (true, true) if here.is_some() => Verdict::Here,
        (true, true) => Verdict::Cloud,
    }
}

/// Every device that has the rule would send the mail again.
fn sends_mail<F>(rule: &Rule<F>) -> bool {
    rule.actions.iter().any(|action| {
        matches!(
            action,
            RuleAction::Forward(_)
                | RuleAction::ForwardAsAttachment(_)
                | RuleAction::Redirect(_)
                | RuleAction::Notify { .. }
        )
    })
}

fn keeps_identities_on_server(account: &Account) -> bool {
    account
        .settings
        .as_ref()
        .is_some_and(driver::identities_on_server)
}

/// The names of what was set and of what was removed.
fn names(changes: &[&Change<'_>]) -> (Vec<String>, Vec<String>) {
    let (set, removed): (Vec<&Change<'_>>, Vec<_>) =
        changes.iter().partition(|change| change.value.is_some());
    let names = |changes: Vec<&Change<'_>>| {
        changes
            .into_iter()
            .map(|change| change.key.name.clone())
            .collect()
    };
    (names(set), names(removed))
}

fn lower(address: &EmailAddress) -> String {
    address.as_str().to_lowercase()
}

fn lowercase(addresses: &[EmailAddress]) -> BTreeSet<String> {
    addresses.iter().map(lower).collect()
}

fn key_of((kind, account, name): (&str, &str, &str)) -> Key {
    Key {
        kind: kind.to_owned(),
        account: account.to_owned(),
        name: name.to_owned(),
    }
}

fn put(items: &mut Items, key: (&str, &str, &str), value: &impl Serialize) -> Result<(), Error> {
    items.insert(key_of(key), serde_json::to_value(value).map_err(invalid)?);
    Ok(())
}

fn read<T: DeserializeOwned>(value: &Value) -> Result<T, Error> {
    T::deserialize(value).map_err(invalid)
}

fn read_copy(data: &Bytes) -> Result<Items, Error> {
    let version: Version = serde_json::from_slice(&data.0).map_err(invalid)?;
    if !backup_format_supported(version.format) {
        return Err(Error::BackupTooNew {
            found: version.format,
            supported: FORMAT,
        });
    }
    let copy: Copy = serde_json::from_slice(&data.0).map_err(invalid)?;
    Ok(copy
        .items
        .into_iter()
        .map(|item| (item.key, item.value))
        .collect())
}

fn write_copy(items: Items) -> Result<Bytes, Error> {
    let copy = Copy {
        format: FORMAT,
        items: items
            .into_iter()
            .map(|(key, value)| Item { key, value })
            .collect(),
    };
    Ok(Bytes(serde_json::to_vec(&copy).map_err(invalid)?))
}

/// The past of what is merged now.
fn read_state(
    state: Option<&Bytes>,
    accounts: &BTreeMap<String, i64>,
    left_out: &BTreeSet<String>,
) -> Result<BTreeMap<Key, Past>, Error> {
    let state: State = match state {
        Some(state) => serde_json::from_slice(&state.0).map_err(invalid)?,
        None => State::default(),
    };
    Ok(state
        .items
        .into_iter()
        .filter(|item| {
            let account = &item.key.account;
            account.is_empty()
                || (!left_out.contains(account)
                    && accounts
                        .get(account)
                        .is_some_and(|oldest| *oldest <= state.newest_identity))
        })
        .map(|item| (item.key, item.past))
        .collect())
}

fn digest_of(value: &Value) -> String {
    let mut hasher = Sha256::new();
    feed(&mut hasher, value);
    hasher
        .finalize()
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Feeds `value` with the fields of its objects in one order.
fn feed(hasher: &mut Sha256, value: &Value) {
    match value {
        Value::Object(fields) => {
            hasher.update(b"{");
            for (name, value) in fields.iter().collect::<BTreeMap<_, _>>() {
                hasher.update(Value::from(name.as_str()).to_string());
                feed(hasher, value);
            }
            hasher.update(b"}");
        }
        Value::Array(values) => {
            hasher.update(b"[");
            for value in values {
                feed(hasher, value);
                hasher.update(b",");
            }
            hasher.update(b"]");
        }
        scalar => hasher.update(scalar.to_string()),
    }
}

fn invalid(error: serde_json::Error) -> Error {
    Error::InvalidBackup(error.to_string())
}
