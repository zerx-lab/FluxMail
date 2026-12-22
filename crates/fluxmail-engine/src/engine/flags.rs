//! Changing the flags and keywords of messages.

use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::sync::Arc;

use fluxmail_proto::{
    AccountId, Event, FlagChange, KEYWORD_MDN_SENT, MailboxId, MessageFlags, MessageId,
    MessageScope, MessageSummary, ServerSettings,
};

use super::Engine;
use super::place::{
    Needs, Placed, account_settings, announce_mailboxes, ensure_rights, place, upsert,
};
use crate::driver::{self, Placement};
use crate::ops::{self, Op};
use crate::shared::{Locked, Shared};
use crate::{Error, Storage, Uid};

/// The longest keyword a server takes (IMAP's longest atom in practice).
const MAX_KEYWORD_CHARS: usize = 255;

/// Whether `keyword` is a protocol atom: ASCII without controls, blanks,
/// `( ) { ] % * " \`, which also keeps it from naming a system flag.
pub(super) fn is_keyword(keyword: &str) -> bool {
    !keyword.is_empty()
        && keyword.len() <= MAX_KEYWORD_CHARS
        && keyword.chars().all(|ch| {
            ch.is_ascii_graphic() && !matches!(ch, '(' | ')' | '{' | ']' | '%' | '*' | '"' | '\\')
        })
}

#[derive(Clone, Copy)]
pub(super) enum KeywordRules {
    Imap,
    Graph,
    Other,
}

impl KeywordRules {
    pub(super) fn of(storage: &dyn Storage, account: AccountId) -> Result<Self, Error> {
        let account = storage
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?;
        Ok(match account.settings {
            Some(ServerSettings::Imap(_)) => Self::Imap,
            Some(ServerSettings::Graph(_)) => Self::Graph,
            _ => Self::Other,
        })
    }

    fn validate(self, change: &FlagChange) -> Result<(), Error> {
        for keyword in change.add_keywords.iter().chain(&change.remove_keywords) {
            let valid = match self {
                Self::Graph => !keyword.is_empty(),
                _ => is_keyword(keyword),
            };
            if !valid {
                return Err(Error::InvalidKeyword(keyword.clone()));
            }
        }
        Ok(())
    }

    pub(super) fn apply(self, change: &FlagChange, keywords: &[String]) -> Vec<String> {
        match self {
            Self::Imap => change.apply_keywords_with(keywords, str::eq_ignore_ascii_case),
            Self::Graph => change.apply_keywords_with(keywords, |left, right| left == right),
            Self::Other => change.apply_keywords(keywords),
        }
    }
}

impl Engine {
    /// Applies `change` to the messages, marks them to reach the server and
    /// pushes them at once. One message marked read is the person opening
    /// it: when it was unread and its account sends read receipts without
    /// asking, the receipt goes out too.
    pub(super) fn set_flags(
        &self,
        messages: Vec<MessageId>,
        change: &FlagChange,
    ) -> Result<(), Error> {
        let opened = {
            let mut storage = self.shared.lock()?;
            let opened = match messages.as_slice() {
                [message] if change.seen == Some(true) => storage
                    .message_location(*message)?
                    .is_some_and(|location| !location.flags.seen)
                    .then_some(*message),
                _ => None,
            };
            // Find every message before changing any: one unknown id
            // refuses the whole command.
            let placed = place(&*storage, messages)?;
            change_flags(&self.shared, &mut storage, placed, change)?;
            opened
        };
        if let Some(message) = opened {
            self.answer_opened(message);
        }
        Ok(())
    }

    /// Marks every message of `scope` read: a folder, and each folder of a
    /// role holding unread mail, as [`mark_mailbox_read`](Self::mark_mailbox_read)
    /// does; a view across folders by its unread messages stored here.
    pub(super) fn mark_all_read(&self, scope: MessageScope) -> Result<(), Error> {
        let folders: Vec<MailboxId> = match scope {
            MessageScope::Mailbox(id) => return self.mark_mailbox_read(id),
            MessageScope::Role(role) => self
                .shared
                .lock()?
                .mailboxes(None)?
                .into_iter()
                .map(|stored| stored.mailbox)
                .filter(|mailbox| {
                    mailbox.role == role
                        && mailbox.selectable
                        && mailbox.unread > 0
                        && mailbox.rights.is_none_or(|rights| rights.write)
                })
                .map(|mailbox| mailbox.id)
                .collect(),
            MessageScope::Gmail { .. } | MessageScope::View(_) => {
                return self.mark_stored_read(scope);
            }
        };
        // One folder at a time: each takes the storage lock on its own.
        for id in folders {
            self.mark_mailbox_read(id)?;
        }
        Ok(())
    }

