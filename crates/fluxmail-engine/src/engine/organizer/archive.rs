//! Opt-in migration of local follow-ups and expenses. No server traffic and
//! no message bodies. IDs assigned by a local database never enter the file.

use std::collections::{HashMap, HashSet};

use fluxmail_proto::{
    AccountId, Bytes, EmailAddress, Event, MailboxId, MailboxRole, MessageId, MessageRecord,
    RECORD_ARCHIVE_LIMIT, RecordAddition, RecordArchive, RecordImport, ServerSettings,
};
use serde::{Deserialize, Serialize};

use super::{Engine, validate};
use crate::{Error, RecordSource, Storage};

const FORMAT: u32 = 1;
const MAX_RECORDS: u32 = 10_000;
const MAX_CANDIDATES: u32 = 50_000;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    fluxmail_records: u32,
    address: EmailAddress,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    jmap_mailbox: Option<String>,
    entries: Vec<Entry>,
}

// The same login can open multiple JMAP mailboxes. Store only the
// explicitly selected mailbox ID, never the session URL or username.
fn mailbox(account: &fluxmail_proto::Account) -> Option<&str> {
    match &account.settings {
        Some(ServerSettings::Jmap(settings)) => settings.account_id.as_deref(),
        _ => None,
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    key: Key,
    folder: Vec<String>,
    /// Another source folder contained an indistinguishable message.
    /// Older readers deny unknown fields, so they refuse this entry
    /// instead of following it to a different surviving message.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    require_folder: bool,
    record: MessageRecord,
}

#[derive(Hash, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Key {
    rfc_id: String,
    sender: String,
    date: i64,
}

impl Key {
    fn of(row: &RecordSource) -> Option<Self> {
        let key = Self {
            rfc_id: row.rfc_id.clone()?,
            sender: row.sender.clone(),
            date: row.date,
        };
        (!row.draft && key.valid()).then_some(key)
    }

    fn valid(&self) -> bool {
        [&self.rfc_id, &self.sender].iter().all(|value| {
            !value.trim().is_empty() && value.len() <= 1024 && !value.chars().any(char::is_control)
        })
    }
}

fn invalid() -> Error {
    Error::InvalidRecord("invalid or oversized FluxMail record archive".to_owned())
}

fn count(size: usize) -> Result<u32, Error> {
    u32::try_from(size).map_err(|_| invalid())
}

fn folders(
    storage: &dyn Storage,
    account: AccountId,
) -> Result<HashMap<MailboxId, Vec<String>>, Error> {
    Ok(storage
        .mailboxes(Some(account))?
        .into_iter()
        .map(|row| row.mailbox)
        .filter(|folder| {
            !matches!(
                folder.role,
                MailboxRole::Trash | MailboxRole::Junk | MailboxRole::Drafts
            )
        })
        .map(|folder| (folder.id, folder.path))
        .collect())
}

impl Archive {
    fn parse(data: &Bytes) -> Result<Self, Error> {
        if count(data.0.len())? > RECORD_ARCHIVE_LIMIT {
            return Err(invalid());
        }
        let file: Self = serde_json::from_slice(&data.0).map_err(|_| invalid())?;
        if file.fluxmail_records != FORMAT || count(file.entries.len())? > MAX_RECORDS {
            return Err(invalid());
        }
        for entry in &file.entries {
            if !entry.key.valid()
                || entry.folder.is_empty()
                || entry.record == MessageRecord::default()
            {
                return Err(invalid());
            }
            validate(&entry.record)?;
        }
        Ok(file)
    }
}

