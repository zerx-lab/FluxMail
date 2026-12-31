//! Organizer pages use narrow rows for counting and ranking. Only the page
//! that is returned is hydrated into summaries. No MIME body is read.

use fluxmail_engine::{RecordChange, RecordSource, StorageError};
use fluxmail_proto::{
    AccountId, AttachmentCache, CleanupFilter, Expense, ExpenseFilter, ExpenseStatus,
    LocalMailCoverage, MailboxId, MessageId, MessageRecord, OrganizerCursor, OrganizerItem,
    OrganizerPage, OrganizerQuery, OrganizerView, ReplyReminder, RetentionPolicy, SearchScope,
    SubscriptionKey, TaskFilter, TaskLabelField, sender_key,
};
use sea_orm::{
    ConnectionTrait, DatabaseConnection, QueryResult, TransactionTrait, sea_query::Value,
};
use sha2::{Digest, Sha256};

use crate::{
    convert::{Refused, decode, encode, role_text},
    db::{CHUNK, backend, column, exec, placeholders, query, write},
    entity::message_link,
    marks::key_sql,
    messages::{same_server_message_sql, summaries_in_order},
    views,
};

pub(crate) fn task_labels(
    db: &impl ConnectionTrait,
    account: AccountId,
    field: TaskLabelField,
    text: &str,
) -> Result<Vec<String>, StorageError> {
    let (label, ordinal, steps) = match field {
        TaskLabelField::Project => ("json_extract(r.record,'$.task.project')", "0", ""),
        TaskLabelField::Person => ("json_extract(r.record,'$.task.person')", "0", ""),
        TaskLabelField::StepOwner => (
            "json_extract(action.value,'$.person')",
            "action.key",
            "JOIN json_each(r.record,'$.task.steps') AS action
             ON json_type(action.value,'$.person') = 'text'",
        ),
    };
    // Read only the active value. Prefer the spelling on the newest mail,
    // and narrow before limiting, including for literal '%' and '_'.
    let sql = format!(
        "WITH labels AS (
            SELECT {label} AS label, m.date, m.id, {ordinal} AS ordinal
            FROM message_records r JOIN messages m ON m.id = r.message_id
            JOIN mailboxes b ON b.id = m.mailbox_id
            {steps}
            WHERE b.account_id = ? AND m.draft = 0
              AND b.role NOT IN ('junk','trash','drafts')
        ), matching AS (
            SELECT label, date, id, ordinal,
                   row_number() OVER (PARTITION BY lower(label) ORDER BY date DESC, id DESC, ordinal) AS position
            FROM labels WHERE label <> '' AND instr(lower(label), ?) > 0
        )
        SELECT label FROM matching WHERE position = 1 ORDER BY date DESC, id DESC, ordinal LIMIT 20"
    );
    query(
        db,
        &sql,
        vec![
            account.get().into(),
            text.trim().to_ascii_lowercase().into(),
        ],
    )?
    .iter()
    .map(|row| column(row, "label"))
    .collect()
}

pub(crate) fn next_task_reminder(
    db: &impl ConnectionTrait,
) -> Result<Option<(MessageId, i64)>, StorageError> {
    query(
        db,
        "SELECT message_id, remind_at FROM message_records
         WHERE remind_at IS NOT NULL ORDER BY remind_at, message_id LIMIT 1",
        vec![],
    )?
    .first()
    .map(|row| {
        Ok((
            MessageId::new(column(row, "message_id")?),
            column(row, "remind_at")?,
        ))
    })
    .transpose()
}

pub(crate) fn record(
    db: &impl ConnectionTrait,
    id: MessageId,
) -> Result<Option<MessageRecord>, StorageError> {
    query(db,
        "SELECT r.record FROM messages m LEFT JOIN message_records r ON r.message_id = m.id WHERE m.id = ?",
        vec![id.get().into()])?.first().map(read_record).transpose()
}

fn read_record(row: &QueryResult) -> Result<MessageRecord, StorageError> {
    column::<Option<String>>(row, "record")?
        .map_or_else(|| Ok(MessageRecord::default()), |text| decode(&text))
}

fn put(
    db: &impl ConnectionTrait,
    id: MessageId,
    record: &MessageRecord,
) -> Result<bool, StorageError> {
    let alarm = record.task.as_ref().and_then(|task| task.next_alarm());
    Ok(exec(
        db,
        "INSERT INTO message_records(message_id, record, remind_at)
         SELECT id, ?, ? FROM messages WHERE id = ?
         ON CONFLICT(message_id) DO UPDATE SET record = excluded.record, remind_at = excluded.remind_at",
        vec![encode(record)?.into(), alarm.into(), id.get().into()],
    )? != 0)
}

pub(crate) fn save(
    db: &DatabaseConnection,
    id: MessageId,
    record: &MessageRecord,
) -> Result<bool, StorageError> {
    write(db, |txn| save_in(txn, id, record))
}

fn save_in(
    db: &impl ConnectionTrait,
    id: MessageId,
    record: &MessageRecord,
) -> Result<bool, StorageError> {
    if *record == MessageRecord::default() {
        let exists = !query(
            db,
            "SELECT id FROM messages WHERE id = ?",
            vec![id.get().into()],
        )?
        .is_empty();
        exec(
            db,
            "DELETE FROM message_records WHERE message_id = ?",
            vec![id.get().into()],
        )?;
        return Ok(exists);
    }
    put(db, id, record)
}

pub(crate) fn replace_records(
    db: &DatabaseConnection,
    updates: &[(MessageId, MessageRecord, MessageRecord)],
) -> Result<bool, StorageError> {
    if updates.is_empty() {
        return Ok(false);
    }
    write(db, |txn| {
        // A normal conflict returns false. Check every row before writing
        // because any Ok result commits the transaction.
        let mut seen = std::collections::HashSet::with_capacity(updates.len());
        for (id, expected, _) in updates {
            if !seen.insert(*id) || record(txn, *id)?.as_ref() != Some(expected) {
                return Ok(false);
            }
        }
        for (id, expected, replacement) in updates {
            if expected != replacement && !save_in(txn, *id, replacement)? {
                return Err(StorageError::backend(std::io::Error::other(
                    "a verified message record could not be saved",
                )));
            }
        }
        Ok(true)
    })
}

pub(crate) fn subscription_target(
    db: &impl ConnectionTrait,
    message: MessageId,
) -> Result<Option<(SubscriptionKey, String)>, StorageError> {
    query(
        db,
        &format!(
            "SELECT a.id, coalesce(a.opened_mailbox, '') AS opened,
                    {} AS sender, {} AS list_key
             FROM messages m
             JOIN mailboxes b ON b.id = m.mailbox_id
             JOIN accounts a ON a.id = b.account_id
             WHERE m.id = ?",
            key_sql("m.sender_address"),
            key_sql("m.list_id")
        ),
        vec![message.get().into()],
    )?
    .first()
    .map(|row| {
        Ok((
            SubscriptionKey {
                account: AccountId::new(column(row, "id")?),
                sender: column(row, "sender")?,
                list: column(row, "list_key")?,
            },
            column(row, "opened")?,
        ))
    })
    .transpose()
}

pub(crate) fn subscription_requested(
    db: &impl ConnectionTrait,
    key: SubscriptionKey,
) -> Result<bool, StorageError> {
    let rows = query(
        db,
        "SELECT 1 FROM subscription_requests r JOIN accounts a ON a.id = r.account_id
         WHERE r.account_id = ? AND r.opened = coalesce(a.opened_mailbox, '')
           AND r.sender = ? AND r.list_id = ?",
        vec![key.account.get().into(), key.sender.into(), key.list.into()],
    )?;
    Ok(!rows.is_empty())
}