    /// Marks the unread messages of a view stored here read, as a flag change
    /// does, passing over those of folders the account may only read.
    fn mark_stored_read(&self, scope: MessageScope) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let unread = storage.unread_messages(scope)?;
        let mut placed = place(&*storage, unread)?;
        let mut writable: BTreeMap<MailboxId, bool> = BTreeMap::new();
        for message in &placed {
            if let Entry::Vacant(entry) = writable.entry(message.location.mailbox) {
                let allowed = storage
                    .mailbox(message.location.mailbox)?
                    .and_then(|stored| stored.mailbox.rights)
                    .is_none_or(|rights| rights.write);
                entry.insert(allowed);
            }
        }
        placed.retain(|message| {
            writable
                .get(&message.location.mailbox)
                .copied()
                .unwrap_or(false)
        });
        let read = FlagChange {
            seen: Some(true),
            ..FlagChange::default()
        };
        change_flags(&self.shared, &mut storage, placed, &read)
    }

    /// Marks every message of the folder read: all at once here, and on the
    /// server by one queued operation that also reaches the messages this
    /// device never downloaded.
    pub(super) fn mark_mailbox_read(&self, id: MailboxId) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let stored = storage.mailbox(id)?.ok_or(Error::MailboxNotFound(id))?;
        let account = stored.mailbox.account;
        if !stored.mailbox.selectable {
            return Err(Error::MailboxUnusable(id));
        }
        ensure_rights(&*storage, [id], Needs::Write)?;
        let settings = account_settings(&*storage, account)?;
        let remote = driver::placement(&settings) != Placement::Local;
        let queued = remote && !ops::is_placeholder(&stored.remote);
        if queued {
            let op = if driver::parent_by_id(&settings) {
                // The messages unread here, which the server may date after
                // this moment (its clock runs ahead) and still must be read.
                let known = storage
                    .refs_in(id, 1..=Uid::MAX)?
                    .into_iter()
                    .filter(|message| !message.flags.seen)
                    .filter_map(|message| message.remote_id)
                    .collect();
                Some(Op::StoreMarkRead { mailbox: id, known })
            } else {
                // What the server holds now. Mail that arrives later stays
                // unread.
                ops::numbered(&*storage, &stored)?.map(|(uid_validity, up_to)| Op::MarkRead {
                    mailbox: id,
                    up_to,
                    uid_validity: Some(uid_validity),
                })
            };
            if let Some(op) = op {
                op.enqueue(&mut storage, account, self.shared.clock.now())?;
            }
        }
        let mut changed = Vec::new();
        if remote {
            // Messages on their way to the folder get uids the operation
            // does not cover: each takes its own flag along.
            let arriving = ops::arriving(&*storage, account, id)?;
            let unread: Vec<(MessageId, MessageFlags)> = storage
                .summaries(&arriving)?
                .into_iter()
                .filter(|message| message.mailbox == id && !message.flags.seen)
                .map(|message| {
                    let read = MessageFlags {
                        seen: true,
                        ..message.flags
                    };
                    (message.id, read)
                })
                .collect();
            if !unread.is_empty() {
                changed = storage.set_flags(&unread, true)?;
            }
        }
        changed.extend(storage.mark_mailbox_read(id)?);
        if !changed.is_empty() {
            storage.publish(Event::MessagesUpserted(changed));
        }
        storage.set_mailbox_counts(id, stored.mailbox.total, 0)?;
        announce_mailboxes(&mut storage, account)?;
        if queued {
            self.shared.push_flags(account);
        }
        Ok(())
    }
}

/// Applies `change` to `placed`, which `storage` was asked for.
pub(super) fn change_flags(
    shared: &Arc<Shared>,
    storage: &mut Locked<'_>,
    placed: Vec<Placed>,
    change: &FlagChange,
) -> Result<(), Error> {
    ensure_rights(
        &**storage,
        placed.iter().map(|message| message.location.mailbox),
        Needs::Write,
    )?;
    // The keyword settles the receipt here even where the server does not
    // keep it.
    let settles_receipt = change
        .add_keywords
        .iter()
        .any(|keyword| keyword.eq_ignore_ascii_case(KEYWORD_MDN_SENT));
    let mut settled = Vec::new();
    let mut by_mailbox: BTreeMap<MailboxId, Located> = BTreeMap::new();
    for message in placed {
        if settles_receipt {
            settled.push(message.id);
        }
        by_mailbox
            .entry(message.location.mailbox)
            .or_insert_with(|| Located {
                account: message.location.account,
                messages: Vec::new(),
            })
            .messages
            .push((
                message.id,
                message.location.flags,
                message.location.keywords,
            ));
    }
    let mut applied = Applied::default();
    let outcome = apply_flags(&mut **storage, by_mailbox, change, &mut applied).and_then(|()| {
        for id in settled {
            storage.set_receipt_answered(id, true)?;
        }
        Ok(())
    });
    // Announce what was applied even when a storage call failed midway.
    if !applied.messages.is_empty() {
        storage.publish(Event::MessagesUpserted(applied.messages));
    }
    let announced = applied
        .recounted
        .iter()
        .try_for_each(|&account| announce_mailboxes(storage, account));
    // The server learns of the new flags at once, without a sync. Still
    // under the storage lock: a removal between releasing it and the
    // push would start a worker for a removed account.
    for account in applied.changed {
        shared.push_flags(account);
    }
    outcome.and(announced)
}