impl Engine {
    pub(in crate::engine) fn record_archive(
        &self,
        account: AccountId,
    ) -> Result<RecordArchive, Error> {
        let (jmap_mailbox, address, folders, sources, candidates) = {
            let storage = self.shared.lock()?;
            let who = storage
                .account(account)?
                .ok_or(Error::AccountNotFound(account))?;
            let folders = folders(&*storage, account)?;
            let sources = storage.record_sources(account, None, MAX_RECORDS + 1)?;
            if count(sources.len())? > MAX_RECORDS {
                return Err(invalid());
            }
            // The sparse record list alone cannot tell whether a different
            // message without records has the same identifying headers.
            // Resolve those headers under the same storage guard.
            let ids: Vec<_> = sources
                .iter()
                .filter(|source| folders.contains_key(&source.mailbox))
                .filter_map(Key::of)
                .map(|key| key.rfc_id)
                .collect();
            let candidates = candidate_sources(&*storage, account, &ids)?;
            (
                mailbox(&who).map(str::to_owned),
                who.address,
                folders,
                sources,
                candidates,
            )
        };
        let total = count(sources.len())?;
        let copies = by_key(&candidates, &folders);
        let mut entries = Vec::new();
        for source in sources {
            let (Some(key), Some(folder)) = (Key::of(&source), folders.get(&source.mailbox)) else {
                continue;
            };
            let Some(group) = copies.get(&key) else {
                continue;
            };
            if group
                .resolve(folder, false)
                .is_none_or(|row| row.message != source.message)
            {
                continue;
            }
            validate(&source.record)?;
            entries.push(Entry {
                key,
                folder: folder.clone(),
                require_folder: group.distinct_objects,
                record: source.record,
            });
        }
        let written = count(entries.len())?;
        let data = serde_json::to_vec(&Archive {
            fluxmail_records: FORMAT,
            address,
            jmap_mailbox,
            entries,
        })
        .map_err(|_| invalid())?;
        if count(data.len())? > RECORD_ARCHIVE_LIMIT {
            return Err(invalid());
        }
        Ok(RecordArchive {
            data: Bytes(data),
            written,
            skipped: total - written,
        })
    }

    pub(in crate::engine) fn record_import_preview(
        &self,
        data: Bytes,
    ) -> Result<RecordImport, Error> {
        let file = Archive::parse(&data)?;
        let storage = self.shared.lock()?;
        Ok(plan(&*storage, file, self.shared.clock.now())?.preview)
    }

    pub(in crate::engine) fn import_records(
        &self,
        data: Bytes,
        expected: RecordImport,
    ) -> Result<(), Error> {
        let file = Archive::parse(&data)?;
        let mut storage = self.shared.lock()?;
        let plan = plan(&*storage, file, self.shared.clock.now())?;
        if plan.preview != expected {
            return Err(Error::RecordChanged);
        }
        if plan.changes.is_empty() {
            return Ok(());
        }
        let account = expected.account.ok_or(Error::RecordChanged)?;
        storage.add_message_records(&plan.changes)?;
        storage.publish(Event::MessageRecordsImported { account });
        drop(storage);
        if expected.additions.iter().any(|addition| addition.reminder) {
            self.shared.wake_snooze_timer();
        }
        Ok(())
    }
}

fn duplicates(entries: &[Entry]) -> HashSet<usize> {
    let mut seen = HashMap::new();
    let mut duplicates = HashSet::new();
    for (index, entry) in entries.iter().enumerate() {
        if let Some(previous) = seen.insert((&entry.key, &entry.folder), index) {
            duplicates.insert(previous);
            duplicates.insert(index);
        }
    }
    duplicates
}

struct Plan {
    preview: RecordImport,
    changes: Vec<(MessageId, MessageRecord)>,
}

#[derive(Default)]
struct Copies<'a> {
    // More than one message in the same folder is never a safe match.
    folders: HashMap<&'a [String], Option<&'a RecordSource>>,
    // A prior import may have matched All Mail before Inbox was synced.
    recorded: Vec<&'a RecordSource>,
    first: Option<&'a RecordSource>,
    distinct_objects: bool,
}

fn same_object(a: &RecordSource, b: &RecordSource) -> bool {
    match (&a.remote_id, &b.remote_id) {
        (Some(left), Some(right)) => !left.is_empty() && left == right,
        (None, None) => a
            .email_id
            .as_ref()
            .is_some_and(|id| !id.is_empty() && b.email_id.as_ref() == Some(id)),
        _ => false,
    }
}

impl<'a> Copies<'a> {
    fn add(&mut self, path: &'a [String], row: &'a RecordSource) {
        if let Some(first) = self.first {
            self.distinct_objects |= !same_object(first, row);
        } else {
            self.first = Some(row);
        }
        if row.record.task.is_some() || row.record.expense.is_some() {
            self.recorded.push(row);
        }
        self.folders
            .entry(path)
            .and_modify(|entry| *entry = None)
            .or_insert(Some(row));
    }