pub(crate) fn record_unsubscribe(
    db: &impl ConnectionTrait,
    message: MessageId,
    at: i64,
) -> Result<bool, StorageError> {
    let Some((key, opened)) = subscription_target(db, message)? else {
        return Ok(false);
    };
    record_subscription_request(db, message, &key, &opened, at)
}

/// Called in the same transaction as the issue detail, including when
/// restoring the first identifiable issue of an older parked mailbox.
pub(crate) fn record_subscription_request(
    db: &impl ConnectionTrait,
    message: MessageId,
    key: &SubscriptionKey,
    opened: &str,
    at: i64,
) -> Result<bool, StorageError> {
    // An anonymous issue may be explicitly submitted from its reader, but
    // there is no group for which to retain a list-level request.
    let saved = !key.sender.is_empty()
        && exec(
            db,
            "INSERT INTO subscription_requests (account_id, opened, sender, list_id, requested_at)
         SELECT id, ?, ?, ?, ? FROM accounts WHERE id = ?
         ON CONFLICT(account_id, opened, sender, list_id)
         DO UPDATE SET requested_at = max(requested_at, excluded.requested_at)",
            vec![
                opened.into(),
                key.sender.as_str().into(),
                key.list.as_str().into(),
                at.into(),
                key.account.get().into(),
            ],
        )? != 0;
    if !subscription_target(db, message)?
        .is_some_and(|(current, active)| current == *key && active == opened)
    {
        return Ok(saved);
    }
    exec(
        db,
        "INSERT INTO unsubscribe_requests (message_id, requested_at)
         VALUES (?, ?)
         ON CONFLICT(message_id) DO UPDATE SET requested_at = max(requested_at, excluded.requested_at)",
        vec![message.get().into(), at.into()],
    )?;
    Ok(true)
}

/// Match the transferable states in `sources`. A pinned or muted message
/// alone has nothing in a record export, even when its mailbox is closed.
pub(crate) fn parked_record_count(
    db: &impl ConnectionTrait,
    account: AccountId,
) -> Result<u32, StorageError> {
    let rows = query(
        db,
        "SELECT count(*) AS n FROM parked_messages WHERE account_id = ? AND
            (record IS NOT NULL OR snoozed_until IS NOT NULL OR set_aside = 1
             OR (reminder_due IS NOT NULL AND reminder_fired = 0))",
        vec![account.get().into()],
    )?;
    rows.first()
        .map(|row| u32::try_from(column::<i64>(row, "n")?).map_err(StorageError::backend))
        .transpose()
        .map(Option::unwrap_or_default)
}

pub(crate) fn sources(
    db: &impl ConnectionTrait,
    account: AccountId,
    links: Option<&[String]>,
    limit: u32,
) -> Result<Vec<RecordSource>, StorageError> {
    // Actions can exist without a note or receipt. Union the sparse sets
    // before applying the limit so each message counts just once.
    let mut values = vec![message_link::OWN.into(), account.get().into()];
    let source = if let Some(links) = links {
        values.push(encode(&links)?.into());
        "FROM message_links l
         JOIN messages m ON m.id = l.message_id
         JOIN mailboxes b ON b.id = m.mailbox_id AND b.account_id = l.account_id
         LEFT JOIN message_records r ON r.message_id = m.id
         LEFT JOIN reply_reminders rr ON rr.message_id = m.id
         WHERE l.kind = ? AND l.account_id = ?
           AND l.link IN (SELECT value FROM json_each(?))"
    } else {
        "FROM (
             SELECT message_id FROM message_records
             UNION SELECT id FROM messages WHERE set_aside = 1
             UNION SELECT id FROM messages WHERE snoozed_until IS NOT NULL
             UNION SELECT message_id FROM reply_reminders WHERE fired = 0
         ) saved
         CROSS JOIN messages m ON m.id = saved.message_id
         JOIN mailboxes b ON b.id = m.mailbox_id
         LEFT JOIN message_records r ON r.message_id = m.id
         LEFT JOIN reply_reminders rr ON rr.message_id = m.id
         LEFT JOIN message_links l ON l.message_id = m.id AND l.kind = ?
         WHERE b.account_id = ? ORDER BY saved.message_id"
    };
    values.push(i64::from(limit).into());
    let sql = format!(
        "SELECT m.id, m.mailbox_id, l.link, m.remote_id, m.email_id, m.sender_address, m.date, m.draft, r.record,
                m.set_aside, m.snoozed_until, m.returned_at IS NOT NULL AS returned,
                CASE WHEN rr.fired = 0 THEN rr.due END AS reply_due,
                CASE WHEN rr.fired = 0 THEN rr.required_replies END AS required_replies,
                (rr.message_id IS NOT NULL OR m.follow_up_due IS NOT NULL OR m.follow_up_done IS NOT NULL)
                  AS has_follow_up
         {source} LIMIT ?"
    );
    query(db, &sql, values)?
        .iter()
        .map(|row| {
            Ok(RecordSource {
                message: MessageId::new(column(row, "id")?),
                mailbox: MailboxId::new(column(row, "mailbox_id")?),
                rfc_id: column(row, "link")?,
                remote_id: column(row, "remote_id")?,
                email_id: column(row, "email_id")?,
                sender: sender_key(
                    &column::<Option<String>>(row, "sender_address")?.unwrap_or_default(),
                ),
                date: column(row, "date")?,
                draft: column(row, "draft")?,
                record: read_record(row)?,
                state: fluxmail_proto::RecordState {
                    set_aside: column(row, "set_aside")?,
                    snoozed_until: column(row, "snoozed_until")?,
                    reply_due: column(row, "reply_due")?,
                    required: column::<Option<String>>(row, "required_replies")?
                        .map_or_else(|| Ok(Vec::new()), |data| decode(&data))?,
                },
                returned: column(row, "returned")?,
                has_follow_up: column(row, "has_follow_up")?,
            })
        })
        .collect()
}

pub(crate) fn add_records(
    db: &DatabaseConnection,
    additions: &[RecordChange],
) -> Result<Vec<fluxmail_proto::MessageSummary>, StorageError> {
    write(db, |txn| {
        let mut changed = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for change in additions {
            let id = change.message;
            if !seen.insert(id) {
                return Err(StorageError::Duplicate);
            }
            if change.record != MessageRecord::default() {
                let combined = record(txn, id)?
                    .and_then(|previous| previous.with_additions(&change.record))
                    .ok_or(StorageError::Duplicate)?;
                if !put(txn, id, &combined)? {
                    return Err(StorageError::Duplicate);
                }
            }
            let state = &change.state;
            if state.is_empty() {
                continue;
            }
            let updated = exec(
                txn,
                "UPDATE messages SET set_aside = (set_aside OR ?2),
                    snoozed_until = coalesce(?3, snoozed_until),
                    follow_up_due = coalesce(?4, follow_up_due)
                 WHERE id = ?1 AND (NOT ?2 OR set_aside = 0)
                   AND (?3 IS NULL OR (snoozed_until IS NULL AND returned_at IS NULL))
                   AND (?4 IS NULL OR (follow_up_due IS NULL AND follow_up_done IS NULL
                       AND NOT EXISTS (SELECT 1 FROM reply_reminders WHERE message_id = ?1)
                       AND mailbox_id IN (SELECT id FROM mailboxes WHERE role = 'sent')))",
                vec![
                    id.get().into(),
                    state.set_aside.into(),
                    state.snoozed_until.into(),
                    state.reply_due.into(),
                ],
            )?;
            if updated != 1 {
                return Err(StorageError::Duplicate);
            }
            if let Some(due) = state.reply_due {
                exec(
                    txn,
                    "INSERT INTO reply_reminders(message_id, account_id, due, fired, required_replies)
                     SELECT m.id, b.account_id, ?, 0, ? FROM messages m
                     JOIN mailboxes b ON b.id = m.mailbox_id WHERE m.id = ?",
                    vec![due.into(), (!state.required.is_empty()).then(||encode(&state.required)).transpose()?.into(), id.get().into()],
                )?;
            }
            changed.push(id.get());
        }
        summaries_in_order(txn, &changed)
    })
}

