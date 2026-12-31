//! Search: SQLite's FTS5 over subject, sender, recipients and body text,
//! combined with column filters.
//!
//! The index also holds the names and media types of a message's files
//! (`attachments`, `media_types`), which the attachment criteria look in.
//!
//! `message_search` uses the trigram tokenizer, so a phrase query finds any
//! substring of three characters or more, case-insensitively and in any
//! script. A shorter criterion cannot be answered by trigrams: it is matched
//! as a substring of the ASCII-lowercased column instead, which is where the
//! "folds the case of ASCII letters only" rule of
//! [`Storage::search`](fluxmail_engine::Storage::search) comes from.

use fluxmail_engine::StorageError;
use fluxmail_proto::{
    Correspondence, CorrespondenceDirection, CorrespondenceStats, MessageId, MessageSummary,
    SearchCriteria, SearchScope,
};
use sea_orm::ConnectionTrait;
use sea_orm::sea_query::Value;

use crate::convert::{encode, role_text};
use crate::db::{column, query};
use crate::messages::{listed_copy_sql, summaries_in_order};
use crate::views;

/// A text criterion as search takes it: trimmed; `None` when it is not one.
fn needle(criterion: Option<&String>) -> Option<&str> {
    let text = criterion?.trim();
    (!text.is_empty()).then_some(text)
}

/// `needle` as an FTS5 phrase: quoted, quotes doubled.
fn phrase(needle: &str) -> String {
    format!("\"{}\"", needle.replace('"', "\"\""))
}

/// The columns of `message_search` a text criterion looks in.
const ALL: [&str; 4] = ["subject", "sender", "recipients", "body"];

/// What the text criteria become: FTS5 phrases for the long needles, and
/// substring tests for the short ones.
#[derive(Default)]
struct Text {
    /// One FTS5 query per criterion, joined by `AND`.
    matches: Vec<String>,
    /// SQL conditions with their values.
    scans: Vec<(String, Vec<Value>)>,
}

impl Text {
    /// Adds a criterion that looks in `columns`.
    fn add(&mut self, needle: &str, columns: &[&str]) {
        if needle.chars().nth(2).is_some() {
            let phrase = phrase(needle);
            // Without a filter a phrase would look in the file columns too.
            self.matches.push(if let [only] = columns {
                format!("({only} : {phrase})")
            } else {
                format!("({{{}}} : {phrase})", columns.join(" "))
            });
        } else {
            let fold = needle.bytes().any(|byte| byte.is_ascii_alphabetic());
            let lowered = needle.to_ascii_lowercase();
            let tests: Vec<String> = columns
                .iter()
                .map(|column| {
                    if fold {
                        format!("instr(lower(message_search.{column}), ?) > 0")
                    } else {
                        format!("instr(message_search.{column}, ?) > 0")
                    }
                })
                .collect();
            self.scans.push((
                format!("({})", tests.join(" OR ")),
                columns
                    .iter()
                    .map(|_| Value::from(lowered.as_str()))
                    .collect(),
            ));
        }
    }

    fn conditions(self) -> (Vec<String>, Vec<Value>) {
        let mut tests = Vec::new();
        let mut values = Vec::new();
        if !self.matches.is_empty() {
            tests.push("message_search MATCH ?".to_owned());
            values.push(self.matches.join(" AND ").into());
        }
        for (condition, scan_values) in self.scans {
            tests.push(condition);
            values.extend(scan_values);
        }
        (tests, values)
    }
}

/// Up to `limit` messages of `scope` that satisfy every criterion, newest
/// first, those after the message `after` (date and id) when it is given.
/// Across folders, one of the copies of a server message that satisfy them
/// stands for all, the same one on every page.
pub(crate) fn search(
    db: &impl ConnectionTrait,
    scope: SearchScope,
    criteria: &SearchCriteria,
    after: Option<(i64, MessageId)>,
    limit: u32,
) -> Result<Vec<MessageSummary>, StorageError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let ids = matching_ids(db, scope, criteria, after, i64::from(limit))?;
    summaries_in_order(db, &ids)
}

/// The ids of every message [`search`] would page through, newest first.
pub(crate) fn search_ids(
    db: &impl ConnectionTrait,
    scope: SearchScope,
    criteria: &SearchCriteria,
) -> Result<Vec<MessageId>, StorageError> {
    // To SQLite a negative limit is none.
    let ids = matching_ids(db, scope, criteria, None, -1)?;
    Ok(ids.into_iter().map(MessageId::new).collect())
}

