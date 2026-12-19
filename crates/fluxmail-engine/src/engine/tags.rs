//! Tags: names and colors the person puts on messages of any account, and
//! the per-message local tags.
//!
//! A tag lives on this device always, so every account can hold it. Where
//! the account's server can hold the tag's name, the engine also puts it on
//! the messages there through the existing keywords (IMAP/JMAP keywords, Gmail
//! labels, Outlook categories). A server that drops the keyword (a mailbox
//! without `\*` PERMANENTFLAGS) must not lose the local tag: the two live
//! apart in storage and a later flag sync only replaces keywords.

use std::collections::{BTreeMap, BTreeSet};

use fluxmail_proto::{
    AccountId, Event, KeywordHue, MailboxId, MessageId, MessageSummary, ServerSettings, Tag, TagId,
    is_keyword_atom,
};

use super::Engine;
use super::place::place;
use crate::{Error, Storage, StorageError};

/// How many characters a tag name may have.
const MAX_TAG_NAME_CHARS: usize = 256;

/// How an account's server can hold a tag's name.
#[derive(Clone, Copy)]
enum Mirror {
    /// Not at all (POP3).
    None,
    /// Only as a protocol keyword atom (plain IMAP, JMAP).
    Atom,
    /// Any name: Outlook categories, Gmail labels, and Gmail over IMAP
    /// (whose writer quotes and sends labels with `X-GM-LABELS`).
    Any,
}

impl Mirror {
    fn of(storage: &dyn Storage, account: AccountId) -> Result<Self, Error> {
        let Some(stored) = storage.account(account)? else {
            return Ok(Self::None);
        };
        let Some(settings) = stored.settings else {
            return Ok(Self::None);
        };
        Ok(match settings {
            ServerSettings::Imap(imap) => {
                if gmail_imap(&imap) {
                    Self::Any
                } else {
                    Self::Atom
                }
            }
            ServerSettings::Jmap(_) => Self::Atom,
            ServerSettings::Graph(_) => Self::Any,
            ServerSettings::Gmail(_) => Self::Any,
            ServerSettings::Pop3(_) => Self::None,
        })
    }

    fn allows(self, name: &str) -> bool {
        match self {
            Self::None => false,
            Self::Atom => is_keyword_atom(name) && mirrors_clean_name(name, 255),
            Self::Any => mirrors_clean_name(name, 255),
        }
    }
}

/// A tag name a server may hold: no leading `$` or `\` (protocol control
/// keywords and flags), at least one alphanumeric, and within `max` chars.
fn mirrors_clean_name(name: &str, max: usize) -> bool {
    name.chars().count() <= max
        && !name.starts_with(['$', '\\'])
        && name.chars().any(char::is_alphanumeric)
}

/// Whether `imap` is Gmail's IMAP endpoint (or a Google account), whose
/// writer sends non-flag keywords as `X-GM-LABELS` with quoting.
fn gmail_imap(imap: &fluxmail_proto::ImapSettings) -> bool {
    let host = imap
        .incoming
        .host
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host == "gmail.com"
        || host.ends_with(".gmail.com")
        || host == "googlemail.com"
        || host.ends_with(".googlemail.com")
    {
        return true;
    }
    let username = imap.username.trim().to_ascii_lowercase();
    username.ends_with("@gmail.com") || username.ends_with("@googlemail.com")
}

fn rules_for(
    storage: &dyn Storage,
    cache: &mut BTreeMap<AccountId, Mirror>,
    account: AccountId,
) -> Result<Mirror, Error> {
    if let Some(&rules) = cache.get(&account) {
        return Ok(rules);
    }
    let rules = Mirror::of(storage, account)?;
    cache.insert(account, rules);
    Ok(rules)
}

