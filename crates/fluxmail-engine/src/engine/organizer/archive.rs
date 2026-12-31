//! Opt-in migration of local follow-ups and expenses. No server traffic and
//! no message bodies. IDs assigned by a local database never enter the file.

use std::collections::{BTreeMap, HashMap, HashSet};

use fluxmail_proto::{
    AccountId, Bytes, EmailAddress, Event, MailboxId, MailboxRole, MessageRecord,
    RECORD_ARCHIVE_LIMIT, RecordAddition, RecordArchive, RecordImport, RecordState,
    RecordStateCounts, ReplyReminder, ServerSettings, TransferDelegate, TransferMailbox,
};
use serde::{Deserialize, Serialize};

use super::{Engine, validate};
use crate::{Error, RecordChange, RecordSource, Storage, engine::reminders};

const FORMAT: u32 = 1;
const MAX_RECORDS: u32 = 10_000;
const MAX_CANDIDATES: u32 = 50_000;
/// Compact UTF-8 JSON, including the account header, not the transport encoding.
const PART_LIMIT: usize = 240 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    fluxmail_records: u32,
    address: EmailAddress,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    jmap_mailbox: Option<String>,
    // Older clients reject unknown fields. Never let them silently attach
    // a shared inbox's private records to the signed-in person's own mail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    graph_mailbox: Option<EmailAddress>,
    entries: Vec<Entry>,
    // Local review information. Do not include a count or an identifier
    // from another mailbox in a file, copied part or imported plan.
    #[serde(skip)]
    parked: u32,
    #[serde(skip)]
    mailbox: Option<String>,
}

impl Engine {
    /// Different devices can have different defaults for the same login.
    /// Resolve one target for records, email imports and views. The internal
    /// key containing the session URL and username stays on this device.
    pub(in crate::engine) fn transfer_target(
        storage: &dyn Storage,
        account: &fluxmail_proto::Account,
    ) -> Result<TransferMailbox, Error> {
        let delegate = match &account.settings {
            Some(ServerSettings::Graph(settings)) => {
                settings.mailbox.clone().map(TransferDelegate::Graph)
            }
            Some(ServerSettings::Jmap(settings)) => {
                let selected = match &settings.account_id {
                    Some(named) => Some(named.clone()),
                    None => crate::driver::jmap::selected(storage, account.id, settings)?,
                };
                let id = selected
                    .filter(|id| !id.is_empty())
                    .ok_or(Error::RecordMailboxUnknown)?;
                Some(TransferDelegate::Jmap(id))
            }
            _ => None,
        };
        Ok(TransferMailbox {
            address: account.address.clone(),
            delegate,
        })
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
    /// Older readers reject unknown entry fields. Don't let a version that
    /// predates the labels silently discard them when restoring this task.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    task_labels: bool,
    /// Require a reader that preserves action items, including other copies.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    task_steps: bool,
    /// Refuse a downgrade that silently drops deadlines, activity or reviews.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    task_details: bool,
    /// Prevent readers predating independent invoices from silently
    /// discarding additional lines or the names of their originals.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    invoices: bool,
    record: MessageRecord,
    /// Old readers reject unknown entry fields rather than silently
    /// dropping actions. A notes-only archive keeps its original format.
    #[serde(default, skip_serializing_if = "RecordState::is_empty")]
    state: RecordState,
}

fn valid_state(state: &RecordState) -> bool {
    (state.required.is_empty() || state.reply_due.is_some())
        && reminders::valid_required(&state.required)
        && [state.snoozed_until, state.reply_due]
            .into_iter()
            .flatten()
            .all(|at| (-62_135_596_800..=253_402_300_799).contains(&at))
}

#[derive(Clone, Hash, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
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

struct Folder {
    path: Vec<String>,
    sent: bool,
}

fn folders(storage: &dyn Storage, account: AccountId) -> Result<HashMap<MailboxId, Folder>, Error> {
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
        .map(|folder| {
            (
                folder.id,
                Folder {
                    path: folder.path,
                    sent: folder.role == MailboxRole::Sent,
                },
            )
        })
        .collect())
}

impl Archive {
    fn target(&self) -> TransferMailbox {
        TransferMailbox {
            address: self.address.clone(),
            delegate: self
                .jmap_mailbox
                .clone()
                .map(TransferDelegate::Jmap)
                .or_else(|| self.graph_mailbox.clone().map(TransferDelegate::Graph)),
        }
    }

