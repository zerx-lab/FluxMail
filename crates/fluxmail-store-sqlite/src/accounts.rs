//! Account operations of the [`Storage`](fluxmail_engine::Storage) impl.

use fluxmail_engine::StorageError;
use fluxmail_proto::{
    Account, AccountId, Identity, IdentityId, NewAccount, ServerSettings, SignaturePosition,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction,
    EntityTrait, QueryFilter, QueryOrder, Set,
};

use crate::convert::{self, Refused};
use crate::db::{backend, column, duplicate_or_backend, exec, query, write};
use crate::entity::{account, kept_mark};
use crate::parked;

pub(crate) fn list(db: &impl ConnectionTrait) -> Result<Vec<Account>, StorageError> {
    account::Entity::find()
        .order_by_asc(account::Column::Id)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(convert::account)
        .collect()
}

pub(crate) fn get(
    db: &impl ConnectionTrait,
    id: AccountId,
) -> Result<Option<Account>, StorageError> {
    account::Entity::find_by_id(id.get())
        .one(db)
        .map_err(backend)?
        .map(convert::account)
        .transpose()
}

pub(crate) fn insert(db: &impl ConnectionTrait, new: &NewAccount) -> Result<Account, StorageError> {
    let row = account::ActiveModel {
        display_name: Set(new.display_name.clone()),
        address: Set(new.address.as_str().to_owned()),
        ..Default::default()
    }
    .insert(db)
    .map_err(duplicate_or_backend)?;
    Ok(Account {
        id: AccountId::new(row.id),
        display_name: row.display_name,
        address: new.address.clone(),
        settings: None,
        sync_interval_secs: None,
    })
}

pub(crate) fn insert_with_identity(
    db: &DatabaseConnection,
    new: &NewAccount,
) -> Result<(Account, Identity), StorageError> {
    write(db, |txn| {
        let account = insert(txn, new)?;
        let identity = ensure_default_identity(txn, &account)?
            .ok_or_else(|| StorageError::backend(Refused("the initial identity was not stored")))?;
        Ok((account, identity))
    })
}

/// Replaces the settings; an account without identities gets its default
/// one, made of its display name and address.
pub(crate) fn set_settings(
    db: &DatabaseConnection,
    id: AccountId,
    settings: &ServerSettings,
) -> Result<Option<(Account, Option<Identity>)>, StorageError> {
    write(db, |txn| set_settings_in(txn, id, settings))
}

/// [`set_settings`], as a part of the transaction `txn`.
pub(crate) fn set_settings_in(
    txn: &DatabaseTransaction,
    id: AccountId,
    settings: &ServerSettings,
) -> Result<Option<(Account, Option<Identity>)>, StorageError> {
    // Another protocol does not open the JMAP mailbox. Its name, left behind,
    // would keep any other JMAP login from ever connecting.
    if !matches!(settings, ServerSettings::Jmap(_))
        && matches!(
            get(txn, id)?.and_then(|account| account.settings),
            Some(ServerSettings::Jmap(_))
        )
        && parked::opened(txn, id)?.is_some()
    {
        parked::park(txn, id)?;
    }
    let updated = account::Entity::update_many()
        .set(account::ActiveModel {
            settings: Set(Some(convert::encode(settings)?)),
            last_mail_sync: Set(None),
            ..Default::default()
        })
        .filter(account::Column::Id.eq(id.get()))
        .exec_with_returning(txn)
        .map_err(backend)?
        .into_iter()
        .next()
        .map(convert::account)
        .transpose()?;
    let Some(account) = updated else {
        return Ok(None);
    };
    let identity = ensure_default_identity(txn, &account)?;
    Ok(Some((account, identity)))
}

fn ensure_default_identity(
    db: &impl ConnectionTrait,
    account: &Account,
) -> Result<Option<Identity>, StorageError> {
    let Some(row) = query(
        db,
        "INSERT INTO identities (account_id, name, address, reply_to, signature, is_default)
         SELECT id, display_name, address, NULL, '', 1 FROM accounts
         WHERE id = ?1
           AND NOT EXISTS (SELECT 1 FROM identities WHERE account_id = ?1)
         RETURNING id",
        vec![account.id.get().into()],
    )?
    .into_iter()
    .next() else {
        return Ok(None);
    };
    Ok(Some(Identity {
        id: IdentityId::new(column(&row, "id")?),
        account: account.id,
        name: account.display_name.clone(),
        address: account.address.clone(),
        reply_to: None,
        signature: String::new(),
        signature_html: None,
        is_default: true,
        remote_id: None,
        signature_position: SignaturePosition::default(),
    }))
}

/// The next account may get the id again, so what no foreign key removes goes
/// in the same transaction: left behind, it would be that account's.
pub(crate) fn delete(db: &DatabaseConnection, id: AccountId) -> Result<bool, StorageError> {
    write(db, |txn| {
        let deleted = account::Entity::delete_by_id(id.get())
            .exec(txn)
            .map_err(backend)?;
        // Its messages went with it, and what the trigger kept of them.
        kept_mark::Entity::delete_many()
            .filter(kept_mark::Column::AccountId.eq(id.get()))
            .exec(txn)
            .map_err(backend)?;
        // Its invitation calendar, its events and their fired reminders,
        // whose ids are given out again too.
        for sql in [
            "DELETE FROM calendar_reminder_fires WHERE event_id IN \
             (SELECT e.id FROM calendar_events AS e \
              JOIN calendars AS c ON c.id = e.calendar_id WHERE c.account_id = ?)",
            "DELETE FROM calendar_events WHERE calendar_id IN \
             (SELECT id FROM calendars WHERE account_id = ?)",
            "DELETE FROM calendars WHERE account_id = ?",
            // A saved search names the account inside its JSON.
            "DELETE FROM saved_searches WHERE CASE WHEN json_valid(search) THEN \
             json_extract(search, '$.scope.type') = 'account' \
             AND json_extract(search, '$.scope.data') = ? END",
        ] {
            exec(txn, sql, vec![id.get().into()])?;
        }
        Ok(deleted.rows_affected > 0)
    })
}

pub(crate) fn set_display_name(
    db: &impl ConnectionTrait,
    id: AccountId,
    display_name: &str,
) -> Result<Option<Account>, StorageError> {
    account::Entity::update_many()
        .set(account::ActiveModel {
            display_name: Set(display_name.to_owned()),
            ..Default::default()
        })
        .filter(account::Column::Id.eq(id.get()))
        .exec_with_returning(db)
        .map_err(backend)?
        .into_iter()
        .next()
        .map(convert::account)
        .transpose()
}

pub(crate) fn record_sync(
    db: &impl ConnectionTrait,
    id: AccountId,
    at: i64,
) -> Result<(), StorageError> {
    crate::db::exec(
        db,
        "UPDATE accounts SET last_mail_sync = ? WHERE id = ? AND last_mail_sync IS NOT ?",
        vec![at.into(), id.get().into(), at.into()],
    )?;
    Ok(())
}

pub(crate) fn set_sync_interval(
    db: &impl ConnectionTrait,
    id: AccountId,
    interval_secs: Option<u32>,
) -> Result<Option<Account>, StorageError> {
    account::Entity::update_many()
        .set(account::ActiveModel {
            sync_interval_secs: Set(interval_secs.map(i64::from)),
            ..Default::default()
        })
        .filter(account::Column::Id.eq(id.get()))
        .exec_with_returning(db)
        .map_err(backend)?
        .into_iter()
        .next()
        .map(convert::account)
        .transpose()
}
