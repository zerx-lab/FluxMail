//! Page the matching messages, then expand just those messages into MIME siblings.

use fluxmail_engine::StorageError;
use fluxmail_proto::{
    Attachment, AttachmentCategory, AttachmentFilter, AttachmentGroup, AttachmentLocation,
    AttachmentMatch, AttachmentOrder, AttachmentResults, MailboxRole, MessageId, PartId,
};
use sea_orm::{DatabaseConnection, QueryResult, TransactionTrait, Value};

use crate::convert::{Refused, encode, role_text};
use crate::db::{backend, column, query};
use crate::messages::summaries_of;

#[cfg(test)]
mod benchmark;

pub(crate) fn attachment_results(
    db: &DatabaseConnection,
    filter: &AttachmentFilter,
    offset: u32,
    limit: u32,
    only: Option<MessageId>,
) -> Result<AttachmentResults, StorageError> {
    // Keep the summaries and the versioned page in the same read snapshot.
    let tx = db.begin_with_options(Default::default()).map_err(backend)?;
    let (sql, values) = page_statement(filter, offset, limit, only)?;
    let rows = query(&tx, &sql, values)?;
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
                    retained: Vec::new(),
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
            if column(row, "retained")? {
                group.retained.push(file.part.clone());
            }
            group.group.attachments.push(file);
        }
    }
    tx.commit().map_err(backend)?;
    Ok(result)
}

