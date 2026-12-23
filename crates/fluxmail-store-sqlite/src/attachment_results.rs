//! Page the matching messages, then expand just those messages into MIME siblings.

use fluxmail_engine::StorageError;
use fluxmail_proto::{
    Attachment, AttachmentCategory, AttachmentFilter, AttachmentGroup, AttachmentLocation,
    AttachmentMatch, AttachmentOrder, AttachmentResults, MailboxRole, MessageId, PartId,
};
use sea_orm::{ConnectionTrait, DatabaseConnection, QueryResult, TransactionTrait, Value};

use crate::convert::{Refused, encode, role_text};
use crate::db::{backend, column, query};
use crate::messages::summaries_of;

pub(crate) fn attachment_results(
    db: &DatabaseConnection,
    filter: &AttachmentFilter,
    offset: u32,
    limit: u32,
) -> Result<AttachmentResults, StorageError> {
    // Keep the summaries and the versioned page in the same read snapshot.
    let tx = db.begin_with_options(Default::default()).map_err(backend)?;
    let rows = page(&tx, filter, offset, limit)?;
    let stats = rows
        .first()
        .ok_or_else(|| StorageError::backend(Refused("missing attachment revision")))?;
    let count = column::<i64>(stats, "group_count")?;
    let end = offset.saturating_add(limit);
    let mut result = AttachmentResults {
        total: u32::try_from(column::<i64>(stats, "total")?).unwrap_or(u32::MAX),
        incomplete: u32::try_from(column::<i64>(stats, "incomplete")?).unwrap_or(u32::MAX),
        revision: u64::try_from(column::<i64>(stats, "revision")?)
            .map_err(StorageError::backend)?,
        next: (end > offset && i64::from(end) < count).then_some(end),
        groups: Vec::new(),
    };
    // The stats row survives an empty page, including an offset past the end.
    if column::<Option<i64>>(stats, "message_id")?.is_some() {
        let mut ids = Vec::new();
        for row in &rows {
            let id = column::<i64>(row, "message_id")?;
            if ids.last() != Some(&id) {
                ids.push(id);
            }
        }
        let mut summaries = summaries_of(&tx, &ids)?;
        result.groups.reserve(ids.len());
        for row in &rows {
            let id = MessageId::new(column(row, "message_id")?);
            if let Some(message) = summaries.remove(&id) {
                result.groups.push(AttachmentMatch {
                    generation: u64::try_from(column::<i64>(row, "generation")?)
                        .map_err(StorageError::backend)?,
                    group: AttachmentGroup {
                        message,
                        attachments: Vec::new(),
                    },
                    matched: Vec::new(),
                    sent: column(row, "sent")?,
                });
            }
            let group = result
                .groups
                .last_mut()
                .filter(|g| g.group.message.id == id)
                .ok_or_else(|| StorageError::backend(Refused("missing attachment message")))?;
            let file = attachment(row)?;
            if column(row, "matched")? {
                group.matched.push(file.part.clone());
            }
            group.group.attachments.push(file);
        }
    }
    tx.commit().map_err(backend)?;
    Ok(result)
}

fn attachment(row: &QueryResult) -> Result<Attachment, StorageError> {
    let location = if column(row, "cached")? {
        AttachmentLocation::Cached
    } else if column(row, "local")? {
        AttachmentLocation::LocalMessage
    } else {
        AttachmentLocation::Remote
    };
    Ok(Attachment {
        part: PartId(column(row, "part")?),
        name: column(row, "name")?,
        mime_type: column(row, "mime_type")?,
        size: u64::try_from(column::<i64>(row, "size")?).map_err(StorageError::backend)?,
        content_id: column(row, "content_id")?,
        inline: column(row, "inline")?,
        location,
    })
}