fn size(row: &QueryResult, name: &str) -> Result<u64, StorageError> {
    u64::try_from(column::<i64>(row, name)?).map_err(StorageError::backend)
}

/// Keep the parts count separate. Multiple offline files on the same
/// message must not inflate the number of mail copies or private records.
pub(crate) fn coverage(
    db: &impl ConnectionTrait,
    scope: SearchScope,
) -> Result<LocalMailCoverage, StorageError> {
    let last_sync = if let SearchScope::Account(id) = scope {
        query(
            db,
            "SELECT last_mail_sync FROM accounts WHERE id = ?",
            vec![id.get().into()],
        )?
        .first()
        .map(|row| column::<Option<i64>>(row, "last_mail_sync"))
        .transpose()?
        .flatten()
    } else {
        None
    };
    let (filter, values): (&str, Vec<Value>) = match scope {
        SearchScope::All => ("1", vec![]),
        SearchScope::Account(id) => ("account_id = ?", vec![id.get().into()]),
        SearchScope::Mailbox(id) => ("id = ?", vec![id.get().into()]),
        SearchScope::Role(role) => ("role = ?", vec![role_text(role).into()]),
    };
    // The account-removal preview must count work from switched-away
    // JMAP mailboxes too. No individual folder owns it while parked.
    let parked = match scope {
        SearchScope::All => "1",
        SearchScope::Account(_) => "account_id = ?1",
        SearchScope::Mailbox(_) | SearchScope::Role(_) => "0",
    };
    let rows = query(
        db,
        &format!(
            "WITH folders AS MATERIALIZED (SELECT id, has_older FROM mailboxes WHERE {filter}),
             parked AS (SELECT record FROM parked_messages WHERE record IS NOT NULL AND {parked})
         SELECT count(*) AS messages, coalesce(sum(m.body_indexed),0) AS indexed_count,
           count(b.message_id) AS originals,
           count(json_extract(r.record, '$.task')) + (SELECT count(json_extract(record, '$.task')) FROM parked) AS tasks,
           count(json_extract(r.record, '$.expense')) + (SELECT count(json_extract(record, '$.expense')) FROM parked) AS expenses,
           (SELECT count(*) FROM folders WHERE has_older) AS incomplete_folders,
           (SELECT count(*) FROM attachment_pins p JOIN messages held ON p.message_id = held.id
              WHERE held.mailbox_id IN (SELECT id FROM folders)) AS offline_files
         FROM messages m
         LEFT JOIN message_bodies b ON b.message_id = m.id
         LEFT JOIN message_records r ON r.message_id = m.id
         WHERE m.mailbox_id IN (SELECT id FROM folders)"
        ),
        values,
    )?;
    rows.first().map_or_else(
        || Ok(LocalMailCoverage::default()),
        |row| {
            Ok(LocalMailCoverage {
                last_sync,
                messages: size(row, "messages")?,
                indexed: size(row, "indexed_count")?,
                originals: size(row, "originals")?,
                incomplete_folders: size(row, "incomplete_folders")?,
                tasks: size(row, "tasks")?,
                expenses: size(row, "expenses")?,
                offline_files: size(row, "offline_files")?,
            })
        },
    )
}

pub(crate) fn cache(
    db: &impl ConnectionTrait,
    account: Option<AccountId>,
) -> Result<AttachmentCache, StorageError> {
    let (scope, args) = crate::bodies::part_scope(account);
    let rows = query(
        db,
        &format!(
            "SELECT coalesce(sum(iif(p.message_id IS NULL, length(m.data), 0)), 0) AS evictable,
                coalesce(sum(iif(p.message_id IS NOT NULL, length(m.data), 0)), 0) AS pinned
         FROM message_parts m LEFT JOIN attachment_pins p
             ON p.message_id = m.message_id AND p.part = m.part WHERE {scope}"
        ),
        args,
    )?;
    rows.first().map_or_else(
        || Ok(AttachmentCache::default()),
        |row| {
            Ok(AttachmentCache {
                evictable: size(row, "evictable")?,
                pinned: size(row, "pinned")?,
            })
        },
    )
}

const SUBSCRIPTION: &str = "(m.list_id IS NOT NULL OR m.unsubscribe_hint IS NOT NULL)";
const DUE: &str = "coalesce(json_extract(r.record,'$.task.due'), rem.due, m.follow_up_due)";
const TASK: &str = "coalesce(json_extract(r.record,'$.task.status'),
    CASE WHEN rem.fired = 1 THEN 'open' WHEN rem.due IS NOT NULL THEN 'waiting'
         WHEN m.follow_up_done IS NOT NULL THEN 'done' WHEN m.follow_up_due IS NOT NULL THEN 'open' END)";
const EXPENSE: &str = "json_extract(r.record,'$.expense.status')";

fn receipt(field: &str) -> String {
    let terms = fluxmail_proto::RECEIPT_TERMS
        .iter()
        .map(|word| format!("instr(lower({field}), '{word}') > 0"))
        .collect::<Vec<_>>()
        .join(" OR ");
    format!("({terms})")
}

fn matching_file(alias: &str) -> String {
    format!(
        "(SELECT f.name FROM attachment_files f
        WHERE f.message_id = {alias}.id AND f.inline = 0 AND {} ORDER BY f.ordinal LIMIT 1)",
        receipt("f.name")
    )
}

/// Keep both predicates on the same step. A finished action must never
/// qualify another action with a different owner.
fn open_step(owner: Option<&str>, values: &mut Vec<Value>) -> String {
    let condition = match owner {
        None => "",
        Some("") => " AND coalesce(json_extract(action.value,'$.person'),'') = ''",
        Some(person) => {
            values.push(person.trim().to_ascii_lowercase().into());
            " AND json_type(action.value,'$.person') = 'text'
              AND lower(json_extract(action.value,'$.person')) = ?"
        }
    };
    format!(
        "json_extract(r.record,'$.task.status') IN ('open','waiting')
         AND EXISTS (SELECT 1 FROM json_each(r.record,'$.task.steps') AS action
            WHERE coalesce(json_extract(action.value,'$.done'),0) = 0{condition})"
    )
}

fn task_filter(filter: TaskFilter, values: &mut Vec<Value>) -> String {
    match filter {
        TaskFilter::Active => format!("{TASK} IN ('open','waiting')"),
        TaskFilter::OpenSteps => open_step(None, values),
        TaskFilter::UnassignedSteps => open_step(Some(""), values),
        TaskFilter::DueBy(at) => {
            values.push(at.into());
            format!("{TASK} IN ('open','waiting') AND {DUE} <= ?")
        }
        TaskFilter::DueWithin { after, through } => {
            values.extend([Value::from(after), Value::from(through)]);
            format!("{TASK} IN ('open','waiting') AND {DUE} > ? AND {DUE} <= ?")
        }
        TaskFilter::DueAfter(at) => {
            values.push(at.into());
            format!("{TASK} IN ('open','waiting') AND {DUE} > ?")
        }
        TaskFilter::Week { start, end } => {
            values.extend([start, end, start, end, start, end].map(Value::from));
            format!(
                "json_extract(r.record,'$.task.status') IS NOT NULL
                 AND ((m.date >= ? AND m.date < ?) OR ({DUE} >= ? AND {DUE} < ?)
                   OR EXISTS (SELECT 1 FROM json_each(r.record,'$.task.activity') AS event
                              WHERE json_extract(event.value,'$.at') >= ?
                                AND json_extract(event.value,'$.at') < ?))"
            )
        }
        TaskFilter::Undated => format!("{TASK} IN ('open','waiting') AND {DUE} IS NULL"),
        TaskFilter::Waiting => format!("{TASK} = 'waiting'"),
        TaskFilter::Deferred => "(m.set_aside = 1 OR m.snoozed_until IS NOT NULL)".to_owned(),
        TaskFilter::Starred => "m.flagged = 1".to_owned(),
        TaskFilter::Done => format!("{TASK} = 'done'"),
    }
}