    fn parse(data: &Bytes) -> Result<Self, Error> {
        if count(data.0.len())? > RECORD_ARCHIVE_LIMIT {
            return Err(invalid());
        }
        let file: Self = serde_json::from_slice(&data.0).map_err(|_| invalid())?;
        if file.fluxmail_records != FORMAT
            || count(file.entries.len())? > MAX_RECORDS
            || (file.jmap_mailbox.is_some() && file.graph_mailbox.is_some())
        {
            return Err(invalid());
        }
        for entry in &file.entries {
            if !entry.key.valid()
                || entry.folder.is_empty()
                || (entry.record == MessageRecord::default() && entry.state.is_empty())
                || !valid_state(&entry.state)
            {
                return Err(invalid());
            }
            validate(&entry.record)?;
            if entry
                .record
                .expense
                .iter()
                .chain(&entry.record.other_expenses)
                .flat_map(|bundle| bundle.lines())
                .flat_map(|line| &line.originals)
                .any(|file| file.source.is_some())
            {
                return Err(invalid());
            }
        }
        Ok(file)
    }

    fn encode(&self, skipped: u32) -> Result<RecordArchive, Error> {
        let data = serde_json::to_vec(self).map_err(|_| invalid())?;
        if count(data.len())? > RECORD_ARCHIVE_LIMIT {
            return Err(invalid());
        }
        Ok(RecordArchive {
            data: Bytes(data),
            written: count(self.entries.len())?,
            skipped,
            parked: self.parked,
            mailbox: self.mailbox.clone(),
            delegate: self.target().delegate,
            states: RecordStateCounts::of(self.entries.iter().map(|entry| entry.state.clone())),
        })
    }

    fn parts(mut self, mut skipped: u32) -> Result<Vec<RecordArchive>, Error> {
        let whole = self.encode(skipped)?;
        if whole.data.len() <= PART_LIMIT {
            return Ok(vec![whole]);
        }
        drop(whole);

        // A key occurring in two folders must never look like a single
        // movable entry to plan(). The two copies need not be adjacent in
        // storage. Order by key for repeatable boundaries across requests.
        let mut groups = BTreeMap::new();
        for entry in std::mem::take(&mut self.entries) {
            groups
                .entry(entry.key.clone())
                .or_insert_with(Vec::new)
                .push(entry);
        }
        let mut parts = Vec::new();
        let mut remaining = RECORD_ARCHIVE_LIMIT;
        let mut emit = |file: &Archive| -> Result<(), Error> {
            let part = file.encode(std::mem::take(&mut skipped))?;
            if part.data.len() > PART_LIMIT {
                return Err(Error::InvalidRecord(
                    "a message and its folders exceed the 240 KiB record part limit".to_owned(),
                ));
            }
            // The account and mailbox header repeats in every document.
            remaining = remaining
                .checked_sub(count(part.data.len())?)
                .ok_or_else(invalid)?;
            parts.push(part);
            Ok(())
        };
        let header = serde_json::to_vec(&self).map_err(|_| invalid())?.len();
        let mut size = header;
        for group in groups.into_values() {
            // Measure each compact JSON array once, excluding its brackets.
            // This accounts for UTF-8 and escaping without re-encoding an
            // ever-growing part after each entry.
            let bytes = serde_json::to_vec(&group).map_err(|_| invalid())?.len() - 2;
            if !self.entries.is_empty() && size + 1 + bytes > PART_LIMIT {
                emit(&self)?;
                self.entries.clear();
                size = header;
            }
            size += usize::from(!self.entries.is_empty()) + bytes;
            self.entries.extend(group);
        }
        emit(&self)?;
        Ok(parts)
    }
}

impl Engine {
    pub(in crate::engine) fn transfer_mailbox(
        &self,
        account: AccountId,
    ) -> Result<TransferMailbox, Error> {
        let storage = self.shared.lock()?;
        let who = storage
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?;
        Self::transfer_target(&*storage, &who)
    }

    pub(in crate::engine) fn record_archive(
        &self,
        account: AccountId,
    ) -> Result<RecordArchive, Error> {
        let (file, skipped) = self.collect_records(account)?;
        file.encode(skipped)
    }

