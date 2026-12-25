//! The local junk filter: an account's switch and message totals
//! (`junk_filters`), its token counts (`junk_tokens`) and how each message
//! was learned (`junk_trainings`). Learning a message takes back what it
//! added before, in the same transaction, so no count is ever taken twice.

use fluxmail_engine::{JunkModel, JunkTraining, StorageError, TokenCounts};
use fluxmail_proto::{AccountId, MessageId};
use sea_orm::{ConnectionTrait, DatabaseConnection};

use crate::convert::{decode, encode};
use crate::db::{CHUNK, column, exec, placeholders, query, write};

pub(crate) fn get(
    db: &impl ConnectionTrait,
    account: AccountId,
    tokens: &[String],
) -> Result<JunkModel, StorageError> {
    let mut model = JunkModel::default();
    let rows = query(
        db,
        "SELECT enabled, junk_messages, ham_messages FROM junk_filters WHERE account_id = ?",
        vec![account.get().into()],
    )?;
    if let Some(row) = rows.first() {
        model.enabled = column::<i64>(row, "enabled")? != 0;
        model.junk_messages = column(row, "junk_messages")?;
        model.ham_messages = column(row, "ham_messages")?;
    }
    for chunk in tokens.chunks(CHUNK - 1) {
        let mut values = vec![account.get().into()];
        values.extend(chunk.iter().map(|token| token.as_str().into()));
        let rows = query(
            db,
            &format!(
                "SELECT token, junk, ham FROM junk_tokens
                 WHERE account_id = ? AND token IN ({})",
                placeholders(chunk.len())
            ),
            values,
        )?;
        for row in &rows {
            model.tokens.insert(
                column(row, "token")?,
                TokenCounts {
                    junk: column(row, "junk")?,
                    ham: column(row, "ham")?,
                },
            );
        }
    }
    Ok(model)
}

pub(crate) fn set_enabled(
    db: &DatabaseConnection,
    account: AccountId,
    enabled: bool,
) -> Result<bool, StorageError> {
    write(db, |txn| {
        let known = query(
            txn,
            "SELECT 1 AS held FROM accounts WHERE id = ?",
            vec![account.get().into()],
        )?;
        if known.is_empty() {
            return Ok(false);
        }
        if get(txn, account, &[])?.enabled == enabled {
            return Ok(false);
        }
        exec(
            txn,
            "INSERT INTO junk_filters (account_id, enabled) VALUES (?, ?)
             ON CONFLICT (account_id) DO UPDATE SET enabled = excluded.enabled",
            vec![account.get().into(), enabled.into()],
        )?;
        Ok(true)
    })
}