/// Match only server identities in this account. A shared subject, sender,
/// RFC Message-ID or conversation alone is never a reason to merge mail.
fn no_other_copy(condition: &str) -> String {
    let same = same_server_message_sql("c", "m");
    format!(
        "(m.remote_id IS NULL AND m.email_id IS NULL OR NOT EXISTS (
            SELECT 1 FROM messages c
            JOIN mailboxes cb ON cb.id = +c.mailbox_id
            LEFT JOIN message_records cr ON cr.message_id = c.id
            LEFT JOIN reply_reminders crem ON crem.message_id = c.id
            WHERE cb.account_id = b.account_id AND c.id <> m.id
              AND {same} AND ({condition})
        ))"
    )
}

fn candidate(alias: &str) -> String {
    let subject = receipt(&format!("{alias}.subject"));
    let file = matching_file(alias);
    format!("({subject} OR {file} IS NOT NULL)")
}

fn expense_filter(
    filter: ExpenseFilter,
    request: &OrganizerQuery,
    values: &mut Vec<Value>,
) -> String {
    match filter {
        ExpenseFilter::All | ExpenseFilter::Unreviewed => {
            // An indexed file can exist on only one label. Choose among
            // copies that actually qualify. A decision on any visible copy
            // wins over the suggestion, including a decision to ignore it.
            let preferred = views::listed_matching_copy_sql(
                "m",
                &format!(
                    "twin_box.role NOT IN ('junk','trash','drafts') AND {}",
                    candidate("twin")
                ),
            );
            let unreviewed = no_other_copy(
                "cb.role NOT IN ('junk','trash','drafts') AND c.draft = 0
                 AND json_extract(cr.record, '$.expense') IS NOT NULL",
            );
            let found = candidate("m");
            let suggestion =
                format!("({EXPENSE} IS NULL AND {found} AND {preferred} AND {unreviewed})");
            if filter == ExpenseFilter::Unreviewed {
                suggestion
            } else {
                format!(
                    "({EXPENSE} IN ('pending','submitted','reimbursed') OR
                    EXISTS(SELECT 1 FROM json_each(r.record,'$.expense.additional')
                    WHERE json_extract(value, '$.status') IN ('pending','submitted','reimbursed'))
                    OR {suggestion})"
                )
            }
        }
        ExpenseFilter::Duplicates => "refs.highest > 0".to_owned(),
        ExpenseFilter::SameNumber { except } => {
            if request.account.is_none() {
                return "0".to_owned();
            }
            values.push(except.get().into());
            "refs.matched > 0 AND m.id <> ?".to_owned()
        }
        ExpenseFilter::Status(status) => {
            let status = match status {
                ExpenseStatus::Pending => "pending",
                ExpenseStatus::Submitted => "submitted",
                ExpenseStatus::Reimbursed => "reimbursed",
                ExpenseStatus::Ignored => "ignored",
            };
            format!("({EXPENSE} = '{status}' OR EXISTS(SELECT 1 FROM json_each(r.record, '$.expense.additional')
                WHERE json_extract(value, '$.status') = '{status}'))")
        }
    }
}

/// Count in the sparse record table before applying the organizer's
/// month, search, status and cursor. Ignored receipts can see existing
/// matches before restoration, but contribute nothing to anyone's count.
fn receipt_numbers(request: &OrganizerQuery, values: &mut Vec<Value>) -> (&'static str, String) {
    let join = match request.view {
        OrganizerView::Expenses(ExpenseFilter::Duplicates | ExpenseFilter::SameNumber { .. }) => {
            "JOIN"
        }
        OrganizerView::Expenses(ExpenseFilter::Unreviewed) => return ("0", String::new()),
        OrganizerView::Expenses(_) => "LEFT JOIN",
        _ => return ("0", String::new()),
    };
    let matched = if matches!(
        request.view,
        OrganizerView::Expenses(ExpenseFilter::SameNumber { .. })
    ) {
        values.insert(0, Expense::number_key(&request.text).into());
        "count(*) FILTER (WHERE active AND number <> '' AND number = ?)"
    } else {
        "0"
    };
    let scope = if let Some(account) = request.account {
        values.insert(0, account.get().into());
        "AND owner.account_id = ?"
    } else {
        ""
    };
    let mut number = "lower(json_extract(invoice,'$.number'))".to_owned();
    for ch in Expense::NUMBER_SPACING.chars() {
        number = format!("replace({number},char({}),'')", u32::from(ch));
    }
    let eligible = if matches!(
        request.view,
        OrganizerView::Expenses(ExpenseFilter::Status(ExpenseStatus::Ignored))
    ) {
        "1"
    } else {
        "active"
    };
    // Compute counts per invoice across the whole account, then collapse
    // by message before applying the mail cursor. Never fan out mail rows
    // or include historical versions. Preserve zeroes and invoice order.
    let sql = format!(
        "{join} (
            WITH sources AS MATERIALIZED (
                SELECT source.message_id, owner.account_id, json_extract(source.record,'$.expense') AS main
                FROM message_records source
                CROSS JOIN messages msg ON msg.id = source.message_id
                JOIN mailboxes owner ON owner.id = msg.mailbox_id
                WHERE msg.draft = 0 AND owner.role NOT IN ('junk','trash','drafts')
                  AND json_extract(source.record,'$.expense') IS NOT NULL {scope}
            ), invoices AS (
                SELECT message_id, account_id, 0 AS position, main AS invoice FROM sources
                UNION ALL
                SELECT message_id, account_id, extra.key + 1, extra.value
                FROM sources CROSS JOIN json_each(main, '$.additional') extra
            ), receipts AS MATERIALIZED (
                SELECT message_id, account_id, position, {number} AS number,
                       json_extract(invoice,'$.status') IN ('pending','submitted','reimbursed') AS active
                FROM invoices
            ), counted AS (
                SELECT message_id, position, number, active,
                    CASE WHEN number <> '' AND {eligible}
                    THEN sum(active) OVER (PARTITION BY account_id, number) - active
                    ELSE 0 END AS others
                FROM receipts
            )
            SELECT message_id,
                max(CASE WHEN position = 0 THEN others ELSE 0 END) AS others,
                max(others) AS highest,
                {matched} AS matched,
                json_group_array(others ORDER BY position) FILTER (WHERE position > 0) AS additional
            FROM counted GROUP BY message_id
        ) refs ON refs.message_id = m.id"
    );
    ("coalesce(refs.others,0)", sql)
}

fn uses_search(request: &OrganizerQuery) -> bool {
    !request.text.is_empty()
        && !matches!(
            request.view,
            OrganizerView::Expenses(ExpenseFilter::SameNumber { .. })
        )
}

fn linked(m: &str, record: &str) -> String {
    format!(
        "({record}.message_id IS NOT NULL
            OR EXISTS (SELECT 1 FROM attachment_pins p WHERE p.message_id = {m}.id)
            OR EXISTS (SELECT 1 FROM calendar_events ev WHERE ev.message_id = {m}.id))"
    )
}

/// Apply the same policy to a folder row and to each of its other labels.
/// The age cutoff and both switches are shared positional bindings.
fn retained(m: &str, record: &str, reminder: &str) -> String {
    let work = linked(m, record);
    format!(
        "({m}.snoozed_until IS NOT NULL OR {m}.returned_at >= ?2
          OR {m}.set_aside = 1 OR {m}.pinned = 1 OR {reminder}.fired = 0
          OR (?3 AND {m}.seen = 0) OR (?4 AND {m}.flagged = 1) OR {work})"
    )
}