    pub(in crate::engine) fn record_archive_parts(
        &self,
        account: AccountId,
    ) -> Result<Vec<RecordArchive>, Error> {
        let (file, skipped) = self.collect_records(account)?;
        file.parts(skipped)
    }

    fn collect_records(&self, account: AccountId) -> Result<(Archive, u32), Error> {
        let (target, mailbox, parked, folders, sources, candidates) = {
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
                Self::transfer_target(&*storage, &who)?,
                Some(who.mailbox_fingerprint()),
                storage.parked_record_count(account)?,
                folders,
                sources,
                candidates,
            )
        };
        let total = count(sources.len())?;
        let copies = by_key(&candidates, &folders);
        let mut entries = Vec::new();
        for mut source in sources {
            let (Some(key), Some(folder)) = (Key::of(&source), folders.get(&source.mailbox)) else {
                continue;
            };
            let Some(group) = copies.get(&key) else {
                continue;
            };
            if folder.path.is_empty()
                || !valid_state(&source.state)
                || group
                    .resolve(&folder.path, false)
                    .is_none_or(|row| row.message != source.message)
            {
                continue;
            }
            validate(&source.record)?;
            let mut invoices = false;
            for bundle in source
                .record
                .expense
                .iter_mut()
                .chain(&mut source.record.other_expenses)
            {
                invoices |= !bundle.additional.is_empty() || !bundle.originals.is_empty();
                for file in bundle.originals.iter_mut().chain(
                    bundle
                        .additional
                        .iter_mut()
                        .flat_map(|invoice| &mut invoice.originals),
                ) {
                    // Attachment IDs and MIME generations are device-local.
                    file.source = None;
                }
            }
            entries.push(Entry {
                invoices,
                key,
                folder: folder.path.clone(),
                require_folder: group.distinct_objects,
                task_labels: source
                    .record
                    .task
                    .iter()
                    .chain(&source.record.other_tasks)
                    .any(|task| !task.project.is_empty() || !task.person.is_empty()),
                task_steps: source
                    .record
                    .task
                    .iter()
                    .chain(&source.record.other_tasks)
                    .any(|task| !task.steps.is_empty()),
                task_details: source
                    .record
                    .task
                    .iter()
                    .chain(&source.record.other_tasks)
                    .any(|task| {
                        !task.reviews.is_empty()
                            || !task.activity.is_empty()
                            || task
                                .steps
                                .iter()
                                .any(|action| action.due.is_some() || action.remind_at.is_some())
                    }),
                record: source.record,
                state: source.state,
            });
        }
        let skipped = total - count(entries.len())?;
        let (jmap_mailbox, graph_mailbox) = match target.delegate {
            Some(TransferDelegate::Jmap(id)) => (Some(id), None),
            Some(TransferDelegate::Graph(address)) => (None, Some(address)),
            None => (None, None),
        };
        Ok((
            Archive {
                fluxmail_records: FORMAT,
                address: target.address,
                jmap_mailbox,
                graph_mailbox,
                entries,
                parked,
                mailbox,
            },
            skipped,
        ))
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
        let changed = storage.add_message_records(&plan.changes)?;
        if !changed.is_empty() {
            storage.publish(Event::MessagesUpserted(changed));
        }
        storage.publish(Event::MessageRecordsImported { account });
        let replies = expected
            .additions
            .iter()
            .any(|addition| addition.state.reply_due.is_some());
        let announcement = if replies {
            reminders::announce(&storage)
        } else {
            Ok(())
        };
        drop(storage);
        if replies
            || expected
                .additions
                .iter()
                .any(|addition| addition.reminder || addition.state.snoozed_until.is_some())
        {
            self.shared.wake_snooze_timer();
        }
        announcement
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
    changes: Vec<RecordChange>,
}

#[derive(Default)]
struct Occupied {
    task: bool,
    expense: bool,
    set_aside: bool,
    snooze: bool,
    reply: bool,
}