/// Applies `remove` and then `add` to `keywords`, matching names regardless
/// of case.
fn apply_keywords(keywords: &mut Vec<String>, add: &[String], remove: &[String]) {
    if !remove.is_empty() {
        keywords.retain(|held| !remove.iter().any(|name| held.eq_ignore_ascii_case(name)));
    }
    for name in add {
        if !keywords.iter().any(|held| held.eq_ignore_ascii_case(name)) {
            keywords.push(name.clone());
        }
    }
}

/// The keywords present before a change that the change removed.
fn removed_from(before: &[String], after: &[String]) -> Vec<String> {
    before
        .iter()
        .filter(|keyword| !after.iter().any(|kept| kept.eq_ignore_ascii_case(keyword)))
        .cloned()
        .collect()
}

/// Whether the account may change keywords in `mailbox`. Unknown rights mean
/// the server decides; known read-only rights leave the value local only.
fn can_change_keywords(storage: &dyn Storage, mailbox: MailboxId) -> Result<bool, Error> {
    Ok(storage
        .mailbox(mailbox)?
        .and_then(|stored| stored.mailbox.rights)
        .is_none_or(|rights| rights.write))
}

impl Engine {
    pub(super) fn tags(&self) -> Result<Vec<Tag>, Error> {
        Ok(self.shared.lock()?.tags()?)
    }

    pub(super) fn add_tag(&self, name: &str, color: KeywordHue) -> Result<(), Error> {
        let name = checked_name(name)?;
        let mut storage = self.shared.lock()?;
        storage
            .insert_tag(name, color)
            .map_err(|error| match error {
                StorageError::Duplicate => Error::TagExists(name.to_owned()),
                other => other.into(),
            })?;
        announce(&storage)
    }

    pub(super) fn update_tag(&self, id: TagId, name: &str, color: KeywordHue) -> Result<(), Error> {
        let name = checked_name(name)?;
        let mut changed_accounts = BTreeSet::new();
        {
            let mut storage = self.shared.lock()?;
            let old = storage
                .tags()?
                .into_iter()
                .find(|tag| tag.id == id)
                .ok_or(Error::TagNotFound(id))?;
            if storage
                .update_tag(id, name, color)
                .map_err(|error| match error {
                    StorageError::Duplicate => Error::TagExists(name.to_owned()),
                    other => other.into(),
                })?
                .is_none()
            {
                return Err(Error::TagNotFound(id));
            }
            if old.name != name {
                let mut affected: BTreeMap<MessageId, MessageSummary> = BTreeMap::new();
                for summary in storage.tagged_messages(id)? {
                    affected.insert(summary.id, summary);
                }
                for summary in storage.keyword_messages(&old.name)? {
                    affected.entry(summary.id).or_insert(summary);
                }
                // Membership that existed only as the server's old keyword
                // becomes a local tag before that keyword is removed, so a
                // new name the server cannot hold does not lose it.
                let local_changes: Vec<(MessageId, Vec<TagId>)> = affected
                    .values()
                    .filter(|summary| !summary.tags.contains(&id))
                    .map(|summary| {
                        let mut tags = summary.tags.clone();
                        tags.push(id);
                        tags.sort_unstable();
                        tags.dedup();
                        (summary.id, tags)
                    })
                    .collect();
                if !local_changes.is_empty() {
                    storage.set_message_tags(&local_changes)?;
                }
                let mut keyword_changes = Vec::new();
                let mut removals = Vec::new();
                let mut rules_cache = BTreeMap::new();
                for summary in affected.values() {
                    if !can_change_keywords(&*storage, summary.mailbox)? {
                        continue;
                    }
                    let rules = rules_for(&*storage, &mut rules_cache, summary.account)?;
                    let mut keywords = summary.keywords.clone();
                    let before = keywords.clone();
                    let remove: Vec<String> = rules
                        .allows(&old.name)
                        .then(|| old.name.clone())
                        .into_iter()
                        .collect();
                    let add: Vec<String> = rules
                        .allows(name)
                        .then(|| name.to_owned())
                        .into_iter()
                        .collect();
                    apply_keywords(&mut keywords, &add, &remove);
                    if keywords != before {
                        let gone = removed_from(&before, &keywords);
                        if !gone.is_empty() {
                            removals.push((summary.id, gone));
                        }
                        keyword_changes.push((summary.id, keywords));
                        changed_accounts.insert(summary.account);
                    }
                }
                if !keyword_changes.is_empty() {
                    storage.set_keywords(&keyword_changes, true)?;
                }
                if !removals.is_empty() {
                    storage.record_keyword_removals(&removals)?;
                }
            }
            announce(&storage)?;
            for account in changed_accounts {
                self.shared.push_flags(account);
            }
        }
        Ok(())
    }