pub(crate) fn protected(
    db: &impl ConnectionTrait,
    ids: &[i64],
    policy: RetentionPolicy,
    cutoff: i64,
) -> Result<Vec<MessageId>, StorageError> {
    let values = vec![
        encode(&ids)?.into(),
        cutoff.into(),
        policy.only_read.into(),
        policy.skip_flagged.into(),
    ];
    held_across_labels(db, retained, values)
}

pub(crate) fn keep_on_transfer(
    db: &impl ConnectionTrait,
    ids: &[i64],
) -> Result<Vec<MessageId>, StorageError> {
    // A cross-account transfer keeps flags. The new account cannot inherit
    // private tags, calendar links or the source server's follow-up dates.
    let held = |m: &str, record: &str, reminder: &str| {
        let work = linked(m, record);
        format!(
            "({m}.snoozed_until IS NOT NULL OR {m}.set_aside = 1 OR {m}.pinned = 1
              OR {m}.tags <> '[]' OR {m}.follow_up_due IS NOT NULL OR {m}.follow_up_done IS NOT NULL
              OR {reminder}.message_id IS NOT NULL OR {work})"
        )
    };
    held_across_labels(db, held, vec![encode(&ids)?.into()])
}

fn held_across_labels(
    db: &impl ConnectionTrait,
    held: impl Fn(&str, &str, &str) -> String,
    values: Vec<Value>,
) -> Result<Vec<MessageId>, StorageError> {
    let sql = format!(
        "SELECT m.id FROM messages m JOIN mailboxes b ON b.id = m.mailbox_id
         LEFT JOIN message_records r ON r.message_id = m.id
         LEFT JOIN reply_reminders rem ON rem.message_id = m.id
         WHERE m.id IN (SELECT value FROM json_each(?1)) AND ({} OR NOT ({}))",
        held("m", "r", "rem"),
        no_other_copy(&held("c", "cr", "crem"))
    );
    query(db, &sql, values)?
        .iter()
        .map(|row| Ok(MessageId::new(column(row, "id")?)))
        .collect()
}

fn safe_to_clean(m: &str, folder: &str, record: &str, reminder: &str) -> String {
    let protected = linked(m, record);
    format!(
        "{m}.seen = 1 AND {m}.flagged = 0 AND {m}.pinned = 0 AND {m}.set_aside = 0
         AND {m}.draft = 0 AND {m}.pending = 0 AND {m}.snoozed_until IS NULL AND {m}.screening = 0
         AND {m}.tags = '[]' AND NOT {protected} AND {reminder}.message_id IS NULL
         AND {m}.follow_up_due IS NULL AND {m}.follow_up_done IS NULL AND {m}.priority IS NOT 1
         AND {folder}.role NOT IN ('sent','important','junk','trash','drafts')
         AND NOT EXISTS (SELECT 1 FROM json_each({m}.keywords) k WHERE lower(k.value) IN ('important','$important'))"
    )
}

fn cleanup_filter(filter: CleanupFilter, values: &mut Vec<Value>) -> String {
    let criteria = filter.criteria();
    let mut tests = vec!["b.role <> 'all'"];
    if let Some(bytes) = criteria.minimum_bytes {
        values.push(i64::from(bytes).into());
        tests.push("m.size >= ?");
    }
    if let Some(at) = criteria.before {
        values.push(at.into());
        tests.push("max(m.date, coalesce(m.returned_at,m.date)) < ?");
    }
    if criteria.with_files {
        tests.push("m.has_attachments = 1");
    }
    if criteria.subscriptions {
        tests.push(SUBSCRIPTION);
    }
    // Moving one label to Trash can trash the entire remote message.
    // All Mail may veto that move but is never itself a cleanup target.
    let safe = safe_to_clean("m", "b", "r", "rem");
    let sibling = safe_to_clean("c", "cb", "cr", "crem");
    let no_protected_copy = no_other_copy(&format!("NOT ({sibling})"));
    tests.extend([safe.as_str(), no_protected_copy.as_str()]);
    tests.join(" AND ")
}

fn criteria(request: &OrganizerQuery) -> (String, Vec<Value>) {
    let mut values = vec![];
    let mut tests = vec!["b.role NOT IN ('junk','trash','drafts') AND m.draft = 0".to_owned()];
    if let Some(account) = request.account {
        tests.push("b.account_id = ?".to_owned());
        values.push(account.get().into());
    }
    if let Some((start, end)) = request.dated {
        tests.push("m.date >= ? AND m.date < ?".to_owned());
        values.extend([Value::from(start), Value::from(end)]);
    }
    let sender = key_sql("m.sender_address");
    let list = key_sql("m.list_id");
    let grouped = request.view.groups_subscriptions();
    if uses_search(request) {
        // Match field values only. JSON keys and escaped quotes aren't
        // user text, and a receipt note is separate from a follow-up.
        let record = match &request.view {
            OrganizerView::Tasks(_)
            | OrganizerView::TeamTasks { .. }
            | OrganizerView::StepTasks { .. }
            | OrganizerView::SelectedTasks(_) => {
                " OR instr(lower(json_extract(r.record, '$.task.note')),needle)
                  OR instr(lower(json_extract(r.record, '$.task.project')),needle)
                  OR instr(lower(json_extract(r.record, '$.task.person')),needle)
                  OR EXISTS(SELECT 1 FROM json_each(r.record, '$.task.steps') AS action
                       WHERE instr(lower(json_extract(action.value,'$.title')),needle)
                          OR instr(lower(json_extract(action.value,'$.person')),needle))"
            }
            OrganizerView::Expenses(_) => {
                " OR instr(lower(json_extract(r.record, '$.expense.note')),needle)
                OR instr(lower(json_extract(r.record, '$.expense.number')),needle)
                OR instr(lower(json_extract(r.record, '$.expense.currency')),needle)
                OR EXISTS(SELECT 1 FROM json_each(r.record, '$.expense.additional')
                     WHERE instr(lower(json_extract(value,'$.number')),needle)
                        OR instr(lower(json_extract(value,'$.note')),needle)
                        OR instr(lower(json_extract(value,'$.currency')),needle))"
            }
            _ => "",
        };
        let other = if grouped {
            ""
        } else {
            " OR instr(lower(m.subject), needle)
              OR EXISTS(SELECT 1 FROM attachment_files f WHERE f.message_id = m.id AND instr(lower(f.name),needle))"
        };
        tests.push(format!(
            "(instr({sender},needle) OR instr({list},needle) {other} {record})"
        ));
    }
    // Notes and reminders belong to a particular copy, even if a server
    // shows it under multiple labels. Never hide that copy behind a sibling.
    let preferred = views::listed_matching_copy_sql(
        "m",
        "twin_box.role NOT IN ('junk','trash','drafts') AND twin.draft = 0",
    );
    match &request.view {
        OrganizerView::Subscriptions
        | OrganizerView::FilteredSubscriptions(_)
        | OrganizerView::Subscription { .. } => {
            tests.push(preferred);
            tests.push(format!(
                "{SUBSCRIPTION} AND {sender} <> '' AND b.role <> 'sent'"
            ));
            if let OrganizerView::Subscription {
                account,
                sender: address,
                list: name,
            } = &request.view
            {
                tests.push(format!("b.account_id = ? AND {sender} = ? AND {list} = ?"));
                values.extend([
                    account.get().into(),
                    address.clone().into(),
                    name.clone().into(),
                ]);
            }
        }
        OrganizerView::Tasks(filter) | OrganizerView::TeamTasks { filter, .. } => {
            tests.push(task_filter(*filter, &mut values));
        }
        OrganizerView::StepTasks { owner, .. } => {
            tests.push(open_step(Some(owner), &mut values));
        }
        OrganizerView::SelectedTasks(ids) => {
            if request.account.is_none()
                || ids.is_empty()
                || ids.len() > OrganizerView::MAX_SELECTED_TASKS
            {
                tests.push("0".to_owned());
            } else {
                tests.push(format!("m.id IN ({})", placeholders(ids.len())));
                values.extend(ids.iter().map(|id| Value::from(id.get())));
            }
        }
        OrganizerView::Cleanup(filter) => {
            tests.push(preferred);
            tests.push(cleanup_filter(*filter, &mut values));
        }
        OrganizerView::Expenses(filter) => {
            tests.push(expense_filter(*filter, request, &mut values));
        }
    }
    if let OrganizerView::TeamTasks {
        project, person, ..
    }
    | OrganizerView::StepTasks {
        project, person, ..
    } = &request.view
    {
        if request.account.is_none() {
            tests.push("0".to_owned());
        }
        for (field, label) in [("project", project), ("person", person)] {
            if let Some(label) = label {
                // Only the active version contributes to this account's
                // totals. An unset label includes old and implicit tasks.
                tests.push(format!(
                    "lower(coalesce(json_extract(r.record, '$.task.{field}'),'')) = ?"
                ));
                values.push(label.trim().to_ascii_lowercase().into());
            }
        }
    }
    (tests.join(" AND "), values)
}

