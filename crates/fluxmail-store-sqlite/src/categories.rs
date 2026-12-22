//! `messages.category`: the part of a split inbox a message belongs to, kept
//! so that a category is counted and paged by index.
//!
//! The engine's classifier ([`Traits`]) alone decides it, from the message's
//! keywords, Focused Inbox tab, sender, list id and unsubscribe hint. Only the
//! first two of a stored message ever change, and what writes them calls
//! [`refile`]. No setting and no decision about a sender takes part. The rules
//! are part of the build: changing them takes a schema step that has
//! [`backfill`] sort all messages again.

use fluxmail_engine::StorageError;
use fluxmail_engine::category::Traits;
use fluxmail_proto::MailCategory;
use rusqlite::Connection;
use sea_orm::ConnectionTrait;
use sea_orm::sea_query::Value;

use crate::convert::decode;
use crate::db::{CHUNK, column, exec, id_values, placeholders, query};

/// What `messages.category` says before a message is sorted.
const UNSORTED: MailCategory = MailCategory::Primary;

/// How the database spells a [`MailCategory`].
pub(crate) fn category_text(category: MailCategory) -> &'static str {
    match category {
        MailCategory::Primary => "primary",
        MailCategory::Social => "social",
        MailCategory::Promotions => "promotions",
        MailCategory::Updates => "updates",
        MailCategory::Forums => "forums",
    }
}

/// Sorts the messages again after their keywords or their Focused Inbox tab
/// changed.
pub(crate) fn refile(db: &impl ConnectionTrait, ids: &[i64]) -> Result<(), StorageError> {
    for chunk in ids.chunks(CHUNK) {
        let rows = query(
            db,
            &format!(
                "SELECT id, category, keywords, sender_address, focused, list_id,
                        unsubscribe_hint IS NOT NULL AS unsubscribes
                 FROM messages WHERE id IN ({})",
                placeholders(chunk.len())
            ),
            id_values(chunk),
        )?;
        for row in &rows {
            let keywords: Vec<String> = decode(&column::<String>(row, "keywords")?)?;
            let address: Option<String> = column(row, "sender_address")?;
            let list_id: Option<String> = column(row, "list_id")?;
            let category = category_text(
                Traits {
                    keywords: &keywords,
                    address: address.as_deref(),
                    focused: column(row, "focused")?,
                    unsubscribes: column(row, "unsubscribes")?,
                    list_id: list_id.as_deref(),
                }
                .category(),
            );
            if column::<String>(row, "category")? != category {
                exec(
                    db,
                    "UPDATE messages SET category = ? WHERE id = ?",
                    vec![Value::from(category), column::<i64>(row, "id")?.into()],
                )?;
            }
        }
    }
    Ok(())
}

/// Sorts every stored message. Keywords that cannot be read count as none: a
/// damaged row must not keep the database from opening.
pub(crate) fn backfill(db: &Connection) -> rusqlite::Result<()> {
    let mut select = db.prepare(
        "SELECT id, keywords, sender_address, focused, list_id, unsubscribe_hint IS NOT NULL
         FROM messages",
    )?;
    let mut sorted = Vec::new();
    let mut rows = select.query([])?;
    while let Some(row) = rows.next()? {
        let keywords: Vec<String> =
            serde_json::from_str(row.get_ref(1)?.as_str()?).unwrap_or_default();
        let category = Traits {
            keywords: &keywords,
            address: row.get_ref(2)?.as_str_or_null()?,
            focused: row.get(3)?,
            unsubscribes: row.get(5)?,
            list_id: row.get_ref(4)?.as_str_or_null()?,
        }
        .category();
        if category != UNSORTED {
            sorted.push((row.get::<_, i64>(0)?, category));
        }
    }
    let mut update = db.prepare("UPDATE messages SET category = ?1 WHERE id = ?2")?;
    for (id, category) in sorted {
        update.execute(rusqlite::params![category_text(category), id])?;
    }
    Ok(())
}
