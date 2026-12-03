//! What the engine runs itself for an account whose server has no rules:
//! its rules and automatic reply (`local_rules`), whom the automatic reply
//! went to (`vacation_replies`), and what the account does with read
//! receipts (`receipt_policies`).

use fluxmail_engine::{LocalRules, StorageError};
use fluxmail_proto::{AccountId, ReceiptPolicy};
use sea_orm::{ConnectionTrait, DatabaseConnection};

use crate::convert::{Unrecognized, decode, encode};
use crate::db::{column, exec, query, write};

/// How long a reply record is kept: a year, more than any reply's days.
const KEEP_SECONDS: i64 = 31_536_000;
/// How long a seen message id is kept: thirty days, as long as a `duplicate`
/// condition remembers.
const KEEP_IDS_SECONDS: i64 = 2_592_000;

fn account_exists(db: &impl ConnectionTrait, account: AccountId) -> Result<bool, StorageError> {
    Ok(!query(
        db,
        "SELECT 1 AS held FROM accounts WHERE id = ?",
        vec![account.get().into()],
    )?
    .is_empty())
}

pub(crate) fn get(
    db: &impl ConnectionTrait,
    account: AccountId,
) -> Result<LocalRules, StorageError> {
    let rows = query(
        db,
        "SELECT rules, vacation FROM local_rules WHERE account_id = ?",
        vec![account.get().into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(LocalRules::default());
    };
    let rules: String = column(row, "rules")?;
    let vacation: String = column(row, "vacation")?;
    Ok(LocalRules {
        rules: decode(&rules)?,
        vacation: decode(&vacation)?,
    })
}

pub(crate) fn set(
    db: &DatabaseConnection,
    account: AccountId,
    rules: &LocalRules,
) -> Result<bool, StorageError> {
    let (rules, vacation) = (encode(&rules.rules)?, encode(&rules.vacation)?);
    write(db, |txn| {
        if !account_exists(txn, account)? {
            return Ok(false);
        }
        exec(
            txn,
            "INSERT INTO local_rules (account_id, rules, vacation) VALUES (?, ?, ?)
             ON CONFLICT (account_id) DO UPDATE SET
                 rules = excluded.rules, vacation = excluded.vacation",
            vec![account.get().into(), rules.into(), vacation.into()],
        )?;
        Ok(true)
    })
}

pub(crate) fn reply_sent(
    db: &impl ConnectionTrait,
    account: AccountId,
    sender: &str,
) -> Result<Option<i64>, StorageError> {
    let rows = query(
        db,
        "SELECT replied_at FROM vacation_replies WHERE account_id = ? AND sender = ?",
        vec![account.get().into(), sender.to_lowercase().into()],
    )?;
    rows.first()
        .map(|row| column::<i64>(row, "replied_at"))
        .transpose()
}

pub(crate) fn record_reply(
    db: &DatabaseConnection,
    account: AccountId,
    sender: &str,
    at: i64,
) -> Result<(), StorageError> {
    write(db, |txn| {
        exec(
            txn,
            "DELETE FROM vacation_replies WHERE account_id = ? AND replied_at < ?",
            vec![account.get().into(), at.saturating_sub(KEEP_SECONDS).into()],
        )?;
        exec(
            txn,
            "INSERT INTO vacation_replies (account_id, sender, replied_at) VALUES (?, ?, ?)
             ON CONFLICT (account_id, sender) DO UPDATE SET replied_at = excluded.replied_at",
            vec![
                account.get().into(),
                sender.to_lowercase().into(),
                at.into(),
            ],
        )?;
        Ok(())
    })
}

pub(crate) fn clear_replies(
    db: &DatabaseConnection,
    account: AccountId,
) -> Result<(), StorageError> {
    write(db, |txn| {
        exec(
            txn,
            "DELETE FROM vacation_replies WHERE account_id = ?",
            vec![account.get().into()],
        )?;
        Ok(())
    })
}

pub(crate) fn policy(
    db: &impl ConnectionTrait,
    account: AccountId,
) -> Result<ReceiptPolicy, StorageError> {
    let rows = query(
        db,
        "SELECT policy FROM receipt_policies WHERE account_id = ?",
        vec![account.get().into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(ReceiptPolicy::default());
    };
    let text: String = column(row, "policy")?;
    match text.as_str() {
        "never" => Ok(ReceiptPolicy::Never),
        "ask" => Ok(ReceiptPolicy::Ask),
        "always" => Ok(ReceiptPolicy::Always),
        value => Err(StorageError::backend(Unrecognized {
            what: "receipt policy",
            value: value.to_owned(),
        })),
    }
}

pub(crate) fn set_policy(
    db: &DatabaseConnection,
    account: AccountId,
    policy: ReceiptPolicy,
) -> Result<bool, StorageError> {
    let text = match policy {
        ReceiptPolicy::Never => "never",
        ReceiptPolicy::Ask => "ask",
        ReceiptPolicy::Always => "always",
    };
    write(db, |txn| {
        if !account_exists(txn, account)? {
            return Ok(false);
        }
        exec(
            txn,
            "INSERT INTO receipt_policies (account_id, policy) VALUES (?, ?)
             ON CONFLICT (account_id) DO UPDATE SET policy = excluded.policy",
            vec![account.get().into(), text.into()],
        )?;
        Ok(true)
    })
}

pub(crate) fn duplicate_seen(
    db: &impl ConnectionTrait,
    account: AccountId,
    key: &str,
) -> Result<Option<i64>, StorageError> {
    let rows = query(
        db,
        "SELECT seen_at FROM duplicate_ids WHERE account_id = ? AND id = ?",
        vec![account.get().into(), key.into()],
    )?;
    rows.first()
        .map(|row| column::<i64>(row, "seen_at"))
        .transpose()
}

pub(crate) fn record_duplicate(
    db: &DatabaseConnection,
    account: AccountId,
    key: &str,
    at: i64,
) -> Result<(), StorageError> {
    write(db, |txn| {
        exec(
            txn,
            "DELETE FROM duplicate_ids WHERE account_id = ? AND seen_at < ?",
            vec![
                account.get().into(),
                at.saturating_sub(KEEP_IDS_SECONDS).into(),
            ],
        )?;
        exec(
            txn,
            "INSERT INTO duplicate_ids (account_id, id, seen_at) VALUES (?, ?, ?)
             ON CONFLICT (account_id, id) DO UPDATE SET seen_at = excluded.seen_at",
            vec![account.get().into(), key.into(), at.into()],
        )?;
        Ok(())
    })
}
