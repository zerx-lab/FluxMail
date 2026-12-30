//! An invitation calendar belongs to the actual JMAP mailbox. Moving it in
//! place keeps event ids, organizer evidence, snoozes and notification tokens
//! together even when both mailboxes receive the exact same invitation.

use fluxmail_engine::StorageError;
use fluxmail_proto::AccountId;
use sea_orm::ConnectionTrait;

use crate::db::{column, exec, query};

pub(crate) fn opened(
    db: &impl ConnectionTrait,
    account: AccountId,
) -> Result<Option<String>, StorageError> {
    query(
        db,
        "SELECT opened_mailbox FROM accounts WHERE id = ?",
        vec![account.get().into()],
    )?
    .first()
    .map(|row| column(row, "opened_mailbox"))
    .transpose()
    .map(Option::flatten)
}

/// Called in the same transaction as switching server folders. Never guess
/// which mailbox an unlabelled calendar belonged to.
pub(super) fn park(
    db: &impl ConnectionTrait,
    account: AccountId,
    previous: Option<&str>,
) -> Result<bool, StorageError> {
    let id = account.get();
    let previous = previous.filter(|name| !name.is_empty());
    if query(
        db,
        "SELECT 1 WHERE EXISTS (SELECT 1 FROM calendars WHERE account_id = ?1
              AND kind = 'invitations' AND parking = 0)
           OR EXISTS (SELECT 1 FROM invitations WHERE account_id = ?1 AND parking = 0)",
        vec![id.into()],
    )?
    .is_empty()
    {
        return Ok(false);
    }
    if let Some(name) = previous {
        super::calendar_sources::park(db, account, name)?;
    }
    // An older snapshot with a colliding name must not be merged by UID.
    exec(
        db,
        "UPDATE calendar_parking SET opened = NULL WHERE account_id = ? AND opened = ?",
        vec![id.into(), previous.map(str::to_owned).into()],
    )?;
    let slots = query(
        db,
        "INSERT INTO calendar_parking (account_id, opened) VALUES (?, ?) RETURNING id",
        vec![id.into(), previous.map(str::to_owned).into()],
    )?;
    let slot: i64 = column(
        slots.first().ok_or_else(|| {
            StorageError::backend(std::io::Error::other("missing calendar parking id"))
        })?,
        "id",
    )?;
    for sql in [
        "UPDATE calendars SET parking = ? WHERE account_id = ? AND parking = 0 AND kind = 'invitations'",
        "UPDATE invitations SET parking = ? WHERE account_id = ? AND parking = 0",
    ] {
        exec(db, sql, vec![slot.into(), id.into()])?;
    }
    Ok(true)
}

pub(super) fn restore(
    db: &impl ConnectionTrait,
    account: AccountId,
    opened: &str,
) -> Result<bool, StorageError> {
    if opened.is_empty() {
        return Ok(false);
    }
    let id = account.get();
    // Query::Calendars can create an empty invitations calendar before a
    // server reveals its preferred mailbox. Replace only that empty calendar,
    // never active events or a reply that was recorded in the meantime.
    let rows = query(
        db,
        "SELECT id FROM calendar_parking WHERE account_id = ?1 AND opened = ?2
           AND NOT EXISTS (SELECT 1 FROM invitations WHERE account_id = ?1 AND parking = 0)
           AND NOT EXISTS (SELECT 1 FROM calendars c JOIN calendar_events e ON e.calendar_id = c.id
               WHERE c.account_id = ?1 AND c.parking = 0 AND c.kind = 'invitations')",
        vec![id.into(), opened.into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(false);
    };
    let slot: i64 = column(row, "id")?;
    exec(
        db,
        "DELETE FROM calendars WHERE account_id = ? AND parking = 0 AND kind = 'invitations'",
        vec![id.into()],
    )?;
    for sql in [
        "UPDATE calendars SET parking = 0 WHERE account_id = ? AND parking = ?",
        "UPDATE invitations SET parking = 0 WHERE account_id = ? AND parking = ?",
    ] {
        exec(db, sql, vec![id.into(), slot.into()])?;
    }
    exec(
        db,
        "DELETE FROM calendar_parking WHERE id = ?",
        vec![slot.into()],
    )?;
    Ok(true)
}