impl Occupied {
    fn include(&mut self, row: &RecordSource) {
        self.task |= row.record.task.is_some();
        self.expense |= row.record.expense.is_some();
        self.set_aside |= row.state.set_aside;
        self.snooze |= row.state.snoozed_until.is_some() || row.returned;
        self.reply |= row.has_follow_up;
    }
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
        if row.record.task.is_some()
            || row.record.expense.is_some()
            || !row.state.is_empty()
            || row.returned
            || row.has_follow_up
        {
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
    fn occupied(&self, found: &RecordSource, single_entry: bool) -> Occupied {
        let mut occupied = Occupied::default();
        occupied.include(found);
        if single_entry {
            for row in &self.recorded {
                if same_object(found, row) {
                    occupied.include(row);
                }
            }
        }
        occupied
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
    folders: &'a HashMap<MailboxId, Folder>,
) -> HashMap<Key, Copies<'a>> {
    let mut copies = HashMap::<Key, Copies>::new();
    for source in candidates {
        if let (Some(key), Some(folder)) = (Key::of(source), folders.get(&source.mailbox)) {
            copies.entry(key).or_default().add(&folder.path, source);
        }
    }
    copies
}

fn plan(storage: &dyn Storage, file: Archive, now: i64) -> Result<Plan, Error> {
    let target = file.target();
    let mut matching = storage.accounts()?.into_iter().filter(|a| {
        a.address
            .as_str()
            .eq_ignore_ascii_case(file.address.as_str())
    });
    let account = if let Some(who) = matching.next()
        && matching.next().is_none()
        && Engine::transfer_target(storage, &who)?.same_as(&target)
    {
        Some(who.id)
    } else {
        None
    };
    let mut preview = RecordImport {
        address: file.address,
        delegate: target.delegate,
        account,
        additions: Vec::new(),
        kept: 0,
        unmatched: count(file.entries.len())?,
        expired_reminders: 0,
        answered: 0,
        outside_sent: 0,
        unverified_recipients: 0,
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
    let mut own = BTreeMap::new();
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
        let occupied = group.occupied(found, single_entry);
        let mut extra = entry.record.clone();
        if occupied.task && extra.task.take().is_some() {
            extra.other_tasks.clear();
            preview.kept += 1;
        }
        if occupied.expense && extra.expense.take().is_some() {
            extra.other_expenses.clear();
            preview.kept += 1;
        }
        if let Some(task) = &mut extra.task {
            preview.expired_reminders += task.clear_alarms_through(now);
        }
        let mut state = entry.state.clone();
        if occupied.set_aside && state.set_aside {
            state.set_aside = false;
            preview.kept += 1;
        }
        if let Some(until) = state.snoozed_until {
            if occupied.snooze {
                state.snoozed_until = None;
                preview.kept += 1;
            } else if until <= now {
                state.snoozed_until = None;
                preview.expired_reminders += 1;
            }
        }
        if let Some(due) = state.reply_due.take() {
            if occupied.reply {
                preview.kept += 1;
            } else if due <= now {
                preview.expired_reminders += 1;
            } else if !folders
                .get(&found.mailbox)
                .is_some_and(|folder| folder.sent)
            {
                preview.outside_sent += 1;
            } else {
                let reminder = ReplyReminder {
                    message: found.message,
                    account,
                    due,
                    fired: false,
                };
                let answered = if state.required.is_empty() {
                    Some(reminders::replied(storage, &reminder, &mut own)?)
                } else {
                    let review = reminders::audience(storage, found.message)?;
                    reminders::restored_recipients(&review, &state.required).map(|required| {
                        state.required = required;
                        reminders::confirmed(&review, &state.required)
                    })
                };
                match answered {
                    Some(true) => preview.answered += 1,
                    Some(false) => state.reply_due = Some(due),
                    // Alias and membership can differ between devices. Skip
                    // only this reminder, including its entire private list.
                    None => preview.unverified_recipients += 1,
                }
            }
        }
        if state.reply_due.is_none() {
            state.required.clear();
        }
        if extra == MessageRecord::default() && state.is_empty() {
            continue;
        }
        preview.additions.push(RecordAddition {
            index: count(index)?,
            message: found.message,
            task: extra.task.is_some(),
            expense: extra.expense.is_some(),
            state: state.clone(),
            reminder: extra
                .task
                .as_ref()
                .is_some_and(|task| task.next_alarm().is_some()),
        });
        changes.push(RecordChange {
            message: found.message,
            record: extra,
            state,
        });
    }
    let ids: Vec<_> = changes.iter().map(|item| item.message).collect();
    crate::ops::ensure_durable(storage, &ids)?;
    Ok(Plan { preview, changes })
}

#[cfg(test)]
mod tests;