/// What a flag change did so far.
#[derive(Default)]
struct Applied {
    /// The messages that changed, as stored now.
    messages: Vec<MessageSummary>,
    /// The accounts with such messages: their servers need telling.
    changed: BTreeSet<AccountId>,
    /// The accounts whose unread counts moved.
    recounted: BTreeSet<AccountId>,
}

/// The messages of one mailbox a flag change names, with their flags and
/// keywords as stored.
struct Located {
    account: AccountId,
    messages: Vec<(MessageId, MessageFlags, Vec<String>)>,
}

/// How many messages of a mailbox a flag change reads and unreads.
struct Reads {
    mailbox: MailboxId,
    account: AccountId,
    read: u32,
    unread: u32,
}

/// Sets the flags and keywords of the messages (`by_mailbox` lists them with
/// their account) in one go, marks them to reach the server and moves the
/// unread counts of their mailboxes by the reads and unreads among them.
fn apply_flags(
    storage: &mut dyn Storage,
    by_mailbox: BTreeMap<MailboxId, Located>,
    change: &FlagChange,
    applied: &mut Applied,
) -> Result<(), Error> {
    let mut flags = Vec::new();
    let mut keywords = Vec::new();
    let mut reads = Vec::new();
    let edits_keywords = !change.add_keywords.is_empty() || !change.remove_keywords.is_empty();
    let mut keyword_rules = BTreeMap::new();
    for (mailbox, located) in by_mailbox {
        let rules = if edits_keywords {
            let rules = match keyword_rules.entry(located.account) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => {
                    let rules = KeywordRules::of(storage, located.account)?;
                    rules.validate(change)?;
                    *entry.insert(rules)
                }
            };
            Some(rules)
        } else {
            None
        };
        let first = (flags.len(), keywords.len());
        let (mut read, mut unread) = (0_u32, 0_u32);
        for (id, flags_before, keywords_before) in located.messages {
            let flags_after = change.apply(flags_before);
            if flags_after != flags_before {
                match (flags_before.seen, flags_after.seen) {
                    (false, true) => read += 1,
                    (true, false) => unread += 1,
                    _ => {}
                }
                flags.push((id, flags_after));
            }
            if let Some(rules) = rules {
                let keywords_after = rules.apply(change, &keywords_before);
                if keywords_after != keywords_before {
                    keywords.push((id, keywords_after));
                }
            }
        }
        if (flags.len(), keywords.len()) != first {
            reads.push(Reads {
                mailbox,
                account: located.account,
                read,
                unread,
            });
        }
    }
    if reads.is_empty() {
        return Ok(());
    }
    if !flags.is_empty() {
        applied.messages = storage.set_flags(&flags, true)?;
    }
    if !keywords.is_empty() {
        for summary in storage.set_keywords(&keywords, true)? {
            upsert(&mut applied.messages, summary);
        }
    }
    for moved in reads {
        applied.changed.insert(moved.account);
        let Some(stored) = storage.mailbox(moved.mailbox)? else {
            continue;
        };
        let (total, was) = (stored.mailbox.total, stored.mailbox.unread);
        let now = was
            .saturating_add(moved.unread)
            .saturating_sub(moved.read)
            .min(total);
        if now != was && storage.set_mailbox_counts(moved.mailbox, total, now)? {
            applied.recounted.insert(moved.account);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{FlagChange, KeywordRules, is_keyword};

    #[test]
    fn keywords_are_atoms_that_are_no_system_flags() {
        assert!(is_keyword("$Junk"));
        assert!(is_keyword("work/2026"));
        assert!(is_keyword("[x"));
        for bad in [
            "",
            "\\Seen",
            "two words",
            "a(b",
            "a{b",
            "a]b",
            "50%",
            "a*",
            "q\"",
            "é",
        ] {
            assert!(!is_keyword(bad), "{bad:?} must not be a keyword");
        }
        assert!(!is_keyword(&"k".repeat(256)));
    }

    #[test]
    fn graph_categories_keep_opaque_names() {
        let edit = FlagChange {
            add_keywords: vec!["Work review".to_owned()],
            remove_keywords: vec!["$junk".to_owned()],
            ..FlagChange::default()
        };
        assert!(KeywordRules::Graph.validate(&edit).is_ok());
        assert!(KeywordRules::Imap.validate(&edit).is_err());
        assert_eq!(
            KeywordRules::Graph
                .apply(&edit, &["$Junk", "$junk", "Work Review"].map(str::to_owned),),
            ["$Junk", "Work Review", "Work review"]
        );
    }
}