pub(crate) fn training(
    db: &impl ConnectionTrait,
    message: MessageId,
) -> Result<Option<JunkTraining>, StorageError> {
    let rows = query(
        db,
        "SELECT junk, tokens FROM junk_trainings WHERE message_id = ?",
        vec![message.get().into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let tokens: String = column(row, "tokens")?;
    Ok(Some(JunkTraining {
        junk: column::<i64>(row, "junk")? != 0,
        tokens: decode(&tokens)?,
    }))
}

pub(crate) fn train(
    db: &DatabaseConnection,
    account: AccountId,
    message: MessageId,
    junk: bool,
    tokens: &[String],
) -> Result<bool, StorageError> {
    write(db, |txn| {
        let held = query(
            txn,
            "SELECT 1 AS held FROM messages AS m JOIN mailboxes AS b ON b.id = m.mailbox_id
             WHERE m.id = ? AND b.account_id = ?",
            vec![message.get().into(), account.get().into()],
        )?;
        if held.is_empty() {
            return Ok(false);
        }
        if let Some(earlier) = training(txn, message)? {
            forget(txn, account, &earlier)?;
        }
        learn(txn, account, junk, tokens)?;
        record(txn, message, junk, tokens)?;
        Ok(true)
    })
}

/// Puts back how the message was learned before; `None`: it was not.
pub(crate) fn restore(
    db: &DatabaseConnection,
    account: AccountId,
    message: MessageId,
    earlier: Option<&JunkTraining>,
) -> Result<bool, StorageError> {
    write(db, |txn| {
        let Some(current) = training(txn, message)? else {
            return Ok(false);
        };
        forget(txn, account, &current)?;
        if let Some(earlier) = earlier {
            learn(txn, account, earlier.junk, &earlier.tokens)?;
            record(txn, message, earlier.junk, &earlier.tokens)?;
        } else {
            exec(
                txn,
                "DELETE FROM junk_trainings WHERE message_id = ?",
                vec![message.get().into()],
            )?;
        }
        Ok(true)
    })
}

/// Keeps how the message was learned, in place of what was kept of it.
fn record(
    db: &impl ConnectionTrait,
    message: MessageId,
    junk: bool,
    tokens: &[String],
) -> Result<(), StorageError> {
    exec(
        db,
        "INSERT INTO junk_trainings (message_id, junk, tokens) VALUES (?, ?, ?)
         ON CONFLICT (message_id) DO UPDATE SET junk = excluded.junk, tokens = excluded.tokens",
        vec![message.get().into(), junk.into(), encode(&tokens)?.into()],
    )?;
    Ok(())
}

/// Counts one more message of the kind, and `tokens` in it.
fn learn(
    db: &impl ConnectionTrait,
    account: AccountId,
    junk: bool,
    tokens: &[String],
) -> Result<(), StorageError> {
    let (junk_messages, ham_messages) = if junk { (1, 0) } else { (0, 1) };
    exec(
        db,
        "INSERT INTO junk_filters (account_id, junk_messages, ham_messages) VALUES (?, ?, ?)
         ON CONFLICT (account_id) DO UPDATE SET
             junk_messages = junk_messages + excluded.junk_messages,
             ham_messages = ham_messages + excluded.ham_messages",
        vec![
            account.get().into(),
            junk_messages.into(),
            ham_messages.into(),
        ],
    )?;
    let row = if junk { "(?, ?, 1, 0)" } else { "(?, ?, 0, 1)" };
    for chunk in tokens.chunks(CHUNK / 2) {
        let mut values = Vec::with_capacity(chunk.len() * 2);
        for token in chunk {
            values.push(account.get().into());
            values.push(token.as_str().into());
        }
        exec(
            db,
            &format!(
                "INSERT INTO junk_tokens (account_id, token, junk, ham) VALUES {}
                 ON CONFLICT (account_id, token) DO UPDATE SET
                     junk = junk + excluded.junk, ham = ham + excluded.ham",
                vec![row; chunk.len()].join(",")
            ),
            values,
        )?;
    }
    Ok(())
}

/// Takes back what learning the message as `earlier` counted.
fn forget(
    db: &impl ConnectionTrait,
    account: AccountId,
    earlier: &JunkTraining,
) -> Result<(), StorageError> {
    let (junk, ham) = if earlier.junk { (1, 0) } else { (0, 1) };
    exec(
        db,
        "UPDATE junk_filters
         SET junk_messages = MAX(junk_messages - ?, 0), ham_messages = MAX(ham_messages - ?, 0)
         WHERE account_id = ?",
        vec![junk.into(), ham.into(), account.get().into()],
    )?;
    for chunk in earlier.tokens.chunks(CHUNK - 3) {
        let tokens: Vec<_> = chunk.iter().map(|token| token.as_str().into()).collect();
        let list = placeholders(chunk.len());
        let mut values = vec![junk.into(), ham.into(), account.get().into()];
        values.extend(tokens.iter().cloned());
        exec(
            db,
            &format!(
                "UPDATE junk_tokens SET junk = MAX(junk - ?, 0), ham = MAX(ham - ?, 0)
                 WHERE account_id = ? AND token IN ({list})"
            ),
            values,
        )?;
        let mut values = vec![account.get().into()];
        values.extend(tokens);
        exec(
            db,
            &format!(
                "DELETE FROM junk_tokens
                 WHERE account_id = ? AND junk = 0 AND ham = 0 AND token IN ({list})"
            ),
            values,
        )?;
    }
    Ok(())
}
