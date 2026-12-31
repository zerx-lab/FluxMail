//! The same account-scoped deletion boundary as the SQLite implementation.

use super::*;
use fluxmail_proto::{AccountRemovalData, MessageRecord};

fn count(n: usize) -> Result<u64, StorageError> {
    u64::try_from(n).map_err(StorageError::backend)
}

fn add_record(data: &mut AccountRemovalData, record: &MessageRecord) -> Result<(), StorageError> {
    data.tasks += u64::from(record.task.is_some()) + count(record.other_tasks.len())?;
    data.expenses += u64::from(record.expense.is_some()) + count(record.other_expenses.len())?;
    Ok(())
}

pub(super) fn data(
    db: &StorageData,
    account: &Account,
) -> Result<(AccountRemovalData, Option<MessageId>), StorageError> {
    let id = account.id;
    let pop3 = matches!(account.settings, Some(ServerSettings::Pop3(_)));
    let mut data = AccountRemovalData::default();
    let mut newest = None;
    let replies: HashSet<_> = db.reminders.iter().map(|item| item.message).collect();
    let folders: HashMap<_, _> = db
        .mailboxes
        .iter()
        .filter(|folder| folder.mailbox.account == id)
        .map(|folder| (folder.mailbox.id, folder))
        .collect();
    data.folders = count(folders.values().filter(|folder| folder.local).count())?;
    for row in &db.messages {
        let mail = &row.summary;
        let Some(folder) = folders.get(&mail.mailbox) else {
            continue;
        };
        let downloaded =
            pop3 && !folder.local && folder.mailbox.role == MailboxRole::Inbox && row.raw.is_some();
        let edited = !row.pending && !row.edits.is_empty();
        if folder.local || downloaded || row.pending || edited {
            newest = newest.max(Some(mail.id));
        }
        data.folder_messages += u64::from(folder.local);
        data.pop3_originals += u64::from(downloaded);
        data.pending_messages += u64::from(row.pending);
        data.edited_messages += u64::from(edited);
        data.offline_files += count(row.parts.iter().filter(|part| part.retained).count())?;
        add_record(&mut data, &row.record)?;
        data.reminders +=
            u64::from(mail.snoozed_until.is_some()) + u64::from(replies.contains(&mail.id));
        data.has_annotations |= mail.pinned
            || mail.set_aside
            || mail.muted
            || !mail.tags.is_empty()
            || mail.returned_at.is_some()
            || row.unsubscribe_requested_at.is_some();
    }
    data.has_annotations |= db.kept_marks.iter().any(|mark| mark.name.account == id);
    for kept in db.kept_records.iter().filter(|kept| kept.account() == id) {
        add_record(&mut data, &kept.record)?;
        data.has_annotations |= kept.unsubscribe_requested_at.is_some();
    }
    data.has_annotations |= db
        .subscription_requests
        .keys()
        .any(|(key, _)| key.account == id);
    for row in db.parked.iter().filter(|row| row.account == id) {
        add_record(&mut data, &row.record)?;
        data.reminders +=
            u64::from(row.snoozed_until.is_some()) + u64::from(row.reminder.is_some());
        data.has_annotations |= row.marks.pinned
            || row.marks.set_aside
            || row.marks.muted
            || !row.tags.is_empty()
            || row.returned_at.is_some()
            || row.unsubscribe_requested_at.is_some();
    }
    for card in db.contacts.iter().filter(|row| {
        row.contact
            .source
            .as_ref()
            .is_some_and(|source| source.account == id)
    }) {
        data.contacts += u64::from(card.state != ContactState::Deleted);
        data.contact_changes += u64::from(card.state != ContactState::Clean);
    }
    let owned: HashSet<_> = db
        .calendars
        .iter()
        .filter(|calendar| calendar.account == Some(id))
        .map(|calendar| calendar.id)
        .collect();
    data.invitation_calendars = count(owned.len())?;
    data.invitations = count(
        db.calendar_events
            .iter()
            .filter(|event| owned.contains(&event.calendar))
            .count(),
    )?;
    for held in db.parked_calendars.iter().filter(|held| held.account == id) {
        let (calendars, meetings) = held.counts();
        data.invitation_calendars += count(calendars)?;
        data.invitations += count(meetings)?;
    }
    Ok((data, newest))
}