fn ranked(request: &OrganizerQuery) -> (String, Vec<Value>) {
    let (conditions, mut values) = criteria(request);
    let due = || format!("coalesce(-({DUE}),-9223372036854775807)");
    let sort = match request.view {
        OrganizerView::Cleanup(_) => "m.size".to_owned(),
        OrganizerView::StepTasks { .. } => due(),
        OrganizerView::Tasks(filter) | OrganizerView::TeamTasks { filter, .. } => match filter {
            TaskFilter::Deferred => "coalesce(-m.snoozed_until,-9223372036854775807)".to_owned(),
            TaskFilter::Active
            | TaskFilter::OpenSteps
            | TaskFilter::UnassignedSteps
            | TaskFilter::DueBy(_)
            | TaskFilter::DueWithin { .. }
            | TaskFilter::DueAfter(_)
            | TaskFilter::Waiting => due(),
            TaskFilter::Starred
            | TaskFilter::Undated
            | TaskFilter::Done
            | TaskFilter::Week { .. } => "m.date".to_owned(),
        },
        _ => "m.date".to_owned(),
    };
    let (fields, window) = if request.view.groups_subscriptions() {
        (
            "row_number() OVER recent AS position, count(*) OVER copies AS volume,
          sum(1 - m.seen) OVER copies AS unread, sum(m.size) OVER copies AS bytes,
          sum(m.size = 0) OVER copies AS unknown_sizes",
            format!(
                "WINDOW copies AS (PARTITION BY b.account_id, {}, {}),
                         recent AS (copies ORDER BY m.date DESC, m.id DESC)",
                key_sql("m.sender_address"),
                key_sql("m.list_id")
            ),
        )
    } else {
        (
            "1 AS position, 1 AS volume, 1 - m.seen AS unread, m.size AS bytes, (m.size = 0) AS unknown_sizes",
            String::new(),
        )
    };
    let needle = if uses_search(request) {
        values.insert(0, request.text.to_ascii_lowercase().into());
        "CROSS JOIN (SELECT ? AS needle)"
    } else {
        ""
    };
    let (matches, numbers) = receipt_numbers(request, &mut values);
    let additional = if numbers.is_empty() {
        "NULL"
    } else {
        "refs.additional"
    };
    // Only the filtered mail contributes to the total: the open draft's
    // original number must not count, even when the editor just changed it.
    let receipts = if matches!(
        request.view,
        OrganizerView::Expenses(ExpenseFilter::SameNumber { .. })
    ) {
        "sum(refs.matched) OVER ()"
    } else {
        "0"
    };
    let sql = format!(
        "SELECT m.id, {sort} AS ranking, {fields}, {matches} AS expense_matches,
                {additional} AS additional_matches, {receipts} AS matching_receipts
         FROM messages m JOIN mailboxes b ON b.id = m.mailbox_id
         LEFT JOIN message_records r ON r.message_id = m.id
         LEFT JOIN reply_reminders rem ON rem.message_id = m.id
         {numbers} {needle} WHERE {conditions} {window}"
    );
    (sql, values)
}

pub(crate) fn page(
    db: &DatabaseConnection,
    request: &OrganizerQuery,
) -> Result<OrganizerPage, StorageError> {
    if !request.task_week_is_scoped() || !request.step_owner_is_scoped() {
        return Ok(OrganizerPage::default());
    }
    if let (Some(account), Some((from, to)), OrganizerView::Expenses(ExpenseFilter::All)) =
        (request.account, request.dated, &request.view)
        && request.text.is_empty()
    {
        // Keep the version check, duplicate counts and hydrated page in
        // one SQLite read snapshot, including writes by other connections.
        let tx = db.begin_with_options(Default::default()).map_err(backend)?;
        let token = expense_month(&tx, request, account, from, to)?;
        let page = read_page(&tx, request, token)?;
        tx.commit().map_err(backend)?;
        return Ok(page);
    }
    read_page(db, request, None)
}

const TOTALS: &str = "count(*) OVER () AS row_count, sum(volume) OVER () AS mail_count,
                      sum(bytes) OVER () AS all_bytes, sum(unknown_sizes) OVER () AS unknown_count";

/// Keep just one month's numeric ranking and duplicate counts on this
/// connection. Never retain records, numbers, subjects or attachment names.
fn expense_month(
    db: &impl ConnectionTrait,
    request: &OrganizerQuery,
    account: AccountId,
    from: i64,
    to: i64,
) -> Result<Option<String>, StorageError> {
    exec(
        db,
        "CREATE TEMP TABLE IF NOT EXISTS expense_snapshot AS
         SELECT randomblob(16) AS salt, NULL AS account, NULL AS since, NULL AS until,
                NULL AS writes, NULL AS version, NULL AS token",
        vec![],
    )?;
    let mut scope = vec![account.get().into(), from.into(), to.into()];
    // Reading the main schema pins the main database before checking
    // data_version. total_changes() also covers this connection's writes.
    let cached = query(
        db,
        "SELECT salt, CASE WHEN account = ? AND since = ? AND until = ?
           AND writes = total_changes() AND EXISTS (SELECT 1 FROM main.sqlite_schema)
           AND version = (SELECT data_version FROM pragma_data_version)
           THEN token END AS token FROM temp.expense_snapshot",
        scope.clone(),
    )?;
    let prior = cached
        .first()
        .ok_or_else(|| StorageError::backend(Refused("missing expense snapshot")))?;
    if let Some(token) = column(prior, "token")? {
        return Ok(Some(token));
    }
    exec(db, "DROP TABLE IF EXISTS temp.expense_month", vec![])?;
    let (ranked, values) = ranked(request);
    let limit = OrganizerQuery::MAX_MONTH_ITEMS;
    exec(
        db,
        &format!(
            "CREATE TEMP TABLE expense_month AS
             SELECT ranked.*, {TOTALS} FROM ({ranked}) ranked
             ORDER BY ranking DESC, id DESC LIMIT {limit}"
        ),
        values,
    )?;
    let totals = query(
        db,
        "SELECT row_count FROM temp.expense_month LIMIT 1",
        vec![],
    )?;
    let count = totals
        .first()
        .map_or(Ok(0), |row| column::<i64>(row, "row_count"))?;
    if count > i64::try_from(limit).map_err(StorageError::backend)? {
        // The review dialog rejects oversized reports. Ordinary callers
        // can still page beyond that bound without caching the whole set.
        exec(db, "DROP TABLE temp.expense_month", vec![])?;
        exec(db, "DROP TABLE temp.expense_snapshot", vec![])?;
        return Ok(None);
    }
    exec(
        db,
        "CREATE UNIQUE INDEX temp.expense_order ON expense_month(ranking, id)",
        vec![],
    )?;
    // A busy mailbox can invalidate the cache between every two pages.
    // Only changes to the claim itself should interrupt the user.
    let token = claim_token(db, column(prior, "salt")?, count, account, from, to)?;
    scope.push(token.clone().into());
    exec(
        db,
        "UPDATE temp.expense_snapshot SET account = ?, since = ?, until = ?,
            writes = total_changes() + 1, version = (SELECT data_version FROM pragma_data_version),
            token = ?",
        scope,
    )?;
    Ok(Some(token))
}

