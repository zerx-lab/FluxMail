//! Pages of the messages a scope lists, all of them, the pinned ones or one
//! sender group's, and of what senders have in the folders of a role.

use fluxmail_engine::StorageError;
use fluxmail_proto::{
    CorrespondenceCursor, MailboxRole, MessageId, MessageScope, MessageSummary, ScopeCounts,
    ScopePick, SenderGrouping,
};
use sea_orm::ConnectionTrait;
use sea_orm::sea_query::Value;

use super::{count, ids_of, key_sql};
use crate::convert::{encode, role_text};
use crate::db::{column, query};
use crate::messages::summaries_in_order;
use crate::threads::scope_sql;
use crate::views;

/// The messages of `scope` that `pick` names, aliased `m`: what follows
/// `FROM`, with its values.
fn picked_sql(
    db: &impl ConnectionTrait,
    scope: MessageScope,
    pick: &ScopePick,
) -> Result<(String, Vec<Value>), StorageError> {
    let tag = match scope {
        MessageScope::View(view) => views::view_tag(db, view)?,
        _ => None,
    };
    let (join, condition, mut values) = scope_sql(scope, "m", tag.as_ref());
    let mut index = "";
    let also = match pick {
        ScopePick::All => String::new(),
        ScopePick::Pinned => {
            // Few messages are pinned: without the hint a page walks the
            // folder by date to find them.
            index = "INDEXED BY messages_marked";
            String::from("AND m.pinned = 1")
        }
        ScopePick::Group { by, key } => {
            let address = key_sql("m.sender_address");
            let within = *by == SenderGrouping::Domain && !key.is_empty() && !key.contains('@');
            // An address names a domain's group only when it has no domain.
            let whole = *by == SenderGrouping::Sender || !key.contains('@') || key.ends_with('@');
            let mut any = Vec::new();
            if whole {
                any.push(format!("{address} = ?"));
                values.push(key.clone().into());
            }
            if within {
                any.push(format!("substr({address}, -length(?)) = ?"));
                let suffix = format!("@{key}");
                values.push(suffix.clone().into());
                values.push(suffix.into());
            }
            if any.is_empty() {
                String::from("AND 0")
            } else {
                format!("AND ({})", any.join(" OR "))
            }
        }
    };
    Ok((
        format!("messages AS m {index} {join} WHERE {condition} {also}"),
        values,
    ))
}

/// The newest `limit` rows of `picked` after the cursor.
fn newest(
    db: &impl ConnectionTrait,
    picked: &str,
    mut values: Vec<Value>,
    after: Option<CorrespondenceCursor>,
    limit: u32,
) -> Result<Vec<MessageSummary>, StorageError> {
    let mut rest = "";
    if let Some(after) = after {
        rest = "AND (m.date, m.id) < (?, ?)";
        values.push(after.date.into());
        values.push(after.id.get().into());
    }
    values.push(i64::from(limit).into());
    let rows = query(
        db,
        &format!(
            "SELECT m.id AS id FROM {picked} {rest}
             ORDER BY m.date DESC, m.id DESC LIMIT ?"
        ),
        values,
    )?;
    summaries_in_order(db, &ids_of(&rows)?)
}

pub(crate) fn page(
    db: &impl ConnectionTrait,
    scope: MessageScope,
    pick: &ScopePick,
    after: Option<CorrespondenceCursor>,
    limit: u32,
) -> Result<Vec<MessageSummary>, StorageError> {
    let (picked, values) = picked_sql(db, scope, pick)?;
    newest(db, &picked, values, after, limit)
}

pub(crate) fn counts(
    db: &impl ConnectionTrait,
    scope: MessageScope,
    pick: &ScopePick,
) -> Result<ScopeCounts, StorageError> {
    let (picked, values) = picked_sql(db, scope, pick)?;
    let rows = query(
        db,
        &format!(
            "SELECT count(*) AS total, coalesce(sum(m.seen = 0), 0) AS unread,
                    max(m.id) AS highest
             FROM {picked}"
        ),
        values,
    )?;
    rows.first().map_or(Ok(ScopeCounts::default()), |row| {
        Ok(ScopeCounts {
            total: count(row, "total")?,
            unread: count(row, "unread")?,
            highest: column::<Option<i64>>(row, "highest")?.map(MessageId::new),
        })
    })
}

pub(crate) fn sender_copies(
    db: &impl ConnectionTrait,
    senders: &[String],
    role: MailboxRole,
    after: Option<CorrespondenceCursor>,
    limit: u32,
) -> Result<Vec<MessageSummary>, StorageError> {
    newest(
        db,
        "messages AS m JOIN mailboxes AS b ON b.id = m.mailbox_id
         WHERE b.role = ? AND m.draft = 0
           AND m.sender_address IN (SELECT value FROM json_each(?))",
        vec![role_text(role).into(), encode(&senders)?.into()],
        after,
        limit,
    )
}