fn matching_ids(
    db: &impl ConnectionTrait,
    scope: SearchScope,
    criteria: &SearchCriteria,
    after: Option<(i64, MessageId)>,
    limit: i64,
) -> Result<Vec<i64>, StorageError> {
    let across = matches!(scope, SearchScope::All | SearchScope::Account(_));
    let text = text_of(criteria, true);
    let indexed = !text.matches.is_empty();
    let (mut conditions, mut values) = text.conditions();
    let mut joins = String::new();

    let mut twin_text = None;
    if !conditions.is_empty() {
        joins.push_str(" JOIN message_search ON message_search.rowid = m.id");
        if across {
            let tests = conditions.join(" AND ");
            let predicate = if indexed {
                format!("+twin.id IN (SELECT rowid FROM message_search WHERE {tests})")
            } else {
                format!("EXISTS (SELECT 1 FROM message_search WHERE rowid = twin.id AND {tests})")
            };
            twin_text = Some((predicate, values.clone()));
        }
    }

    match scope {
        SearchScope::All => {}
        SearchScope::Account(account) => {
            joins.push_str(" JOIN mailboxes AS b ON b.id = m.mailbox_id");
            conditions.push("b.account_id = ?".to_owned());
            values.push(account.get().into());
        }
        SearchScope::Mailbox(mailbox) => {
            conditions.push("m.mailbox_id = ?".to_owned());
            values.push(mailbox.get().into());
        }
        SearchScope::Role(role) => {
            joins.push_str(" JOIN mailboxes AS b ON b.id = m.mailbox_id");
            conditions.push("b.role = ?".to_owned());
            values.push(role_text(role).into());
        }
    }
    if let Some((date, id)) = after {
        conditions.push("(m.date, m.id) < (?, ?)".to_owned());
        values.push(date.into());
        values.push(id.get().into());
    }
    let tag = criteria
        .tag
        .map(|id| {
            views::tag(db, id).map(|tag| {
                move |alias: &str| match &tag {
                    Some(tag) => views::tag_match_sql(alias, tag),
                    None => String::from("0"),
                }
            })
        })
        .transpose()?;
    let tag_sql = |alias: &str| tag.as_ref().map(|sql| sql(alias));
    column_conditions(criteria, "m", tag_sql("m"), &mut conditions, &mut values);
    if across {
        // The page's own bounds stay out of this: they would let another
        // copy stand in on the next page.
        let mut twin = Vec::new();
        if let Some((condition, params)) = twin_text {
            twin.push(condition);
            values.extend(params);
        }
        column_conditions(criteria, "twin", tag_sql("twin"), &mut twin, &mut values);
        if twin.is_empty() {
            twin.push(String::from("1"));
        }
        conditions.push(views::listed_matching_copy_sql("m", &twin.join(" AND ")));
    }
    let filter = if conditions.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", conditions.join(" AND "))
    };
    values.push(limit.into());

    let rows = query(
        db,
        &format!(
            "SELECT m.id AS id FROM messages AS m{joins}{filter}
             ORDER BY m.date DESC, m.id DESC LIMIT ?"
        ),
        values,
    )?;
    let mut ids = Vec::with_capacity(rows.len());
    for row in &rows {
        ids.push(column::<i64>(row, "id")?);
    }
    Ok(ids)
}

/// Adds the criteria on the columns of the message aliased `alias`, with
/// their values in the order of the conditions. `tag` is the condition of
/// the tag criterion, when there is one.
fn column_conditions(
    criteria: &SearchCriteria,
    alias: &str,
    tag: Option<String>,
    conditions: &mut Vec<String>,
    values: &mut Vec<Value>,
) {
    if let Some(since) = criteria.since {
        conditions.push(format!("{alias}.date >= ?"));
        values.push(since.into());
    }
    if let Some(before) = criteria.before {
        conditions.push(format!("{alias}.date < ?"));
        values.push(before.into());
    }
    // A message whose server tells no save date counts by its date.
    if let Some(since) = criteria.saved_since {
        conditions.push(format!("COALESCE({alias}.saved_at, {alias}.date) >= ?"));
        values.push(since.into());
    }
    if let Some(before) = criteria.saved_before {
        conditions.push(format!("COALESCE({alias}.saved_at, {alias}.date) < ?"));
        values.push(before.into());
    }
    if let Some(unread) = criteria.unread {
        conditions.push(format!("{alias}.seen <> ?"));
        values.push(unread.into());
    }
    if let Some(flagged) = criteria.flagged {
        conditions.push(format!("{alias}.flagged = ?"));
        values.push(flagged.into());
    }
    if let Some(wanted) = criteria.has_attachments {
        conditions.push(format!("{alias}.has_attachments = ?"));
        values.push(wanted.into());
    }
    if let Some(wanted) = criteria.local_original {
        // Apply before the anti-join chooses a representative for a
        // multi-label message. The newest copy may only have a preview.
        let op = if wanted { "EXISTS" } else { "NOT EXISTS" };
        conditions.push(format!(
            "{op} (SELECT 1 FROM message_bodies AS body WHERE body.message_id = {alias}.id)"
        ));
    }
    if let Some(keyword) = &criteria.keyword {
        conditions.push(format!(
            "EXISTS (SELECT 1 FROM json_each({alias}.keywords) AS k WHERE lower(k.value) = ?)"
        ));
        values.push(keyword.to_ascii_lowercase().into());
    }
    conditions.extend(tag);
}

