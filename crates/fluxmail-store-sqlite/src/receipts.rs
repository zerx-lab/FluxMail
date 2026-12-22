//! Which requests for a read receipt are answered. The answer is kept by
//! what names the message (its Message-ID, sender and date in its account),
//! as [`crate::marks`] names one: it holds for every copy, and for a message
//! that comes back under another id.

use fluxmail_engine::StorageError;
use fluxmail_proto::MessageId;
use sea_orm::ConnectionTrait;

use crate::db::{exec, query};
use crate::entity::message_link;
use crate::marks::key_sql;

/// Selects the key of the message whose id is bound.
fn key_of_message() -> String {
    format!(
        "SELECT b.account_id AS account_id,
             coalesce((SELECT min(l.link) FROM message_links AS l
                       WHERE l.message_id = m.id AND l.kind = {own}), '') AS link,
             {sender} AS sender, m.date AS date
         FROM messages AS m JOIN mailboxes AS b ON b.id = m.mailbox_id
         WHERE m.id = ?",
        own = message_link::OWN,
        sender = key_sql("m.sender_address"),
    )
}

pub(crate) fn answered(db: &impl ConnectionTrait, id: MessageId) -> Result<bool, StorageError> {
    let rows = query(
        db,
        &format!(
            "SELECT 1 AS found FROM answered_receipts
             WHERE (account_id, link, sender, date) IN ({})",
            key_of_message()
        ),
        vec![id.get().into()],
    )?;
    Ok(!rows.is_empty())
}

pub(crate) fn set_answered(
    db: &impl ConnectionTrait,
    id: MessageId,
    answered: bool,
) -> Result<(), StorageError> {
    let key = key_of_message();
    let sql = if answered {
        format!("INSERT OR IGNORE INTO answered_receipts (account_id, link, sender, date) {key}")
    } else {
        format!("DELETE FROM answered_receipts WHERE (account_id, link, sender, date) IN ({key})")
    };
    exec(db, &sql, vec![id.get().into()])?;
    Ok(())
}