    fn resolve(&self, folder: &[String], allow_move: bool) -> Option<&'a RecordSource> {
        if allow_move && self.folders.len() == 1 {
            return self.folders.values().next().copied().flatten();
        }
        self.folders.get(folder).copied().flatten()
    }

    /// Keep each existing field, including edits after the first import.
    /// Archives with separate entries per folder keep those independent.
    fn occupied(&self, found: &RecordSource, single_entry: bool) -> (bool, bool) {
        let mut task = found.record.task.is_some();
        let mut expense = found.record.expense.is_some();
        if single_entry {
            for row in &self.recorded {
                if same_object(found, row) {
                    task |= row.record.task.is_some();
                    expense |= row.record.expense.is_some();
                }
            }
        }
        (task, expense)
    }
}

fn candidate_sources(
    storage: &dyn Storage,
    account: AccountId,
    ids: &[String],
) -> Result<Vec<RecordSource>, Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let candidates = storage.record_sources(account, Some(ids), MAX_CANDIDATES + 1)?;
    if count(candidates.len())? > MAX_CANDIDATES {
        return Err(invalid());
    }
    Ok(candidates)
}

fn by_key<'a>(
    candidates: &'a [RecordSource],
    folders: &'a HashMap<MailboxId, Vec<String>>,
) -> HashMap<Key, Copies<'a>> {
    let mut copies = HashMap::<Key, Copies>::new();
    for source in candidates {
        if let (Some(key), Some(folder)) = (Key::of(source), folders.get(&source.mailbox)) {
            copies.entry(key).or_default().add(folder, source);
        }
    }
    copies
}

fn plan(storage: &dyn Storage, file: Archive, now: i64) -> Result<Plan, Error> {
    let mut matching = storage
        .accounts()?
        .into_iter()
        .filter(|a| a.address == file.address && mailbox(a) == file.jmap_mailbox.as_deref());
    let account = matching
        .next()
        .filter(|_| matching.next().is_none())
        .map(|a| a.id);
    let mut preview = RecordImport {
        address: file.address,
        account,
        additions: Vec::new(),
        kept: 0,
        unmatched: count(file.entries.len())?,
        expired_reminders: 0,
    };
    let mut changes = Vec::new();
    let Some(account) = account else {
        return Ok(Plan { preview, changes });
    };
    let folders = folders(storage, account)?;
    let ids: Vec<_> = file.entries.iter().map(|e| e.key.rfc_id.clone()).collect();
    let candidates = candidate_sources(storage, account, &ids)?;
    let copies = by_key(&candidates, &folders);
    let duplicates = duplicates(&file.entries);
    let mut occurrences = HashMap::new();
    for entry in &file.entries {
        *occurrences.entry(&entry.key).or_insert(0usize) += 1;
    }
    for (index, entry) in file.entries.iter().enumerate() {
        if duplicates.contains(&index) {
            continue;
        }
        // Follow a move only if both the file and this device contain a
        // single unambiguous copy. Otherwise require the original folder.
        let single_entry = occurrences.get(&entry.key) == Some(&1);
        let Some(group) = copies.get(&entry.key) else {
            continue;
        };
        let Some(found) = group.resolve(&entry.folder, single_entry && !entry.require_folder)
        else {
            continue;
        };
        preview.unmatched -= 1;
        let (task, expense) = group.occupied(found, single_entry);
        let mut extra = entry.record.clone();
        if task && extra.task.take().is_some() {
            extra.other_tasks.clear();
            preview.kept += 1;
        }
        if expense && extra.expense.take().is_some() {
            extra.other_expenses.clear();
            preview.kept += 1;
        }
        if extra == MessageRecord::default() {
            continue;
        }
        if let Some(task) = &mut extra.task
            && task.remind_at.is_some_and(|at| at <= now)
        {
            task.remind_at = None;
            preview.expired_reminders += 1;
        }
        preview.additions.push(RecordAddition {
            index: count(index)?,
            message: found.message,
            task: extra.task.is_some(),
            expense: extra.expense.is_some(),
            reminder: extra
                .task
                .as_ref()
                .is_some_and(|task| task.remind_at.is_some()),
        });
        changes.push((found.message, extra));
    }
    Ok(Plan { preview, changes })
}

#[cfg(test)]
mod tests;