    pub(super) fn remove_tag(&self, id: TagId) -> Result<(), Error> {
        let mut changed_accounts = BTreeSet::new();
        {
            let mut storage = self.shared.lock()?;
            let old = storage
                .tags()?
                .into_iter()
                .find(|tag| tag.id == id)
                .ok_or(Error::TagNotFound(id))?;
            let mut affected: BTreeMap<MessageId, MessageSummary> = BTreeMap::new();
            for summary in storage.tagged_messages(id)? {
                affected.insert(summary.id, summary);
            }
            for summary in storage.keyword_messages(&old.name)? {
                affected.entry(summary.id).or_insert(summary);
            }
            let Some(removed) = storage.delete_tag(id)? else {
                return Err(Error::TagNotFound(id));
            };
            let mut keyword_changes = Vec::new();
            let mut removals = Vec::new();
            let mut rules_cache = BTreeMap::new();
            for summary in affected.values() {
                if !can_change_keywords(&*storage, summary.mailbox)? {
                    continue;
                }
                let rules = rules_for(&*storage, &mut rules_cache, summary.account)?;
                if !rules.allows(&removed.name) {
                    continue;
                }
                let mut keywords = summary.keywords.clone();
                let before = keywords.clone();
                apply_keywords(&mut keywords, &[], std::slice::from_ref(&removed.name));
                if keywords != before {
                    let gone = removed_from(&before, &keywords);
                    if !gone.is_empty() {
                        removals.push((summary.id, gone));
                    }
                    keyword_changes.push((summary.id, keywords));
                    changed_accounts.insert(summary.account);
                }
            }
            if !keyword_changes.is_empty() {
                storage.set_keywords(&keyword_changes, true)?;
            }
            if !removals.is_empty() {
                storage.record_keyword_removals(&removals)?;
            }
            let mut ids: Vec<MessageId> = affected.keys().copied().collect();
            ids.sort_unstable();
            let changed = storage.summaries(&ids)?;
            let tags = storage.tags()?;
            storage.publish(Event::TagsChanged(tags));
            if !changed.is_empty() {
                storage.publish(Event::MessagesUpserted(changed));
            }
            for account in changed_accounts {
                self.shared.push_flags(account);
            }
        }
        Ok(())
    }