/// Compare the address property of each stored person before applying the
/// page limit. The full-text index mixes names and addresses into one field.
pub(crate) fn correspondence(
    db: &impl ConnectionTrait,
    request: &Correspondence,
    limit: u32,
) -> Result<Vec<MessageSummary>, StorageError> {
    const SENDER: &str = "m.sender_address IN (SELECT address FROM addresses)";
    const TO: &str = "EXISTS (
        SELECT 1 FROM json_each(m.recipients) AS recipient
        WHERE json_extract(recipient.value, '$.address') COLLATE NOCASE IN (SELECT address FROM addresses)
    )";
    const CC: &str = "EXISTS (
        SELECT 1 FROM json_each(m.cc) AS recipient
        WHERE json_extract(recipient.value, '$.address') COLLATE NOCASE IN (SELECT address FROM addresses)
    )";

    let addresses: Vec<_> = request
        .addresses
        .iter()
        .map(|address| address.trim())
        .filter(|address| !address.is_empty())
        .collect();
    if addresses.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let matching = match request.direction {
        CorrespondenceDirection::All => format!("{SENDER} OR {TO} OR {CC}"),
        CorrespondenceDirection::From => SENDER.to_owned(),
        CorrespondenceDirection::To => format!("{TO} OR {CC}"),
    };
    let mut values = vec![encode(&addresses)?.into()];
    let mut scope = String::new();
    if let Some(account) = request.account {
        scope.push_str(" AND m.mailbox_id IN (SELECT id FROM mailboxes WHERE account_id = ?)");
        values.push(account.get().into());
    }
    if let Some(thread) = request.exclude_thread {
        scope.push_str(" AND m.thread != ?");
        values.push(thread.get().into());
    }
    let cursor = if let Some(after) = request.after {
        values.push(after.date.into());
        values.push(after.id.get().into());
        " AND (m.date, m.id) < (?, ?)"
    } else {
        ""
    };
    values.push(i64::from(limit).into());
    let listed = listed_copy_sql("m");
    let rows = query(
        db,
        &format!(
            "WITH addresses(address) AS MATERIALIZED (SELECT value FROM json_each(?))
             SELECT m.id AS id FROM messages AS m WHERE m.draft = 0{scope}{cursor} AND ({matching})
               AND {listed}
             ORDER BY m.date DESC, m.id DESC LIMIT ?"
        ),
        values,
    )?;
    let ids = rows
        .iter()
        .map(|row| column::<i64>(row, "id"))
        .collect::<Result<Vec<_>, _>>()?;
    summaries_in_order(db, &ids)
}

/// One pass over the messages for every person: the sender is found by the
/// `messages_by_sender_date` index, recipients by comparing each stored
/// address, ASCII-lowercased, with the lowercased addresses asked for.
pub(crate) fn correspondence_stats(
    db: &impl ConnectionTrait,
    people: &[Vec<String>],
) -> Result<Vec<CorrespondenceStats>, StorageError> {
    let mut stats = vec![CorrespondenceStats::default(); people.len()];
    let lowered: Vec<Vec<String>> = people
        .iter()
        .map(|addresses| {
            addresses
                .iter()
                .map(|address| address.trim().to_ascii_lowercase())
                .filter(|address| !address.is_empty())
                .collect()
        })
        .collect();
    if lowered.iter().all(Vec::is_empty) {
        return Ok(stats);
    }
    let listed = listed_copy_sql("m");
    let rows = query(
        db,
        &format!(
            "WITH people(person, address) AS MATERIALIZED (
                 SELECT CAST(p.key AS INTEGER), a.value
                 FROM json_each(?) AS p, json_each(p.value) AS a
             ),
             hits(person, id) AS (
                 SELECT people.person, m.id FROM people
                 JOIN messages AS m ON m.sender_address = people.address
                 WHERE m.draft = 0
                 UNION
                 SELECT people.person, m.id FROM messages AS m, json_each(m.recipients) AS r
                 JOIN people ON people.address = lower(json_extract(r.value, '$.address'))
                 WHERE m.draft = 0
                 UNION
                 SELECT people.person, m.id FROM messages AS m, json_each(m.cc) AS r
                 JOIN people ON people.address = lower(json_extract(r.value, '$.address'))
                 WHERE m.draft = 0
             )
             SELECT hits.person AS person, COUNT(*) AS messages, MAX(m.date) AS last
             FROM hits JOIN messages AS m ON m.id = hits.id
             WHERE {listed}
             GROUP BY hits.person"
        ),
        vec![encode(&lowered)?.into()],
    )?;
    for row in &rows {
        let person = usize::try_from(column::<i64>(row, "person")?).ok();
        if let Some(slot) = person.and_then(|person| stats.get_mut(person)) {
            *slot = CorrespondenceStats {
                messages: u32::try_from(column::<i64>(row, "messages")?).unwrap_or(u32::MAX),
                last: column::<Option<i64>>(row, "last")?,
            };
        }
    }
    Ok(stats)
}