/// The fields checked by same_claim, in deterministic month order.
/// Read bounded chunks and retain only the digest, salted per connection.
fn claim_token(
    db: &impl ConnectionTrait,
    salt: Vec<u8>,
    count: i64,
    account: AccountId,
    from: i64,
    to: i64,
) -> Result<String, StorageError> {
    let mut digest = Sha256::new().chain_update(salt);
    for value in [account.get(), from, to] {
        digest.update(value.to_be_bytes());
    }
    let sql = format!(
        "SELECT json_array(e.id, e.ranking, m.subject, m.sender, r.record,
                           e.expense_matches, e.additional_matches) AS claim
         FROM temp.expense_month e JOIN messages m ON m.id = e.id
         LEFT JOIN message_records r ON r.message_id = e.id
         WHERE e.rowid > ? ORDER BY e.rowid LIMIT {CHUNK}"
    );
    for offset in (0..count).step_by(CHUNK) {
        for row in query(db, &sql, vec![offset.into()])? {
            digest.update(column::<String>(&row, "claim")?);
        }
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn read_page(
    db: &impl ConnectionTrait,
    request: &OrganizerQuery,
    expense_snapshot: Option<String>,
) -> Result<OrganizerPage, StorageError> {
    let (ranked, mut values) = if expense_snapshot.is_some() {
        (String::new(), Vec::new())
    } else {
        ranked(request)
    };
    let rest = if let Some(cursor) = request.after {
        values.extend([cursor.rank.into(), cursor.id.get().into()]);
        "WHERE (chosen.ranking, chosen.id) < (?,?)"
    } else {
        ""
    };
    let file = if matches!(request.view, OrganizerView::Expenses(_)) {
        matching_file("m")
    } else {
        "NULL".to_owned()
    };
    // A newer issue, a different preferred label or a date filter must not
    // make a submitted request disappear. Look up the list after paging
    // unless the filter itself needs the request history.
    let (history, requested_at) = match request.view {
        OrganizerView::Subscriptions | OrganizerView::FilteredSubscriptions(_) => (
            format!(
                "JOIN mailboxes b ON b.id = m.mailbox_id
                 JOIN accounts a ON a.id = b.account_id
                 LEFT JOIN subscription_requests prev ON prev.account_id = a.id
                     AND prev.opened = coalesce(a.opened_mailbox, '')
                     AND prev.sender = {} AND prev.list_id = {}",
                key_sql("m.sender_address"),
                key_sql("m.list_id")
            ),
            "prev.requested_at",
        ),
        OrganizerView::Subscription { .. } => (
            "LEFT JOIN unsubscribe_requests prev ON prev.message_id = m.id".to_owned(),
            "prev.requested_at",
        ),
        _ => (String::new(), "NULL"),
    };
    // A filter on the latest issue must neither shrink the group's total
    // volume nor change its representative. Apply it before counts/cursors.
    let (qualified, history, requested_at) = if let OrganizerView::FilteredSubscriptions(filter) =
        request.view
    {
        use fluxmail_proto::SubscriptionFilter;
        let test = match filter {
            SubscriptionFilter::Unread => "ranked.unread > 0",
            SubscriptionFilter::Checkable => "prev.requested_at IS NULL AND m.unsubscribe_hint = 1",
            SubscriptionFilter::Manual => {
                "prev.requested_at IS NULL AND coalesce(m.unsubscribe_hint,0) <> 1"
            }
            SubscriptionFilter::Requested => "prev.requested_at IS NOT NULL",
            SubscriptionFilter::LaterMail => "m.date > prev.requested_at",
        };
        (
            format!(
                "SELECT ranked.*, prev.requested_at AS group_request
                     FROM ranked JOIN messages m ON m.id = ranked.id {history}
                     WHERE ranked.position = 1 AND {test}"
            ),
            String::new(),
            "slice.group_request",
        )
    } else {
        (
            "SELECT * FROM ranked WHERE position = 1".to_owned(),
            history,
            requested_at,
        )
    };
    values.push((i64::from(request.limit) + 1).into());
    let source = if expense_snapshot.is_some() {
        "chosen AS (SELECT * FROM temp.expense_month)".to_owned()
    } else {
        format!(
            "ranked AS ({ranked}), chosen AS (
               SELECT ranked.*, {TOTALS} FROM ({qualified}) ranked
             )"
        )
    };
    let sql = format!(
        "WITH {source}, slice AS (
           SELECT * FROM chosen {rest} ORDER BY ranking DESC, id DESC LIMIT ?
         )
         SELECT slice.*, r.record, rem.due, rem.fired, {file} AS file, {requested_at} AS requested_at
         FROM slice JOIN messages m ON m.id = slice.id
         LEFT JOIN message_records r ON r.message_id = slice.id
         LEFT JOIN reply_reminders rem ON rem.message_id = slice.id
         {history}
         ORDER BY slice.ranking DESC, slice.id DESC"
    );
    let rows = query(db, &sql, values)?;
    let Some(first) = rows.first() else {
        return Ok(OrganizerPage::default());
    };
    let limit = usize::try_from(request.limit).map_err(StorageError::backend)?;
    let ids = rows
        .iter()
        .take(limit)
        .map(|row| column(row, "id"))
        .collect::<Result<Vec<i64>, _>>()?;
    let mut page = OrganizerPage {
        expense_snapshot,
        rows: column(first, "row_count")?,
        messages: column(first, "mail_count")?,
        matching_receipts: column(first, "matching_receipts")?,
        bytes: size(first, "all_bytes")?,
        unknown_sizes: column(first, "unknown_count")?,
        ..OrganizerPage::default()
    };
    for (row, message) in rows.iter().zip(summaries_in_order(db, &ids)?) {
        if rows.len() > limit {
            page.next = Some(OrganizerCursor {
                rank: column(row, "ranking")?,
                id: message.id,
            });
        }
        let reminder = match column::<Option<i64>>(row, "due")? {
            Some(due) => Some(ReplyReminder {
                message: message.id,
                account: message.account,
                due,
                fired: column(row, "fired")?,
            }),
            None => None,
        };
        page.items.push(OrganizerItem {
            message,
            reminder,
            unsubscribe_requested_at: column(row, "requested_at")?,
            record: read_record(row)?,
            expense_matches: column(row, "expense_matches")?,
            additional_matches: column::<Option<String>>(row, "additional_matches")?
                .map_or_else(|| Ok(Vec::new()), |text| decode(&text))?,
            count: column(row, "volume")?,
            unread: column(row, "unread")?,
            bytes: size(row, "bytes")?,
            unknown_sizes: column(row, "unknown_sizes")?,
            file: column(row, "file")?,
        });
    }
    Ok(page)
}

/// A pending move can meet the copy already synced at its destination.
/// Preserve independent fields without replacing a record edited there.
pub(crate) fn hand_over(
    db: &impl ConnectionTrait,
    from: MessageId,
    to: MessageId,
) -> Result<(), StorageError> {
    exec(
        db,
        "INSERT INTO unsubscribe_requests (message_id, requested_at)
         SELECT ?, requested_at FROM unsubscribe_requests WHERE message_id = ?
         ON CONFLICT(message_id) DO UPDATE SET requested_at = max(requested_at, excluded.requested_at)",
        vec![to.get().into(), from.get().into()],
    )?;
    let Some(source) = record(db, from)?.filter(|r| *r != MessageRecord::default()) else {
        return Ok(());
    };
    if let Some(mut destination) = record(db, to)? {
        destination.merge_copies(&source);
        put(db, to, &destination)?;
    }
    Ok(())
}

