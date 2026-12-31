//! Preview the local rows an account removal would delete. Count message
//! copies exactly once, independently of the number of pinned attachments.

use fluxmail_engine::StorageError;
use fluxmail_proto::{AccountId, AccountRemovalData, MessageId};
use sea_orm::ConnectionTrait;

use crate::convert::Refused;
use crate::db::{column, query};

pub(crate) fn data(
    db: &impl ConnectionTrait,
    account: AccountId,
    pop3: bool,
) -> Result<(AccountRemovalData, Option<MessageId>), StorageError> {
    let rows = query(
        db,
        "WITH folders AS MATERIALIZED (
             SELECT id, local, role FROM mailboxes WHERE account_id = ?1
         ), work AS (
             SELECT m.id, f.local,
                 (?2 AND NOT f.local AND f.role = 'inbox' AND EXISTS(
                     SELECT 1 FROM message_bodies b WHERE b.message_id = m.id
                 )) AS downloaded,
                 m.pending, (m.dirty AND NOT m.pending) AS edited, r.record,
                 (m.snoozed_until IS NOT NULL) + (a.message_id IS NOT NULL) AS reminders,
                 (m.pinned OR m.set_aside OR m.muted OR m.tags <> '[]'
                  OR m.returned_at IS NOT NULL OR u.message_id IS NOT NULL) AS annotated
             FROM folders f JOIN messages m ON m.mailbox_id = f.id
             LEFT JOIN message_records r ON r.message_id = m.id
             LEFT JOIN reply_reminders a ON a.message_id = m.id
             LEFT JOIN unsubscribe_requests u ON u.message_id = m.id
             UNION ALL
             SELECT NULL, 0, 0, 0, 0, record,
                 (snoozed_until IS NOT NULL) + (reminder_due IS NOT NULL),
                 (pinned OR set_aside OR muted OR tags <> '[]'
                  OR returned_at IS NOT NULL OR unsubscribe_requested_at IS NOT NULL)
             FROM parked_messages WHERE account_id = ?1
             UNION ALL
             SELECT NULL, 0, 0, 0, 0, record, 0, unsubscribe_requested_at IS NOT NULL
             FROM kept_records WHERE account_id = ?1
         ), owned AS MATERIALIZED (
             SELECT id FROM calendars WHERE account_id = ?1
         )
         SELECT (SELECT count(*) FROM folders WHERE local) AS folders,
             count(*) FILTER (WHERE local) AS folder_messages,
             count(*) FILTER (WHERE downloaded) AS pop3_originals,
             count(*) FILTER (WHERE pending) AS pending_messages,
             count(*) FILTER (WHERE edited) AS edited_messages,
             max(id) FILTER (WHERE local OR downloaded OR pending OR edited) AS newest,
             count(json_extract(record, '$.task'))
                 + coalesce(sum(json_array_length(record, '$.other_tasks')), 0) AS tasks,
             count(json_extract(record, '$.expense'))
                 + coalesce(sum(json_array_length(record, '$.other_expenses')), 0) AS expenses,
             coalesce(sum(reminders), 0) AS reminders,
             (coalesce(max(annotated), 0) OR EXISTS(
                 SELECT 1 FROM kept_marks WHERE account_id = ?1
             ) OR EXISTS(
                 SELECT 1 FROM subscription_requests WHERE account_id = ?1
             )) AS has_annotations,
             (SELECT count(*) FROM attachment_pins p JOIN messages m ON m.id = p.message_id
              WHERE m.mailbox_id IN (SELECT id FROM folders)) AS offline_files,
             (SELECT count(*) FROM contacts WHERE account_id = ?1 AND state <> 'deleted') AS contacts,
             (SELECT count(*) FROM contacts WHERE account_id = ?1 AND state <> 'clean') AS contact_changes,
             (SELECT count(*) FROM owned) AS invitation_calendars,
             (SELECT count(*) FROM calendar_events WHERE calendar_id IN (SELECT id FROM owned)) AS invitations
         FROM work",
        vec![account.get().into(), pop3.into()],
    )?;
    let row = rows
        .first()
        .ok_or_else(|| StorageError::backend(Refused("missing account removal counts")))?;
    let count = |name| u64::try_from(column::<i64>(row, name)?).map_err(StorageError::backend);
    let local = AccountRemovalData {
        folders: count("folders")?,
        folder_messages: count("folder_messages")?,
        pop3_originals: count("pop3_originals")?,
        pending_messages: count("pending_messages")?,
        edited_messages: count("edited_messages")?,
        tasks: count("tasks")?,
        expenses: count("expenses")?,
        offline_files: count("offline_files")?,
        reminders: count("reminders")?,
        has_annotations: column(row, "has_annotations")?,
        contacts: count("contacts")?,
        contact_changes: count("contact_changes")?,
        invitation_calendars: count("invitation_calendars")?,
        invitations: count("invitations")?,
    };
    let newest = column::<Option<i64>>(row, "newest")?.map(MessageId::new);
    Ok((local, newest))
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::Storage;
    use fluxmail_proto::{CalendarKind, EmailAddress, KeywordHue, MailboxRole, NewAccount};

    use crate::SqliteStorage;
    use crate::db::exec;

    #[test]
    fn a_failed_invitation_cleanup_rolls_account_removal_back() {
        let mut db = SqliteStorage::open_in_memory().unwrap();
        let account = db
            .insert_account(&NewAccount {
                address: EmailAddress::parse("user@example.org").unwrap(),
                display_name: String::new(),
            })
            .unwrap();
        db.create_local_mailbox(account.id, vec!["Work".into()], MailboxRole::Other)
            .unwrap();
        db.insert_calendar(
            "Invitations",
            KeywordHue::Blue,
            CalendarKind::Invitations,
            Some(account.id),
            false,
        )
        .unwrap();
        let before = db.account_removal_data(&account).unwrap();
        assert_eq!(before.0.folders, 1);
        assert_eq!(before.0.invitation_calendars, 1);
        db.worker
            .run(|connection| {
                exec(
                    connection,
                    "CREATE TEMP TRIGGER fail_calendar_cleanup BEFORE DELETE ON calendars
             BEGIN SELECT raise(ABORT, 'calendar write failed'); END",
                    vec![],
                )
            })
            .unwrap();
        assert!(db.delete_account(account.id).is_err());
        assert!(db.account(account.id).unwrap().is_some());
        assert_eq!(db.account_removal_data(&account).unwrap(), before);
        db.worker
            .run(|connection| exec(connection, "DROP TRIGGER fail_calendar_cleanup", vec![]))
            .unwrap();
        assert!(db.delete_account(account.id).unwrap());
        assert!(db.account(account.id).unwrap().is_none());
        assert!(db.calendars().unwrap().is_empty());
    }
}