/// The text criteria of `criteria`, as the index and the scans take them.
/// The criteria on file names and types count with `files` only: a snippet
/// excerpts the subject or the body, never a file name.
fn text_of(criteria: &SearchCriteria, files: bool) -> Text {
    let mut text = Text::default();
    if let Some(needle) = needle(criteria.text.as_ref()) {
        text.add(needle, &ALL);
    }
    if let Some(needle) = needle(criteria.from.as_ref()) {
        text.add(needle, &["sender"]);
    }
    if let Some(needle) = needle(criteria.to.as_ref()) {
        text.add(needle, &["recipients"]);
    }
    if let Some(needle) = needle(criteria.subject.as_ref()) {
        text.add(needle, &["subject"]);
    }
    if let Some(needle) = needle(criteria.body.as_ref()) {
        text.add(needle, &["body"]);
    }
    if files {
        if let Some(needle) = needle(criteria.attachment_name.as_ref()) {
            text.add(needle, &["attachments"]);
        }
        if let Some(needle) = needle(criteria.attachment_type.as_ref()) {
            text.add(needle, &["media_types"]);
        }
    }
    text
}

/// What FTS5's `snippet()` wraps a match in: private-use characters, so that
/// the text between them can be escaped before they become tags.
const MARK_OPEN: &str = "\u{E000}";
const MARK_CLOSE: &str = "\u{E001}";
/// Tokens in an excerpt, the most FTS5 allows. The trigram index makes a
/// token one character, so this is about 66 characters of context.
const EXCERPT_TOKENS: i64 = 64;

/// An excerpt of each of the stored messages `ids` that the index matches
/// for the text criteria, best-matching column first. Criteria too short
/// for the trigram index (under three characters) are not marked.
pub(crate) fn snippets(
    db: &impl ConnectionTrait,
    criteria: &SearchCriteria,
    ids: &[MessageId],
) -> Result<Vec<(MessageId, String)>, StorageError> {
    let text = text_of(criteria, false);
    if text.matches.is_empty() || ids.is_empty() {
        return Ok(Vec::new());
    }
    let marks = vec!["?"; ids.len()].join(", ");
    let mut values: Vec<Value> = vec![
        MARK_OPEN.into(),
        MARK_CLOSE.into(),
        EXCERPT_TOKENS.into(),
        text.matches.join(" AND ").into(),
    ];
    values.extend(ids.iter().map(|id| Value::from(id.get())));
    let rows = query(
        db,
        &format!(
            "SELECT rowid AS id, snippet(message_search, -1, ?, ?, '…', ?) AS excerpt
             FROM message_search WHERE message_search MATCH ? AND rowid IN ({marks})"
        ),
        values,
    )?;
    let mut found = Vec::with_capacity(rows.len());
    for row in &rows {
        found.push((
            MessageId::new(column::<i64>(row, "id")?),
            mark_up(&column::<String>(row, "excerpt")?),
        ));
    }
    Ok(found)
}

/// `excerpt` with `&`, `<` and `>` escaped and the match markers turned into
/// `<mark>` tags.
fn mark_up(excerpt: &str) -> String {
    let mut out = String::with_capacity(excerpt.len() + 16);
    for ch in excerpt.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\u{E000}' => out.push_str("<mark>"),
            '\u{E001}' => out.push_str("</mark>"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::mark_up;

    #[test]
    fn markers_become_tags_after_the_text_is_escaped() {
        assert_eq!(
            mark_up("a <b> \u{E000}x & y\u{E001} done"),
            "a &lt;b&gt; <mark>x &amp; y</mark> done"
        );
    }
}