/// Keep edits made during sync active. A different parked version stays
/// available for review, without ringing or adding to the expense total.
pub(crate) fn merge_record(
    db: &impl ConnectionTrait,
    to: MessageId,
    source: MessageRecord,
) -> Result<(), StorageError> {
    if let Some(mut held) = record(db, to)? {
        held.merge_copies(&source);
        put(db, to, &held)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::{NewMessage, Storage};
    use fluxmail_proto::{EmailAddress, MailTask, MailboxRole, MessageRecord, NewAccount};

    use crate::SqliteStorage;
    use crate::db::exec;

    #[test]
    fn replacing_message_records_rolls_back_a_late_database_failure() {
        let mut db = SqliteStorage::open_in_memory().unwrap();
        let account = db
            .insert_account(&NewAccount {
                address: EmailAddress::parse("ada@example.org").unwrap(),
                display_name: String::new(),
            })
            .unwrap();
        let folder = db
            .create_local_mailbox(account.id, vec!["Work".into()], MailboxRole::Other)
            .unwrap();
        let inserted = db
            .insert_messages(
                folder.mailbox.id,
                vec![
                    NewMessage {
                        subject: "New".into(),
                        ..NewMessage::default()
                    },
                    NewMessage {
                        subject: "Old".into(),
                        ..NewMessage::default()
                    },
                ],
            )
            .unwrap();
        let [first, second] = inserted.added.as_slice() else {
            panic!("expected two messages");
        };
        let empty = MessageRecord::default();
        let alarm = MessageRecord {
            task: Some(MailTask {
                remind_at: Some(1200),
                ..MailTask::default()
            }),
            ..MessageRecord::default()
        };
        db.set_message_record(second.id, &alarm).unwrap();
        let mut with_step = alarm.clone();
        with_step
            .task
            .as_mut()
            .unwrap()
            .steps
            .push(fluxmail_proto::TaskStep {
                title: "Early action".into(),
                remind_at: Some(1100),
                ..Default::default()
            });
        db.set_message_record(second.id, &with_step).unwrap();
        assert_eq!(db.next_task_reminder().unwrap(), Some((second.id, 1100)));
        db.set_message_record(second.id, &alarm).unwrap();
        // Fail after the first INSERT, where returning Ok(false) instead
        // of rolling back would leave two copies of the alarm.
        db.worker
            .run(|connection| {
                exec(
                    connection,
                    "CREATE TEMP TRIGGER fail_record_removal BEFORE DELETE ON message_records
                 BEGIN SELECT raise(ABORT, 'record write failed'); END",
                    vec![],
                )
            })
            .unwrap();
        assert!(
            db.replace_message_records(&[
                (first.id, empty.clone(), alarm.clone()),
                (second.id, alarm.clone(), empty.clone()),
            ])
            .is_err()
        );
        assert_eq!(db.message_record(first.id).unwrap(), Some(empty));
        assert_eq!(db.message_record(second.id).unwrap(), Some(alarm));
        assert_eq!(db.next_task_reminder().unwrap(), Some((second.id, 1200)));
    }

    #[test]
    fn monthly_pages_share_counts_until_either_connection_changes_a_receipt() {
        use fluxmail_proto::{
            Expense, ExpenseFilter, ExpenseStatus, OrganizerQuery, OrganizerView,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("receipts.sqlite");
        let mut db = SqliteStorage::open(&path).unwrap();
        let account = db
            .insert_account(&NewAccount {
                address: EmailAddress::parse("ada@example.org").unwrap(),
                display_name: String::new(),
            })
            .unwrap();
        let folder = db
            .create_local_mailbox(account.id, vec!["Work".into()], MailboxRole::Other)
            .unwrap();
        let inserted = db
            .insert_messages(
                folder.mailbox.id,
                [99, 100, 199, 200]
                    .into_iter()
                    .map(|date| NewMessage {
                        date,
                        subject: format!("Document {date}"),
                        ..Default::default()
                    })
                    .collect(),
            )
            .unwrap();
        let [previous, early, late, next] = inserted.added.as_slice() else {
            panic!("expected four messages");
        };
        let invoice = |number: &str| Expense {
            number: number.into(),
            hundredths: Some(100),
            currency: "CNY".into(),
            ..Default::default()
        };
        let record = |expense| MessageRecord {
            expense: Some(expense),
            ..Default::default()
        };
        db.set_message_record(previous.id, &record(invoice("A")))
            .unwrap();
        db.set_message_record(
            early.id,
            &record(Expense {
                additional: vec![invoice("B"), invoice("")],
                ..invoice("a")
            }),
        )
        .unwrap();
        db.set_message_record(late.id, &record(invoice("C")))
            .unwrap();
        db.set_message_record(next.id, &record(invoice("b")))
            .unwrap();
        let mut query = OrganizerQuery {
            account: Some(account.id),
            view: OrganizerView::Expenses(ExpenseFilter::All),
            dated: Some((100, 200)),
            text: String::new(),
            after: None,
            limit: 1,
        };
        let first = db.organizer(&query).unwrap();
        assert_eq!(first.rows, 2);
        assert_eq!(first.items.first().unwrap().message.id, late.id);
        assert!(first.expense_snapshot.is_some());
        query.after = first.next;
        let second = db.organizer(&query).unwrap();
        assert_eq!(second.expense_snapshot, first.expense_snapshot);
        let row = second.items.first().unwrap();
        assert_eq!(row.message.id, early.id);
        assert_eq!(row.expense_matches, 1);
        assert_eq!(row.additional_matches, vec![1, 0]);
        db.set_message_record(late.id, &record(invoice("A")))
            .unwrap();
        let edited = db.organizer(&query).unwrap();
        assert_ne!(edited.expense_snapshot, second.expense_snapshot);
        assert_eq!(edited.items.first().unwrap().expense_matches, 2);
        let mut writer = SqliteStorage::open(&path).unwrap();
        writer
            .set_message_record(
                previous.id,
                &record(Expense {
                    status: ExpenseStatus::Ignored,
                    ..invoice("a")
                }),
            )
            .unwrap();
        let updated = db.organizer(&query).unwrap();
        assert_ne!(updated.expense_snapshot, edited.expense_snapshot);
        assert_eq!(updated.items.first().unwrap().expense_matches, 1);
        assert_eq!(
            updated.items.first().unwrap().additional_matches,
            vec![1, 0]
        );
        let mut unrelated = writer.message_record(previous.id).unwrap().unwrap();
        unrelated.task = Some(MailTask {
            project: "Other".into(),
            ..Default::default()
        });
        writer.set_message_record(previous.id, &unrelated).unwrap();
        assert_eq!(db.organizer(&query).unwrap(), updated);
        writer
            .set_message_record(
                late.id,
                &record(Expense {
                    hundredths: Some(201),
                    ..invoice("A")
                }),
            )
            .unwrap();
        let changed = db.organizer(&query).unwrap();
        assert_eq!(changed.items, updated.items);
        assert_ne!(changed.expense_snapshot, updated.expense_snapshot);
        drop(db);
        let reopened = SqliteStorage::open(&path).unwrap();
        let fresh = reopened.organizer(&query).unwrap();
        assert_ne!(fresh.expense_snapshot, changed.expense_snapshot);
        assert_eq!(fresh.items, updated.items);
        query.after = None;
        query.dated = Some((200, 300));
        let other = reopened.organizer(&query).unwrap();
        assert_eq!(other.rows, 1);
        assert_eq!(other.items.first().unwrap().message.id, next.id);
        assert_eq!(other.items.first().unwrap().expense_matches, 1);
    }
}