pub(crate) fn attachment(row: &QueryResult) -> Result<Attachment, StorageError> {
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

fn page_statement(
    filter: &AttachmentFilter,
    offset: u32,
    limit: u32,
    only: Option<MessageId>,
) -> Result<(String, Vec<Value>), StorageError> {
    // Number the bindings so the same predicates can both select groups and
    // mark their matching files without duplicating the search text.
    let mut values = Vec::new();
    let mut bind = |value: Value| {
        values.push(value);
        format!("?{}", values.len())
    };
    let sent = bind(role_text(MailboxRole::Sent).into());
    let mut scope = String::from("i.eligible = 1 AND i.pending = 0");
    if let Some(message) = only {
        scope.push_str(" AND i.message_id = ");
        scope.push_str(&bind(message.get().into()));
    }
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
    if filter.from.is_some() || filter.to.is_some() {
        criteria.push_str(
            " AND EXISTS (SELECT 1 FROM attachment_contacts a WHERE a.message_id = i.message_id",
        );
        for (field, needle) in [("sender", &filter.from), ("recipients", &filter.to)] {
            if let Some(needle) = needle {
                let pattern = bind(needle.to_lowercase().into());
                criteria.push_str(&format!(" AND instr(a.{field}, {pattern}) > 0"));
            }
        }
        criteria.push(')');
    }
    let mut matched = String::new();
    if filter.kind != AttachmentCategory::All {
        matched.push_str(&format!(
            " AND f.category = {}",
            bind(filter.kind.code().into())
        ));
    }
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
    if let Some(extension) = &filter.extension {
        // Match a literal suffix, including the separator. Compare bytes so
        // embedded NULs cannot truncate a filename to a different extension.
        let suffix = bind(format!(".{}", extension.to_lowercase()).into_bytes().into());
        matched.push_str(&format!(
            " AND substr(CAST(f.search AS BLOB), -length({suffix})) = {suffix}"
        ));
    }
    const SIZE: &str = "COALESCE(length(c.data), f.size)";
    let mut needs_cache = filter.local_only;
    if let Some(min) = filter.min_size.filter(|&min| min > 0) {
        if let Ok(min) = i64::try_from(min) {
            needs_cache = true;
            matched.push_str(&format!(" AND {SIZE} >= {}", bind(min.into())));
        } else {
            // Both indexed and cached sizes are non-negative SQLite integers.
            matched.push_str(" AND 0");
        }
    }
    if let Some(max) = filter.max_size.and_then(|n| i64::try_from(n).ok()) {
        needs_cache = true;
        matched.push_str(&format!(" AND {SIZE} <= {}", bind(max.into())));
    }
    if filter.local_only {
        matched.push_str(" AND (f.local = 1 OR c.id IS NOT NULL)");
    }
    // Start at the bounded history, but left-join it when expanding a page:
    // an unused sibling must remain visible without becoming a match.
    // Uses only change a list of recent files. Both clocks only go forward,
    // so their sum never names an earlier state.
    let uses = if filter.recent { "r.recent" } else { "0" };
    let (files, history, rank, order) = if filter.recent {
        matched.push_str(" AND h.sequence IS NOT NULL");
        (
            "attachment_recent h CROSS JOIN attachment_files f
                 ON f.message_id = h.message_id AND f.part = h.part",
            "LEFT JOIN attachment_recent h ON h.message_id = f.message_id AND h.part = f.part",
            ", MAX(h.sequence) AS last_used",
            "p.last_used DESC, p.message_id DESC",
        )
    } else {
        let (rank, order) = match filter.sort {
            AttachmentOrder::Newest => ("", "p.date DESC, p.message_id DESC"),
            AttachmentOrder::Oldest => ("", "p.date, p.message_id"),
            AttachmentOrder::Largest | AttachmentOrder::Smallest => {
                needs_cache = true;
                let order = if filter.sort == AttachmentOrder::Largest {
                    "p.bytes DESC, p.date DESC, p.message_id DESC"
                } else {
                    "p.bytes, p.date DESC, p.message_id DESC"
                };
                (", SUM(COALESCE(length(c.data), f.size)) AS bytes", order)
            }
        };
        ("attachment_files f", "", rank, order)
    };
    let page_cache = crate::attachment_usage::cache_join();
    let cache = if needs_cache { page_cache.as_str() } else { "" };
    let take = bind(i64::from(limit).into());
    let skip = bind(i64::from(offset).into());
    // Date order without a file predicate is the hot path. SQLite can inline
    // the CTE and walk the ready index in either direction; only the returned
    // groups need a join to individual files. Other orders share one aggregate
    // between the count and the page, including only matching sibling sizes.
    let hits = if matched.is_empty() && rank.is_empty() {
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
                SELECT i.message_id, i.date, COUNT(*) AS files{rank}
                FROM {files} JOIN attachment_index i ON i.message_id = f.message_id
                {cache}
                WHERE {scope}{criteria}{matched}
                GROUP BY f.message_id
            )"
        )
    };
    let sql = format!(
        "WITH {terms} {hits},
         page AS (
             SELECT * FROM hits p ORDER BY {order} LIMIT {take} OFFSET {skip}
         ),
         stats AS (
             SELECT COUNT(*) AS group_count, COALESCE(SUM(files), 0) AS total FROM hits
         )
         SELECT stats.*, r.revision + {uses} AS revision,
             (SELECT COUNT(*) FROM attachment_index i WHERE {scope} AND i.incomplete = 1) AS incomplete,
             p.message_id, i.generation, b.role = {sent} AS sent, (1{matched}) AS matched,
             f.part, f.name, f.mime_type, f.content_id, f.inline, f.local,
             c.id IS NOT NULL AS cached, {SIZE} AS size, pin.message_id IS NOT NULL AS retained
         FROM stats JOIN attachment_revision r ON r.id = 1
         LEFT JOIN page p ON TRUE
         LEFT JOIN attachment_index i ON i.message_id = p.message_id
         LEFT JOIN messages m ON m.id = p.message_id
         LEFT JOIN mailboxes b ON b.id = m.mailbox_id
         LEFT JOIN attachment_files f ON f.message_id = p.message_id
         {page_cache}
         {history}
         LEFT JOIN attachment_pins pin ON pin.message_id = c.message_id AND pin.part = c.part
         ORDER BY {order}, f.ordinal"
    );
    Ok((sql, values))
}