    pub(super) fn set_tags(
        &self,
        messages: Vec<MessageId>,
        add: Vec<TagId>,
        remove: Vec<TagId>,
    ) -> Result<(), Error> {
        let mut changed_accounts = BTreeSet::new();
        {
            let mut storage = self.shared.lock()?;
            let tags = storage.tags()?;
            let mut add_tags = Vec::with_capacity(add.len());
            for &id in &add {
                add_tags.push(
                    tags.iter()
                        .find(|tag| tag.id == id)
                        .cloned()
                        .ok_or(Error::TagNotFound(id))?,
                );
            }
            let mut remove_tags = Vec::with_capacity(remove.len());
            for &id in &remove {
                remove_tags.push(
                    tags.iter()
                        .find(|tag| tag.id == id)
                        .cloned()
                        .ok_or(Error::TagNotFound(id))?,
                );
            }
            let add_effective: Vec<&Tag> = add_tags
                .iter()
                .filter(|tag| !remove.contains(&tag.id))
                .collect();
            let mut targets = BTreeSet::new();
            for message in messages {
                let copies = storage.message_copies(message)?;
                if copies.is_empty() {
                    return Err(Error::MessageNotFound(message));
                }
                for copy in copies {
                    targets.insert(copy.id);
                }
            }
            if targets.is_empty() {
                return Ok(());
            }
            let target_ids: Vec<MessageId> = targets.into_iter().collect();
            let placed = place(&*storage, target_ids.clone())?;
            let before_by_id: BTreeMap<MessageId, MessageSummary> = storage
                .summaries(&target_ids)?
                .into_iter()
                .map(|summary| (summary.id, summary))
                .collect();
            let mut tag_changes = Vec::with_capacity(placed.len());
            let mut changed_ids: BTreeSet<MessageId> = BTreeSet::new();
            for message in &placed {
                let Some(before) = before_by_id.get(&message.id) else {
                    continue;
                };
                let mut next = before.tags.clone();
                next.retain(|held| !remove.contains(held));
                for tag in &add_effective {
                    if !next.contains(&tag.id) {
                        next.push(tag.id);
                    }
                }
                next.sort_unstable();
                next.dedup();
                if next != before.tags {
                    changed_ids.insert(message.id);
                }
                tag_changes.push((message.id, next));
            }
            storage.set_message_tags(&tag_changes)?;

            let mut keyword_changes = Vec::new();
            let mut removals = Vec::new();
            let mut rules_cache = BTreeMap::new();
            for message in &placed {
                if !before_by_id.contains_key(&message.id) {
                    continue;
                }
                if !can_change_keywords(&*storage, message.location.mailbox)? {
                    continue;
                }
                let rules = rules_for(&*storage, &mut rules_cache, message.location.account)?;
                let add_names: Vec<String> = add_effective
                    .iter()
                    .filter(|tag| rules.allows(&tag.name))
                    .map(|tag| tag.name.clone())
                    .collect();
                let remove_names: Vec<String> = remove_tags
                    .iter()
                    .filter(|tag| rules.allows(&tag.name))
                    .map(|tag| tag.name.clone())
                    .collect();
                let before_keywords = message.location.keywords.clone();
                let mut keywords = before_keywords.clone();
                apply_keywords(&mut keywords, &add_names, &remove_names);
                if keywords != before_keywords {
                    let gone = removed_from(&before_keywords, &keywords);
                    if !gone.is_empty() {
                        removals.push((message.id, gone));
                    }
                    keyword_changes.push((message.id, keywords));
                    changed_ids.insert(message.id);
                    changed_accounts.insert(message.location.account);
                }
            }
            if !keyword_changes.is_empty() {
                storage.set_keywords(&keyword_changes, true)?;
            }
            if !removals.is_empty() {
                storage.record_keyword_removals(&removals)?;
            }
            if !changed_ids.is_empty() {
                let changed: Vec<MessageSummary> = storage
                    .summaries(&target_ids)?
                    .into_iter()
                    .filter(|summary| changed_ids.contains(&summary.id))
                    .collect();
                storage.publish(Event::MessagesUpserted(changed));
            }
            for account in changed_accounts {
                self.shared.push_flags(account);
            }
        }
        Ok(())
    }
}

/// `name` trimmed, when it can name a tag.
fn checked_name(name: &str) -> Result<&str, Error> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::InvalidTag("a tag needs a name".to_owned()));
    }
    if name.chars().count() > MAX_TAG_NAME_CHARS {
        return Err(Error::InvalidTag(format!(
            "the name of a tag is longer than {MAX_TAG_NAME_CHARS} characters"
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(Error::InvalidTag(
            "the name of a tag contains control characters".to_owned(),
        ));
    }
    Ok(name)
}

/// Tells the subscribers the tags as they are now.
fn announce(storage: &crate::shared::Locked<'_>) -> Result<(), Error> {
    let tags = storage.tags()?;
    storage.publish(Event::TagsChanged(tags));
    Ok(())
}

#[cfg(test)]
mod tests;