fn page(
    db: &impl ConnectionTrait,
    filter: &AttachmentFilter,
    offset: u32,
    limit: u32,
) -> Result<Vec<QueryResult>, StorageError> {
    // Number the bindings so the same predicates can both select groups and
    // mark their matching files without duplicating the search text.
    let mut values = Vec::new();
    let mut bind = |value: Value| {
        values.push(value);
        format!("?{}", values.len())
    };
    let sent = bind(role_text(MailboxRole::Sent).into());
    let mut scope = String::from("i.eligible = 1 AND i.pending = 0");
    if let Some(account) = filter.account {
        scope.push_str(" AND i.account_id = ");
        scope.push_str(&bind(account.get().into()));
    }
    let mut criteria = String::new();
    if let Some((start, end)) = filter.dates {
        criteria.push_str(&format!(
            " AND i.date BETWEEN {} AND {}",
            bind(start.into()),
            bind(end.into())
        ));
    }
    if let Some(outgoing) = filter.sent {
        let op = if outgoing { "=" } else { "<>" };
        criteria.push_str(&format!(
            " AND EXISTS (SELECT 1 FROM messages m JOIN mailboxes b ON b.id = m.mailbox_id
                          WHERE m.id = i.message_id AND b.role {op} {sent})"
        ));
    }
    let mut matched = if filter.kind == AttachmentCategory::All {
        String::from("1")
    } else {
        format!("f.category = {}", bind(filter.kind.code().into()))
    };
    // Materialize terms once, avoiding SQLite's expression-depth and variable
    // limits. instr treats %, _, quotes and other punctuation literally.
    let mut terms = String::new();
    if !filter.query.trim().is_empty() {
        let lower = filter.query.to_lowercase();
        let words: Vec<_> = lower.split_whitespace().collect();
        terms = format!(
            "terms AS MATERIALIZED (SELECT value FROM json_each({})),",
            bind(encode(&words)?.into())
        );
        matched.push_str(
            " AND NOT EXISTS (SELECT 1 FROM terms t
            WHERE instr(f.search, t.value) = 0 AND instr(i.context, t.value) = 0)",
        );
    }
    let order = match filter.sort {
        AttachmentOrder::Newest => "p.date DESC, p.message_id DESC",
        AttachmentOrder::Oldest => "p.date, p.message_id",
        AttachmentOrder::Largest => "p.bytes DESC, p.date DESC, p.message_id DESC",
        AttachmentOrder::Smallest => "p.bytes, p.date DESC, p.message_id DESC",
    };
    // Only a size sort needs cache lookups outside the requested page.
    const CACHE: &str =
        "LEFT JOIN message_parts c ON c.message_id = f.message_id AND c.part = f.part";
    let (bytes, cache) = match filter.sort {
        AttachmentOrder::Largest | AttachmentOrder::Smallest => {
            ("SUM(COALESCE(length(c.data), f.size))", CACHE)
        }
        _ => ("0", ""),
    };
    let take = bind(i64::from(limit).into());
    let skip = bind(i64::from(offset).into());
    // Date order without a file predicate is the hot path. SQLite can inline
    // the CTE and walk the ready index in either direction; only the returned
    // groups need a join to individual files. Other orders share one aggregate
    // between the count and the page, including only matching sibling sizes.
    let hits = if filter.kind == AttachmentCategory::All
        && terms.is_empty()
        && matches!(
            filter.sort,
            AttachmentOrder::Newest | AttachmentOrder::Oldest
        ) {
        format!(
            "hits AS NOT MATERIALIZED (
                SELECT i.message_id, i.date, i.file_count AS files
                FROM attachment_index i
                WHERE {scope} AND i.file_count > 0{criteria}
            )"
        )
    } else {
        format!(
            "hits AS MATERIALIZED (
                SELECT i.message_id, i.date, COUNT(*) AS files, {bytes} AS bytes
                FROM attachment_files f JOIN attachment_index i ON i.message_id = f.message_id
                {cache}
                WHERE {scope}{criteria} AND {matched}
                GROUP BY f.message_id
            )"
        )
    };
    query(db, &format!(
        "WITH {terms} {hits},
         page AS (
             SELECT * FROM hits p ORDER BY {order} LIMIT {take} OFFSET {skip}
         ),
         stats AS (
             SELECT COUNT(*) AS group_count, COALESCE(SUM(files), 0) AS total FROM hits
         )
         SELECT stats.*, r.revision,
             (SELECT COUNT(*) FROM attachment_index i WHERE {scope} AND i.incomplete = 1) AS incomplete,
             p.message_id, i.generation, b.role = {sent} AS sent, ({matched}) AS matched,
             f.part, f.name, f.mime_type, f.content_id, f.inline, f.local,
             c.id IS NOT NULL AS cached, COALESCE(length(c.data), f.size) AS size
         FROM stats JOIN attachment_revision r ON r.id = 1
         LEFT JOIN page p ON TRUE
         LEFT JOIN attachment_index i ON i.message_id = p.message_id
         LEFT JOIN messages m ON m.id = p.message_id
         LEFT JOIN mailboxes b ON b.id = m.mailbox_id
         LEFT JOIN attachment_files f ON f.message_id = p.message_id
         {CACHE}
         ORDER BY {order}, f.ordinal"
    ), values)
}
