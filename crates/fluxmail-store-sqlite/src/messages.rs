//! Message operations of the [`Storage`](fluxmail_engine::Storage) impl.
//!
//! List queries select message and mailbox columns only: raw bodies sit in
//! `message_bodies` and are read by the `bodies` module alone.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::RangeInclusive;

use fluxmail_engine::category::Traits;
use fluxmail_engine::threading::subject_key;
use fluxmail_engine::{
    DirtyMessage, FlagEdits, Inserted, MessageLocation, MessageRef, NewMessage, ObjectRef,
    StorageError, ThreadLinks, Uid,
};
use fluxmail_proto::{
    AccountId, FollowUp, GmailView, MailboxId, MailboxRole, MessageFlags, MessageId, MessageScope,
    MessageSummary,
};
use sea_orm::sea_query::{Expr, ExprTrait, Query};
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DatabaseTransaction, EntityTrait,
    FromQueryResult, JoinType, QueryFilter, QueryOrder, QuerySelect, QueryTrait, RelationTrait,
    Select, Set,
};

use crate::categories::{category_text, refile};
use crate::convert::{
    NoSuchMailbox, SummaryRow, decode, encode, flags, follow_up_of, keywords_text, people_text,
    priority_code, role_text, sensitivity_code,
};
use crate::db::{CHUNK, backend, column, exec, id_values, placeholders, query, write};
use crate::entity::{mailbox, message, message_body, message_link};
use crate::threads::Subject;
use crate::uids;
use crate::views;

pub(crate) fn pending_accounts(
    db: &impl ConnectionTrait,
    ids: &[i64],
) -> Result<Vec<AccountId>, StorageError> {
    query(
        db,
        "SELECT DISTINCT b.account_id FROM messages m JOIN mailboxes b ON b.id = m.mailbox_id
         WHERE m.id IN (SELECT value FROM json_each(?1)) AND m.pending = 1
         ORDER BY b.account_id",
        vec![encode(&ids)?.into()],
    )?
    .iter()
    .map(|row| Ok(AccountId::new(column(row, "account_id")?)))
    .collect()
}

/// The original header identifiers without downloading a message.
pub(crate) fn links(
    db: &impl ConnectionTrait,
    id: MessageId,
) -> Result<Option<ThreadLinks>, StorageError> {
    use message_link::Column;

    let mut links = ThreadLinks::default();
    let rows = message_link::Entity::find()
        .select_only()
        .columns([Column::Kind, Column::Link])
        .filter(Column::MessageId.eq(id.get()))
        .filter(Column::Kind.ne(message_link::REFERENCED))
        .into_tuple::<(i64, String)>()
        .all(db)
        .map_err(backend)?;
    if rows.is_empty()
        && message::Entity::find_by_id(id.get())
            .select_only()
            .column(message::Column::Id)
            .into_tuple::<i64>()
            .one(db)
            .map_err(backend)?
            .is_none()
    {
        return Ok(None);
    }
    for (kind, value) in rows {
        match kind {
            message_link::OWN => links.message_id = Some(value),
            message_link::SERVER_THREAD => links.server_thread = Some(value),
            message_link::ORDERED_HEADERS => {
                (links.in_reply_to, links.references) = decode(&value)?;
            }
            _ => {}
        }
    }
    Ok(Some(links))
}

/// The small indexed set can include indirect References. The ordered
/// headers disambiguate those from a direct reply without reading bodies.
pub(crate) fn direct_replies(
    db: &impl ConnectionTrait,
    account: AccountId,
    original: &str,
) -> Result<Vec<MessageId>, StorageError> {
    let candidates = query(
        db,
        "SELECT refs.message_id AS id, headers.link AS fields
         FROM message_links AS refs JOIN message_links AS headers
         ON headers.message_id=refs.message_id AND headers.kind=?
         WHERE refs.account_id=? AND refs.link=? AND refs.kind=?",
        vec![
            message_link::ORDERED_HEADERS.into(),
            account.get().into(),
            original.to_owned().into(),
            message_link::REFERENCED.into(),
        ],
    )?;
    let mut matches = Vec::new();
    for candidate in candidates {
        let fields: String = column(&candidate, "fields")?;
        let (parents, _): (Vec<String>, Vec<String>) = decode(&fields)?;
        if parents.iter().any(|parent| parent == original) {
            matches.push(MessageId::new(column(&candidate, "id")?));
        }
    }
    Ok(matches)
}

/// Asks which messages of a mailbox have one of `n` Message-IDs: bound to
/// the mailbox, the ids, then the mailbox again. `message_links_by_link`
/// finds the few messages with such an id; the folder's others are not read.
fn by_message_id_sql(n: usize) -> String {
    format!(
        "SELECT l.link AS link, m.id AS id
         FROM message_links AS l JOIN messages AS m ON m.id = l.message_id
         WHERE l.account_id = (SELECT account_id FROM mailboxes WHERE id = ?)
           AND l.link IN ({}) AND l.kind = {} AND m.mailbox_id = ?",
        placeholders(n),
        message_link::OWN
    )
}

/// The messages in the mailbox that have one of `ids` as their Message-ID.
pub(crate) fn by_message_id(
    db: &impl ConnectionTrait,
    mailbox: MailboxId,
    ids: &[String],
) -> Result<std::collections::HashMap<String, Vec<MessageId>>, StorageError> {
    let mut found = std::collections::HashMap::<String, Vec<MessageId>>::new();
    for chunk in ids.chunks(CHUNK) {
        let mut values: Vec<sea_orm::Value> = Vec::with_capacity(chunk.len() + 2);
        values.push(mailbox.get().into());
        values.extend(chunk.iter().map(|id| id.as_str().into()));
        values.push(mailbox.get().into());
        for row in &query(db, &by_message_id_sql(chunk.len()), values)? {
            found
                .entry(column(row, "link")?)
                .or_default()
                .push(MessageId::new(column(row, "id")?));
        }
    }
    Ok(found)
}

/// The columns of a list row: the message's and its mailbox's account.
pub(crate) fn summary_select() -> Select<message::Entity> {
    use message::Column;

    message::Entity::find()
        .select_only()
        .columns([
            Column::Id,
            Column::MailboxId,
            Column::Thread,
            Column::Subject,
            Column::Sender,
            Column::Recipients,
            Column::Cc,
            Column::Date,
            Column::Seen,
            Column::Flagged,
            Column::Answered,
            Column::Draft,
            Column::Forwarded,
            Column::Keywords,
            Column::Tags,
            Column::Size,
            Column::HasAttachments,
            Column::Preview,
            Column::SnoozedUntil,
            Column::ReturnedAt,
            Column::Focused,
            Column::Priority,
            Column::Sensitivity,
            Column::ListId,
            Column::UnsubscribeHint,
            Column::FollowUpDue,
            Column::FollowUpDone,
            Column::Pinned,
            Column::SetAside,
            Column::Muted,
        ])
        .column_as(
            Expr::cust("CASE WHEN mailboxes.role = 'inbox' THEN messages.screening ELSE 0 END"),
            "screening",
        )
        .column(mailbox::Column::AccountId)
        .join(JoinType::InnerJoin, message::Relation::Mailbox.def())
}

fn summaries(rows: Vec<SummaryRow>) -> Result<Vec<MessageSummary>, StorageError> {
    rows.into_iter().map(SummaryRow::into_summary).collect()
}

/// The messages with these ids, as stored, by id; ids that do not exist are
/// absent.
pub(crate) fn summaries_of(
    db: &impl ConnectionTrait,
    ids: &[i64],
) -> Result<HashMap<MessageId, MessageSummary>, StorageError> {
    let mut found = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(CHUNK) {
        let rows = summary_select()
            .filter(message::Column::Id.is_in(chunk.iter().copied()))
            .into_model::<SummaryRow>()
            .all(db)
            .map_err(backend)?;
        for summary in summaries(rows)? {
            found.insert(summary.id, summary);
        }
    }
    Ok(found)
}

/// [`summaries_of`] in the order of `ids`, once per mention, skipping those
/// that do not exist.
pub(crate) fn summaries_in_order(
    db: &impl ConnectionTrait,
    ids: &[i64],
) -> Result<Vec<MessageSummary>, StorageError> {
    // Insertions and bulk updates typically arrive in strictly increasing
    // id order. Let SQLite return that order without hashing and deep-cloning
    // every summary. Repeated or unordered ids still need the general path.
    if ids.is_sorted_by(|a, b| a < b) {
        let mut found = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(CHUNK) {
            let rows = summary_select()
                .filter(message::Column::Id.is_in(chunk.iter().copied()))
                .order_by_asc(message::Column::Id)
                .into_model::<SummaryRow>()
                .all(db)
                .map_err(backend)?;
            for row in rows {
                found.push(row.into_summary()?);
            }
        }
        return Ok(found);
    }
    let found = summaries_of(db, ids)?;
    Ok(ids
        .iter()
        .filter_map(|id| found.get(&MessageId::new(*id)).cloned())
        .collect())
}

/// The view predicate shared by message and thread lists. The outer aliases
/// name the All Mail message and its mailbox.
pub(crate) fn gmail_view_sql(view: GmailView, message: &str, mailbox: &str) -> String {
    let keyword = match view {
        GmailView::Archive => {
            // A cached copy in a system folder is evidence of membership.
            // Use the account's mailbox key and (mailbox_id, remote_id) index.
            return format!(
                "{message}.draft = 0 AND NOT EXISTS (
                     SELECT 1 FROM mailboxes AS labels
                     JOIN messages AS copies ON copies.mailbox_id = labels.id
                     WHERE labels.account_id = {mailbox}.account_id
                       AND labels.role IN ('inbox', 'sent', 'drafts', 'junk', 'trash')
                       AND copies.remote_id = {message}.remote_id
                 )"
            );
        }
        GmailView::Starred => return format!("{message}.flagged = 1"),
        GmailView::Important => "IMPORTANT",
        GmailView::Personal => "CATEGORY_PERSONAL",
        GmailView::Social => "CATEGORY_SOCIAL",
        GmailView::Promotions => "CATEGORY_PROMOTIONS",
        GmailView::Updates => "CATEGORY_UPDATES",
        GmailView::Forums => "CATEGORY_FORUMS",
    };
    format!("EXISTS (SELECT 1 FROM json_each({message}.keywords) AS k WHERE k.value = '{keyword}')")
}

/// The page query: messages of `scope` sorting after `cursor`, a message's
/// `(date, id)`, newest first.
///
/// The cursor is compared as a row value, so the page is an index range scan
/// in order: `messages_by_mailbox_date` for a folder or Gmail view,
/// `messages_by_date` for a role.
#[cfg(test)]
pub(crate) fn page_query(
    scope: MessageScope,
    cursor: Option<(i64, i64)>,
    limit: u32,
) -> Select<message::Entity> {
    page_query_with_tag(scope, None, cursor, limit)
}

/// Like [`page_query`], with the named tag's row for a [`MailView::Tag`]
/// scope (its name is needed by the SQL).
pub(crate) fn page_query_with_tag(
    scope: MessageScope,
    tag: Option<&fluxmail_proto::Tag>,
    cursor: Option<(i64, i64)>,
    limit: u32,
) -> Select<message::Entity> {
    newest_first(scope_query(scope, tag), cursor, limit)
}

/// The summaries of every message of `scope`, unordered, with the named
/// tag's row for a [`MailView::Tag`] scope.
fn scope_query(scope: MessageScope, tag: Option<&fluxmail_proto::Tag>) -> Select<message::Entity> {
    use message::Column;

    match scope {
        MessageScope::Mailbox(mailbox) => summary_select()
            .filter(Column::MailboxId.eq(mailbox.get()))
            .filter(Column::SnoozedUntil.is_null())
            .filter(Expr::cust(views::listed_here_sql("messages"))),
        MessageScope::Role(role) => summary_select()
            .filter(mailbox::Column::Role.eq(role_text(role)))
            .filter(Column::SnoozedUntil.is_null())
            .filter(Expr::cust(views::listed_here_sql("messages"))),
        MessageScope::Gmail { all, view } => summary_select()
            .filter(Column::MailboxId.eq(all.get()))
            .filter(mailbox::Column::Role.eq(role_text(MailboxRole::All)))
            .filter(mailbox::Column::Local.eq(false))
            .filter(Column::SnoozedUntil.is_null())
            .filter(Expr::cust(gmail_view_sql(view, "messages", "mailboxes")))
            .filter(Expr::cust(views::not_withheld_sql("messages"))),
        MessageScope::View(view) => {
            summary_select().filter(Expr::cust(views::view_sql(view, "messages", tag)))
        }
    }
}

/// The ids of the unread messages of `scope`, those [`page`] lists, by id
/// ascending.
pub(crate) fn unread_ids(
    db: &impl ConnectionTrait,
    scope: MessageScope,
) -> Result<Vec<MessageId>, StorageError> {
    use message::Column;

    let tag = match scope {
        MessageScope::View(view) => views::view_tag(db, view)?,
        _ => None,
    };
    let ids = scope_query(scope, tag.as_ref())
        .select_only()
        .column(Column::Id)
        .filter(Column::Seen.eq(false))
        .order_by_asc(Column::Id)
        .into_tuple::<i64>()
        .all(db)
        .map_err(backend)?;
    Ok(ids.into_iter().map(MessageId::new).collect())
}

/// SQL true when the messages aliased `a` and `b`, of one account, are
/// copies of one server message: the same `remote_id`, or without one the
/// same `email_id`.
pub(crate) fn same_server_message_sql(a: &str, b: &str) -> String {
    format!(
        "({a}.remote_id = {b}.remote_id \
         OR {a}.remote_id IS NULL AND {b}.remote_id IS NULL AND {a}.email_id = {b}.email_id)"
    )
}

/// SQL true when the message aliased `message` is the copy that stands for
/// its server message in lists across folders: no other copy of it in its
/// account ranks before it, a copy outside All Mail before one in it, then
/// the lower id. The `messages_by_remote` and `messages_by_email_id`
/// indexes answer the lookup.
pub(crate) fn listed_copy_sql(message: &str) -> String {
    let all = role_text(MailboxRole::All);
    let same = same_server_message_sql("twin", message);
    format!(
        "({message}.remote_id IS NULL AND {message}.email_id IS NULL OR NOT EXISTS (
             SELECT 1 FROM mailboxes AS home
             JOIN mailboxes AS twin_box ON twin_box.account_id = home.account_id
             JOIN messages AS twin ON twin.mailbox_id = twin_box.id
             WHERE home.id = {message}.mailbox_id
               AND twin.draft = {message}.draft
               AND {same}
               AND (twin_box.role = '{all}', twin.id) < (home.role = '{all}', {message}.id)
         ))"
    )
}

pub(crate) fn thread_page(
    db: &impl ConnectionTrait,
    id: fluxmail_proto::ThreadId,
    exclude: MessageId,
    after: Option<(i64, MessageId)>,
    limit: u32,
) -> Result<Vec<MessageSummary>, StorageError> {
    // The open message's other copies are the open message too.
    let same = same_server_message_sql("open", "messages");
    let query = summary_select()
        .filter(message::Column::Thread.eq(id.get()))
        .filter(message::Column::Id.ne(exclude.get()))
        .filter(Expr::cust_with_values(
            format!(
                "NOT EXISTS (
                     SELECT 1 FROM messages AS open
                     JOIN mailboxes AS open_box ON open_box.id = open.mailbox_id
                     JOIN mailboxes AS here ON here.id = messages.mailbox_id
                     WHERE open.id = ? AND here.account_id = open_box.account_id AND {same}
                 )"
            ),
            [exclude.get()],
        ))
        .filter(Expr::cust(listed_copy_sql("messages")));
    let cursor = after.map(|(date, id)| (date, id.get()));
    let rows = newest_first(query, cursor, limit)
        .into_model::<SummaryRow>()
        .all(db)
        .map_err(backend)?;
    summaries(rows)
}

fn newest_first(
    mut query: Select<message::Entity>,
    cursor: Option<(i64, i64)>,
    limit: u32,
) -> Select<message::Entity> {
    use message::Column;

    if let Some((date, id)) = cursor {
        query = query.filter(
            Expr::tuple([Column::Date.into_expr(), Column::Id.into_expr()])
                .lt(Expr::tuple([Expr::val(date), Expr::val(id)])),
        );
    }
    query
        .order_by_desc(Column::Date)
        .order_by_desc(Column::Id)
        .limit(u64::from(limit))
}

/// The `(date, id)` of a message: where a page after it starts.
pub(crate) fn cursor_of(
    db: &impl ConnectionTrait,
    id: MessageId,
) -> Result<Option<(i64, i64)>, StorageError> {
    use message::Column;

    message::Entity::find_by_id(id.get())
        .select_only()
        .columns([Column::Date, Column::Id])
        .into_tuple::<(i64, i64)>()
        .one(db)
        .map_err(backend)
}

/// Up to `limit` messages of `account` with id greater than `after`, oldest
/// first, leaving out drafts and junk, trash, scheduled and memo folders.
pub(crate) fn contact_mail(
    db: &impl ConnectionTrait,
    account: AccountId,
    after: MessageId,
    limit: u32,
) -> Result<Vec<MessageSummary>, StorageError> {
    use message::Column;

    if limit == 0 {
        return Ok(Vec::new());
    }
    let rows = summary_select()
        .filter(mailbox::Column::AccountId.eq(account.get()))
        .filter(Column::Id.gt(after.get()))
        .filter(Column::Draft.eq(false))
        .filter(mailbox::Column::Role.ne(role_text(MailboxRole::Junk)))
        .filter(mailbox::Column::Role.ne(role_text(MailboxRole::Trash)))
        .filter(mailbox::Column::Role.ne(role_text(MailboxRole::Drafts)))
        .filter(mailbox::Column::Role.ne(role_text(MailboxRole::Scheduled)))
        .filter(mailbox::Column::Role.ne(role_text(MailboxRole::Memos)))
        .order_by_asc(Column::Id)
        .limit(u64::from(limit))
        .into_model::<SummaryRow>()
        .all(db)
        .map_err(backend)?;
    summaries(rows)
}

/// Up to `limit` messages of `scope`, newest first, after `before`. A
/// `before` that does not exist yields none.
pub(crate) fn page(
    db: &impl ConnectionTrait,
    scope: MessageScope,
    before: Option<MessageId>,
    limit: u32,
) -> Result<Vec<MessageSummary>, StorageError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let cursor = match before {
        None => None,
        Some(before) => match cursor_of(db, before)? {
            Some(cursor) => Some(cursor),
            None => return Ok(Vec::new()),
        },
    };
    let tag = match scope {
        MessageScope::View(view) => views::view_tag(db, view)?,
        _ => None,
    };
    let rows = page_query_with_tag(scope, tag.as_ref(), cursor, limit)
        .into_model::<SummaryRow>()
        .all(db)
        .map_err(backend)?;
    summaries(rows)
}

/// A stored message as sync compares it with the server.
#[derive(Debug, FromQueryResult)]
struct RefRow {
    id: i64,
    uid: u32,
    remote_id: Option<String>,
    email_id: Option<String>,
    seen: bool,
    flagged: bool,
    answered: bool,
    draft: bool,
    forwarded: bool,
    keywords: String,
    size: u32,
    has_attachments: Option<bool>,
    focused: Option<bool>,
    follow_up_due: Option<i64>,
    follow_up_done: Option<i64>,
    dirty: bool,
}

impl RefRow {
    fn into_ref(self) -> Result<MessageRef, StorageError> {
        Ok(MessageRef {
            id: MessageId::new(self.id),
            uid: self.uid,
            remote_id: self.remote_id,
            email_id: self.email_id,
            flags: flags(
                self.seen,
                self.flagged,
                self.answered,
                self.draft,
                self.forwarded,
            ),
            keywords: decode(&self.keywords)?,
            size: self.size,
            has_attachments: self.has_attachments,
            focused: self.focused,
            follow_up: follow_up_of(self.follow_up_due, self.follow_up_done),
            dirty: self.dirty,
        })
    }
}

/// The mailbox's settled messages: pending ones have no place on the server
/// yet.
fn ref_select(mailbox: MailboxId) -> Select<message::Entity> {
    use message::Column;

    message::Entity::find()
        .select_only()
        .columns([
            Column::Id,
            Column::Uid,
            Column::RemoteId,
            Column::EmailId,
            Column::Seen,
            Column::Flagged,
            Column::Answered,
            Column::Draft,
            Column::Forwarded,
            Column::Keywords,
            Column::Size,
            Column::HasAttachments,
            Column::Focused,
            Column::FollowUpDue,
            Column::FollowUpDone,
            Column::Dirty,
        ])
        .filter(Column::MailboxId.eq(mailbox.get()))
        .filter(Column::Pending.eq(false))
}

/// The sync lookups by uid are ranges of the `(mailbox_id, uid)` key, read
/// in the key's order: the first from its top end, the second from `uids`.
pub(crate) fn newest_refs_query(mailbox: MailboxId, limit: u32) -> Select<message::Entity> {
    ref_select(mailbox)
        .order_by_desc(message::Column::Uid)
        .limit(u64::from(limit))
}

pub(crate) fn refs_in_query(
    mailbox: MailboxId,
    uids: &RangeInclusive<Uid>,
) -> Select<message::Entity> {
    ref_select(mailbox)
        .filter(message::Column::Uid.between(*uids.start(), *uids.end()))
        .order_by_asc(message::Column::Uid)
}

fn refs(rows: Vec<RefRow>) -> Result<Vec<MessageRef>, StorageError> {
    rows.into_iter().map(RefRow::into_ref).collect()
}

/// The mailbox's `limit` highest-uid messages, uid ascending.
pub(crate) fn newest_refs(
    db: &impl ConnectionTrait,
    mailbox: MailboxId,
    limit: u32,
) -> Result<Vec<MessageRef>, StorageError> {
    let mut rows = newest_refs_query(mailbox, limit)
        .into_model::<RefRow>()
        .all(db)
        .map_err(backend)?;
    rows.reverse();
    refs(rows)
}

/// The mailbox's messages with uids in `uids`, uid ascending.
pub(crate) fn refs_in(
    db: &impl ConnectionTrait,
    mailbox: MailboxId,
    uids: &RangeInclusive<Uid>,
) -> Result<Vec<MessageRef>, StorageError> {
    let rows = refs_in_query(mailbox, uids)
        .into_model::<RefRow>()
        .all(db)
        .map_err(backend)?;
    refs(rows)
}

/// The query of the mailbox's messages named by `remote_ids`, which the
/// partial unique index `messages_by_remote` answers.
pub(crate) fn refs_by_remote_query(
    mailbox: MailboxId,
    remote_ids: &[String],
) -> Select<message::Entity> {
    ref_select(mailbox).filter(message::Column::RemoteId.is_in(remote_ids.iter().cloned()))
}

/// The mailbox's messages named by `remote_ids`, uid ascending.
pub(crate) fn refs_by_remote(
    db: &impl ConnectionTrait,
    mailbox: MailboxId,
    remote_ids: &[String],
) -> Result<Vec<MessageRef>, StorageError> {
    let mut found = Vec::new();
    for chunk in remote_ids.chunks(CHUNK) {
        let rows = refs_by_remote_query(mailbox, chunk)
            .into_model::<RefRow>()
            .all(db)
            .map_err(backend)?;
        found.extend(refs(rows)?);
    }
    found.sort_by_key(|message| message.uid);
    Ok(found)
}

/// The account's settled messages that have one of `email_ids` as their
/// object id.
pub(crate) fn refs_by_email_id(
    db: &impl ConnectionTrait,
    account: AccountId,
    email_ids: &[String],
) -> Result<Vec<ObjectRef>, StorageError> {
    use message::Column;

    let mut found = Vec::new();
    for chunk in email_ids.chunks(CHUNK) {
        let rows = message::Entity::find()
            .select_only()
            .columns([Column::Id, Column::MailboxId, Column::EmailId])
            .join(JoinType::InnerJoin, message::Relation::Mailbox.def())
            .filter(mailbox::Column::AccountId.eq(account.get()))
            .filter(Column::Pending.eq(false))
            .filter(Column::EmailId.is_in(chunk.iter().cloned()))
            .into_tuple::<(i64, i64, String)>()
            .all(db)
            .map_err(backend)?;
        found.extend(rows.into_iter().map(|(id, mailbox, email_id)| ObjectRef {
            id: MessageId::new(id),
            mailbox: MailboxId::new(mailbox),
            email_id,
        }));
    }
    Ok(found)
}

pub(crate) fn lowest_uid(
    db: &impl ConnectionTrait,
    mailbox: MailboxId,
) -> Result<Option<Uid>, StorageError> {
    message::Entity::find()
        .select_only()
        .column(message::Column::Uid)
        .filter(message::Column::MailboxId.eq(mailbox.get()))
        .filter(message::Column::Pending.eq(false))
        .order_by_asc(message::Column::Uid)
        .limit(1)
        .into_tuple::<Uid>()
        .one(db)
        .map_err(backend)
}

pub(crate) fn oldest_remote_id(
    db: &impl ConnectionTrait,
    mailbox: MailboxId,
) -> Result<Option<String>, StorageError> {
    message::Entity::find()
        .select_only()
        .column(message::Column::RemoteId)
        .filter(message::Column::MailboxId.eq(mailbox.get()))
        .filter(message::Column::Pending.eq(false))
        .filter(message::Column::RemoteId.is_not_null())
        .order_by_asc(message::Column::Date)
        .order_by_asc(message::Column::Id)
        .limit(1)
        .into_tuple::<String>()
        .one(db)
        .map_err(backend)
}

/// A message to store, with the uid it gets.
struct Numbered {
    new: NewMessage,
    uid: Uid,
}

/// Stores the messages a chunk at a time, in one transaction, skipping those
/// the mailbox holds already, and files each in its conversation.
///
/// The database answers with the `(id, uid)` of each row it stored, which
/// pairs them with their messages again. Each message starts as a thread of
/// its own (`thread = id`); one linked to others joins the lowest of their
/// threads, and the threads it links are merged into that one.
///
/// `finish` runs last in the same transaction when a message was stored: an
/// error it returns takes the messages back. Also returns whether a kept
/// task reminder came back.
pub(crate) fn insert(
    db: &DatabaseConnection,
    mailbox: MailboxId,
    messages: Vec<NewMessage>,
    copied: &HashSet<Uid>,
    finish: impl FnOnce(&DatabaseTransaction, &mut Inserted) -> Result<(), StorageError>,
) -> Result<(Inserted, bool), StorageError> {
    use message::Column;

    if messages.is_empty() {
        return Ok((Inserted::default(), false));
    }
    write(db, |txn| {
        let (account, local) = mailbox::Entity::find_by_id(mailbox.get())
            .select_only()
            .columns([mailbox::Column::AccountId, mailbox::Column::Local])
            .into_tuple::<(i64, bool)>()
            .one(txn)
            .map_err(backend)?
            .ok_or_else(|| StorageError::backend(NoSuchMailbox(mailbox)))?;

        // Which of the messages to store, and the uids they get.
        let remotes: Vec<String> = messages
            .iter()
            .filter_map(|message| message.remote_id.clone())
            .collect();
        let mut held: HashSet<String> = HashSet::new();
        for chunk in remotes.chunks(CHUNK) {
            held.extend(
                message::Entity::find()
                    .select_only()
                    .column(Column::RemoteId)
                    .filter(Column::MailboxId.eq(mailbox.get()))
                    .filter(Column::RemoteId.is_in(chunk.iter().cloned()))
                    .into_tuple::<String>()
                    .all(txn)
                    .map_err(backend)?,
            );
        }
        let mut top: Option<Uid> = None;
        let mut bottom: Option<Uid> = None;
        let mut todo = Vec::with_capacity(messages.len());
        for new in messages {
            if let Some(remote) = &new.remote_id
                && !held.insert(remote.clone())
            {
                continue;
            }
            let uid = if new.pending {
                uids::placeholder(txn, mailbox, &mut bottom)?
            } else if local || new.remote_id.is_some() {
                uids::ascending(txn, mailbox, &mut top)?
            } else {
                new.uid
            };
            todo.push(Numbered { new, uid });
        }

        let mut stored: Vec<(i64, NewMessage)> = Vec::with_capacity(todo.len());
        let mut remaining = todo.into_iter();
        loop {
            let chunk: Vec<Numbered> = remaining.by_ref().take(CHUNK).collect();
            if chunk.is_empty() {
                break;
            }
            let rows = chunk
                .iter()
                .map(|Numbered { new, uid }| {
                    Ok(message::ActiveModel {
                        mailbox_id: Set(mailbox.get()),
                        uid: Set(*uid),
                        subject: Set(new.subject.clone()),
                        sender: Set(new.from.as_ref().map(encode).transpose()?),
                        recipients: Set(encode(&new.to)?),
                        cc: Set(encode(&new.cc)?),
                        date: Set(new.date),
                        seen: Set(new.flags.seen),
                        flagged: Set(new.flags.flagged),
                        answered: Set(new.flags.answered),
                        draft: Set(new.flags.draft),
                        forwarded: Set(new.flags.forwarded),
                        keywords: Set(keywords_text(&new.keywords)?),
                        tags: Set(String::from("[]")),
                        edited_flags: Set(0),
                        added_keywords: Set(String::from("[]")),
                        removed_keywords: Set(String::from("[]")),
                        size: Set(new.size),
                        has_attachments: Set(new.has_attachments),
                        remote_id: Set(new.remote_id.clone()),
                        email_id: Set(new.email_id.clone()),
                        saved_at: Set(new.saved),
                        arrived_at: Set(new.arrived),
                        preview: Set(new.preview.clone()),
                        focused: Set(new.focused),
                        priority: Set(priority_code(new.priority)),
                        sensitivity: Set(sensitivity_code(new.sensitivity)),
                        list_id: Set(new.list_id.clone()),
                        unsubscribe_hint: Set(new
                            .unsubscribe_hint
                            .map(crate::convert::unsubscribe_code)),
                        follow_up_due: Set(new.follow_up.and_then(|follow_up| follow_up.due)),
                        follow_up_done: Set(new
                            .follow_up
                            .and_then(|follow_up| follow_up.completed)),
                        category: Set(category_text(Traits::from(new).category()).to_owned()),
                        thread: Set(0),
                        pending: Set(new.pending),
                        dirty: Set(false),
                        ..Default::default()
                    })
                })
                .collect::<Result<Vec<_>, StorageError>>()?;
            let statement = message::Entity::insert_many(rows)
                .on_conflict_do_nothing_on([Column::MailboxId, Column::Uid])
                .into_query()
                .returning(Query::returning().columns([Column::Id, Column::Uid]))
                .to_owned();
            let mut ids: HashMap<Uid, i64> = txn
                .query_all(&statement)
                .map_err(backend)?
                .iter()
                .map(|row| {
                    Ok((
                        row.try_get::<Uid>("", "uid").map_err(backend)?,
                        row.try_get::<i64>("", "id").map_err(backend)?,
                    ))
                })
                .collect::<Result<_, StorageError>>()?;
            // A uid the database skipped (held already, or given twice) is
            // not stored.
            let first = stored.len();
            for Numbered { new, uid } in chunk {
                if let Some(id) = ids.remove(&uid) {
                    stored.push((id, new));
                }
            }
            let new_ids: Vec<i64> = stored.iter().skip(first).map(|(id, _)| *id).collect();
            if !new_ids.is_empty() {
                exec(
                    txn,
                    &format!(
                        "UPDATE messages SET thread = id WHERE id IN ({})",
                        placeholders(new_ids.len())
                    ),
                    id_values(&new_ids),
                )?;
            }
        }
        if stored.is_empty() {
            return Ok((Inserted::default(), false));
        }

        index_text(txn, &stored)?;
        for (_, new) in &stored {
            if let Some(report) = new
                .raw
                .as_deref()
                .and_then(fluxmail_engine::NewMerge::report)
            {
                crate::merge::notice(txn, fluxmail_proto::AccountId::new(account), &report)?;
            }
        }
        store_bodies(txn, &mut stored)?;
        store_links(txn, account, &stored)?;
        let back = crate::marks::inherit(txn, account, &stored, copied)?;
        let alarm = crate::kept_records::claim_new(txn, account, &stored, copied)?;
        let batch: HashSet<i64> = stored.iter().map(|(id, _)| *id).collect();
        let mut rethreaded = BTreeSet::new();
        for (id, new) in &stored {
            let subject = subject_of(new);
            crate::threads::join(
                txn,
                account,
                *id,
                &new.links,
                subject.as_ref(),
                &batch,
                &mut rethreaded,
            )?;
        }
        crate::marks::rename_kept(txn, &back)?;
        crate::marks::mute_joined(txn, &batch, &mut rethreaded)?;

        let ids: Vec<i64> = stored.iter().map(|(id, _)| *id).collect();
        let added = summaries_in_order(txn, &ids)?;
        let rethreaded: Vec<i64> = rethreaded.into_iter().collect();
        let rethreaded = summaries_in_order(txn, &rethreaded)?;
        let mut inserted = Inserted { added, rethreaded };
        finish(txn, &mut inserted)?;
        Ok((inserted, alarm))
    })
}

/// Search entries for new messages: subject, sender and recipients (Bcc
/// included); the body text arrives with `set_message_text`.
fn index_text(db: &impl ConnectionTrait, stored: &[(i64, NewMessage)]) -> Result<(), StorageError> {
    for chunk in stored.chunks(CHUNK / 2) {
        let mut values = Vec::with_capacity(chunk.len() * 4);
        for (id, new) in chunk {
            values.push((*id).into());
            values.push(new.subject.as_str().into());
            values.push(people_text(&new.from).into());
            values.push(people_text(new.to.iter().chain(&new.cc).chain(&new.bcc)).into());
        }
        let rows = vec!["(?, ?, ?, ?, NULL)"; chunk.len()].join(",");
        exec(
            db,
            &format!(
                "INSERT INTO message_search (rowid, subject, sender, recipients, body) VALUES {rows}"
            ),
            values,
        )?;
    }
    Ok(())
}

/// Keeps the raw bytes of the messages that came with them.
fn store_bodies(
    db: &impl ConnectionTrait,
    stored: &mut [(i64, NewMessage)],
) -> Result<(), StorageError> {
    let bodies: Vec<message_body::ActiveModel> = stored
        .iter_mut()
        .filter_map(|(id, new)| {
            new.raw.take().map(|raw| message_body::ActiveModel {
                message_id: Set(*id),
                raw: Set(raw),
            })
        })
        .collect();
    let mut bodies = bodies.into_iter();
    loop {
        let chunk: Vec<_> = bodies.by_ref().take(CHUNK).collect();
        if chunk.is_empty() {
            return Ok(());
        }
        message_body::Entity::insert_many(chunk)
            .exec_without_returning(db)
            .map_err(backend)?;
    }
}

/// What files a message by its subject, when it is known to name no other.
fn subject_of(new: &NewMessage) -> Option<Subject> {
    if new.bare {
        return None;
    }
    subject_key(&new.subject, &new.links).map(|key| Subject {
        key,
        date: new.date,
    })
}

/// Records what links each message to others: its own Message-ID, the ids it
/// names, the server's thread and its subject.
fn store_links(
    db: &impl ConnectionTrait,
    account: i64,
    stored: &[(i64, NewMessage)],
) -> Result<(), StorageError> {
    let mut rows = Vec::new();
    for (id, new) in stored {
        let links = &new.links;
        if let Some(own) = &links.message_id {
            rows.push((
                *id,
                message_link::OWN,
                std::borrow::Cow::Borrowed(own.as_str()),
            ));
        }
        for named in links.in_reply_to.iter().chain(&links.references) {
            rows.push((
                *id,
                message_link::REFERENCED,
                std::borrow::Cow::Borrowed(named.as_str()),
            ));
        }
        if let Some(thread) = &links.server_thread {
            rows.push((
                *id,
                message_link::SERVER_THREAD,
                std::borrow::Cow::Borrowed(thread.as_str()),
            ));
        }
        if let Some(subject) = subject_of(new) {
            rows.push((
                *id,
                if subject.key.reply {
                    message_link::SUBJECT_REPLY
                } else {
                    message_link::SUBJECT_PLAIN
                },
                std::borrow::Cow::Owned(subject.key.base),
            ));
        }
        if !links.in_reply_to.is_empty() || !links.references.is_empty() {
            let headers = encode(&(&links.in_reply_to, &links.references))?;
            rows.push((
                *id,
                message_link::ORDERED_HEADERS,
                std::borrow::Cow::Owned(headers),
            ));
        }
    }
    for chunk in rows.chunks(CHUNK / 2) {
        let mut values = Vec::with_capacity(chunk.len() * 4);
        for (id, kind, link) in chunk {
            values.push((*id).into());
            values.push((*kind).into());
            values.push(link.as_ref().into());
            values.push(account.into());
        }
        let tuples = vec!["(?, ?, ?, ?)"; chunk.len()].join(",");
        exec(
            db,
            &format!(
                "INSERT OR IGNORE INTO message_links (message_id, kind, link, account_id)
                 VALUES {tuples}"
            ),
            values,
        )?;
    }
    Ok(())
}

/// The bit of [`message::Model::edited_flags`] for [`FlagEdits::unsure`].
const UNSURE: i64 = 32;

/// A message's flags and keywords, and which of them the server has to be
/// told.
#[derive(Clone, PartialEq)]
struct Marks {
    flags: MessageFlags,
    keywords: Vec<String>,
    edits: FlagEdits,
}

/// [`Marks`] as their columns hold them.
#[derive(FromQueryResult)]
struct MarksRow {
    id: i64,
    seen: bool,
    flagged: bool,
    answered: bool,
    draft: bool,
    forwarded: bool,
    keywords: String,
    edited_flags: i64,
    added_keywords: String,
    removed_keywords: String,
}

/// The bits of `edited_flags` for `edits`.
fn edited_flags(edits: &FlagEdits) -> i64 {
    let FlagEdits { flags, unsure, .. } = edits;
    [
        (flags.seen, 1),
        (flags.flagged, 2),
        (flags.answered, 4),
        (flags.draft, 8),
        (flags.forwarded, 16),
        (*unsure, UNSURE),
    ]
    .into_iter()
    .filter_map(|(set, bit)| set.then_some(bit))
    .sum()
}

fn edits(edited_flags: i64, added: &str, removed: &str) -> Result<FlagEdits, StorageError> {
    let has = |bit: i64| edited_flags & bit != 0;
    Ok(FlagEdits {
        flags: flags(has(1), has(2), has(4), has(8), has(16)),
        added: decode(added)?,
        removed: decode(removed)?,
        unsure: has(UNSURE),
    })
}

/// Has `change` alter the marks of the messages `ids`, by id, and writes
/// those that differ after it.
fn rewrite_marks(
    txn: &impl ConnectionTrait,
    ids: &[i64],
    change: impl FnOnce(&mut HashMap<i64, Marks>),
) -> Result<(), StorageError> {
    use message::Column;

    let mut before = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(CHUNK) {
        let rows = message::Entity::find()
            .select_only()
            .columns([
                Column::Id,
                Column::Seen,
                Column::Flagged,
                Column::Answered,
                Column::Draft,
                Column::Forwarded,
                Column::Keywords,
                Column::EditedFlags,
                Column::AddedKeywords,
                Column::RemovedKeywords,
            ])
            .filter(Column::Id.is_in(chunk.iter().copied()))
            .into_model::<MarksRow>()
            .all(txn)
            .map_err(backend)?;
        for row in rows {
            let marks = Marks {
                flags: flags(
                    row.seen,
                    row.flagged,
                    row.answered,
                    row.draft,
                    row.forwarded,
                ),
                keywords: decode(&row.keywords)?,
                edits: edits(row.edited_flags, &row.added_keywords, &row.removed_keywords)?,
            };
            before.insert(row.id, marks);
        }
    }
    let mut after = before.clone();
    change(&mut after);
    let mut relabeled = Vec::new();
    // Messages that end up alike share an update.
    let mut alike: BTreeMap<_, Vec<i64>> = BTreeMap::new();
    for (id, marks) in after {
        let held = before.get(&id);
        if held == Some(&marks) {
            continue;
        }
        if held.is_none_or(|held| held.keywords != marks.keywords) {
            relabeled.push(id);
        }
        let Marks {
            flags,
            keywords,
            edits,
        } = marks;
        let columns = (
            [
                flags.seen,
                flags.flagged,
                flags.answered,
                flags.draft,
                flags.forwarded,
                !edits.is_empty(),
            ],
            edited_flags(&edits),
            keywords_text(&keywords)?,
            encode(&edits.added)?,
            encode(&edits.removed)?,
        );
        alike.entry(columns).or_default().push(id);
    }
    for ((set, edited_flags, keywords, added, removed), ids) in alike {
        let [seen, flagged, answered, draft, forwarded, dirty] = set;
        for chunk in ids.chunks(CHUNK) {
            message::Entity::update_many()
                .set(message::ActiveModel {
                    seen: Set(seen),
                    flagged: Set(flagged),
                    answered: Set(answered),
                    draft: Set(draft),
                    forwarded: Set(forwarded),
                    dirty: Set(dirty),
                    edited_flags: Set(edited_flags),
                    keywords: Set(keywords.clone()),
                    added_keywords: Set(added.clone()),
                    removed_keywords: Set(removed.clone()),
                    ..Default::default()
                })
                .filter(Column::Id.is_in(chunk.iter().copied()))
                .exec(txn)
                .map_err(backend)?;
        }
    }
    refile(txn, &relabeled)
}

/// Sets each message's flags, see
/// [`Storage::set_flags`](fluxmail_engine::Storage::set_flags). A message
/// that already has them is not written.
pub(crate) fn set_flags(
    db: &DatabaseConnection,
    changes: &[(MessageId, MessageFlags)],
    dirty: bool,
) -> Result<Vec<MessageSummary>, StorageError> {
    if changes.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = changes.iter().map(|(id, _)| id.get()).collect();
    write(db, |txn| {
        rewrite_marks(txn, &ids, |marks| {
            for (id, flags) in changes {
                if let Some(marks) = marks.get_mut(&id.get()) {
                    marks.edits.change_flags(marks.flags, *flags, dirty);
                    marks.flags = *flags;
                }
            }
        })?;
        summaries_in_order(txn, &ids)
    })
}

/// Marks every unread message of the mailbox read in one update, and
/// returns the messages it changed, as stored. That they are read is no
/// longer an edit of theirs.
pub(crate) fn mark_mailbox_read(
    db: &DatabaseConnection,
    mailbox: MailboxId,
) -> Result<Vec<MessageSummary>, StorageError> {
    use message::Column;

    write(db, |txn| {
        let ids = message::Entity::find()
            .select_only()
            .column(Column::Id)
            .filter(Column::MailboxId.eq(mailbox.get()))
            .filter(Column::Seen.eq(false))
            .order_by_asc(Column::Id)
            .into_tuple::<i64>()
            .all(txn)
            .map_err(backend)?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        exec(
            txn,
            "UPDATE messages
             SET edited_flags = edited_flags & ~1,
                 dirty = (edited_flags & ~1) <> 0 OR added_keywords <> '[]'
                     OR removed_keywords <> '[]'
             WHERE mailbox_id = ? AND dirty = 1 AND seen = 0",
            vec![mailbox.get().into()],
        )?;
        message::Entity::update_many()
            .set(message::ActiveModel {
                seen: Set(true),
                ..Default::default()
            })
            .filter(Column::MailboxId.eq(mailbox.get()))
            .filter(Column::Seen.eq(false))
            .exec(txn)
            .map_err(backend)?;
        summaries_in_order(txn, &ids)
    })
}

/// Sets each message's keywords, as [`set_flags`] does flags.
pub(crate) fn set_keywords(
    db: &DatabaseConnection,
    changes: &[(MessageId, Vec<String>)],
    dirty: bool,
) -> Result<Vec<MessageSummary>, StorageError> {
    if changes.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = changes.iter().map(|(id, _)| id.get()).collect();
    write(db, |txn| {
        rewrite_marks(txn, &ids, |marks| {
            for (id, keywords) in changes {
                if let Some(marks) = marks.get_mut(&id.get()) {
                    let mut keywords = keywords.clone();
                    keywords.sort_unstable();
                    keywords.dedup();
                    marks
                        .edits
                        .change_keywords(&marks.keywords, &keywords, dirty);
                    marks.keywords = keywords;
                }
            }
        })?;
        summaries_in_order(txn, &ids)
    })
}

/// Takes over the server's flags and keywords except where edits wait, and
/// returns the messages whose flags or keywords changed, as stored.
pub(crate) fn merge_flags(
    db: &DatabaseConnection,
    server: &[(MessageId, MessageFlags, Vec<String>)],
) -> Result<Vec<MessageSummary>, StorageError> {
    if server.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = server.iter().map(|(id, ..)| id.get()).collect();
    write(db, |txn| {
        let mut changed = Vec::new();
        rewrite_marks(txn, &ids, |marks| {
            for (id, flags, keywords) in server {
                if let Some(marks) = marks.get_mut(&id.get()) {
                    let (flags, keywords) = marks.edits.merge(marks.flags, *flags, keywords);
                    if (marks.flags, &marks.keywords) != (flags, &keywords) {
                        marks.flags = flags;
                        marks.keywords = keywords;
                        changed.push(id.get());
                    }
                }
            }
        })?;
        summaries_in_order(txn, &changed)
    })
}

/// Renames keywords on the account's messages, and returns those that had
/// one of them, as stored.
pub(crate) fn rename_keywords(
    db: &DatabaseConnection,
    account: AccountId,
    renamed: &[(String, String)],
) -> Result<Vec<MessageSummary>, StorageError> {
    if renamed.is_empty() {
        return Ok(Vec::new());
    }
    let names: Vec<String> = renamed
        .iter()
        .map(|(from, _)| from.to_ascii_lowercase())
        .collect();
    let listed = placeholders(names.len());
    let sql = format!(
        "SELECT m.id FROM messages AS m
         WHERE m.mailbox_id IN (SELECT id FROM mailboxes WHERE account_id = ?)
           AND (EXISTS (SELECT 1 FROM json_each(m.keywords) AS k
                        WHERE lower(k.value) IN ({listed}))
             OR EXISTS (SELECT 1 FROM json_each(m.removed_keywords) AS k
                        WHERE lower(k.value) IN ({listed})))
         ORDER BY m.id"
    );
    let mut values = vec![account.get().into()];
    for name in names.iter().chain(&names) {
        values.push(name.as_str().into());
    }
    write(db, |txn| {
        let ids: Vec<i64> = query(txn, &sql, values)?
            .iter()
            .map(|row| column(row, "id"))
            .collect::<Result<_, StorageError>>()?;
        let mut changed = Vec::new();
        rewrite_marks(txn, &ids, |marks| {
            for (id, marks) in marks {
                let keywords = marks.edits.rename_keywords(&marks.keywords, renamed);
                if marks.keywords != keywords {
                    marks.keywords = keywords;
                    changed.push(*id);
                }
            }
        })?;
        changed.sort_unstable();
        summaries_in_order(txn, &changed)
    })
}

/// Records that the messages reached their mailbox at `at`; `None`: not known.
pub(crate) fn set_saved(
    db: &DatabaseConnection,
    ids: &[MessageId],
    at: Option<i64>,
) -> Result<(), StorageError> {
    if ids.is_empty() {
        return Ok(());
    }
    write(db, |txn| {
        for chunk in ids.chunks(CHUNK) {
            message::Entity::update_many()
                .set(message::ActiveModel {
                    saved_at: Set(at),
                    ..Default::default()
                })
                .filter(message::Column::Id.is_in(chunk.iter().map(|id| id.get())))
                .exec(txn)
                .map_err(backend)?;
        }
        Ok(())
    })
}

/// Snoozes the messages until `until`, or ends their snooze with `None`.
/// Returns the messages that exist as stored, in the order given.
pub(crate) fn set_snoozed(
    db: &DatabaseConnection,
    ids: &[MessageId],
    until: Option<i64>,
) -> Result<Vec<MessageSummary>, StorageError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = ids.iter().map(|id| id.get()).collect();
    write(db, |txn| {
        for chunk in ids.chunks(CHUNK) {
            message::Entity::update_many()
                .set(message::ActiveModel {
                    snoozed_until: Set(until),
                    ..Default::default()
                })
                .filter(message::Column::Id.is_in(chunk.iter().copied()))
                .exec(txn)
                .map_err(backend)?;
        }
        summaries_in_order(txn, &ids)
    })
}

/// Ends the snooze of those messages that are snoozed, noting that they came
/// back at `at`. Returns the messages that exist as stored, in the order
/// given.
pub(crate) fn end_snoozes(
    db: &DatabaseConnection,
    ids: &[MessageId],
    at: i64,
) -> Result<Vec<MessageSummary>, StorageError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = ids.iter().map(|id| id.get()).collect();
    write(db, |txn| {
        for chunk in ids.chunks(CHUNK) {
            message::Entity::update_many()
                .set(message::ActiveModel {
                    snoozed_until: Set(None),
                    returned_at: Set(Some(at)),
                    ..Default::default()
                })
                .filter(message::Column::Id.is_in(chunk.iter().copied()))
                .filter(message::Column::SnoozedUntil.is_not_null())
                .exec(txn)
                .map_err(backend)?;
        }
        summaries_in_order(txn, &ids)
    })
}

/// The messages whose snooze ends at `now` or before, by the time it ends,
/// then by id. The partial index `messages_snoozed` answers it.
pub(crate) fn snoozed_until(
    db: &DatabaseConnection,
    now: i64,
) -> Result<Vec<MessageId>, StorageError> {
    use message::Column;

    let ids = message::Entity::find()
        .select_only()
        .column(Column::Id)
        .filter(Column::SnoozedUntil.lte(now))
        .order_by_asc(Column::SnoozedUntil)
        .order_by_asc(Column::Id)
        .into_tuple::<i64>()
        .all(db)
        .map_err(backend)?;
    Ok(ids.into_iter().map(MessageId::new).collect())
}

/// When the first snooze ends.
pub(crate) fn next_snooze(db: &DatabaseConnection) -> Result<Option<i64>, StorageError> {
    use message::Column;

    message::Entity::find()
        .select_only()
        .column(Column::SnoozedUntil)
        .filter(Column::SnoozedUntil.is_not_null())
        .order_by_asc(Column::SnoozedUntil)
        .limit(1)
        .into_tuple::<i64>()
        .one(db)
        .map_err(backend)
}

/// Sets each message's Focused Inbox classification: the server's, so no
/// dirty mark.
pub(crate) fn set_focused(
    db: &DatabaseConnection,
    changes: &[(MessageId, Option<bool>)],
) -> Result<Vec<MessageSummary>, StorageError> {
    use message::Column;

    if changes.is_empty() {
        return Ok(Vec::new());
    }
    write(db, |txn| {
        for (id, focused) in changes {
            message::Entity::update_many()
                .set(message::ActiveModel {
                    focused: Set(*focused),
                    ..Default::default()
                })
                .filter(Column::Id.eq(id.get()))
                .filter(Expr::col(Column::Focused).is_not(*focused))
                .exec(txn)
                .map_err(backend)?;
        }
        let ids: Vec<i64> = changes.iter().map(|(id, _)| id.get()).collect();
        refile(txn, &ids)?;
        summaries_in_order(txn, &ids)
    })
}

pub(crate) fn fill_attachment_flags(
    db: &DatabaseConnection,
    changes: &[(MessageId, bool)],
) -> Result<Vec<MessageId>, StorageError> {
    write(db, |txn| {
        let mut changed = Vec::new();
        for has_files in [true, false] {
            let ids: Vec<_> = changes
                .iter()
                .filter_map(|(id, value)| (*value == has_files).then_some(id.get()))
                .collect();
            for chunk in ids.chunks(CHUNK) {
                let mut values = Vec::with_capacity(chunk.len() + 1);
                values.push(has_files.into());
                values.extend(chunk.iter().copied().map(Into::into));
                for row in query(
                    txn,
                    &format!(
                        "UPDATE messages SET has_attachments = ?
                         WHERE has_attachments IS NULL AND id IN ({}) RETURNING id",
                        placeholders(chunk.len())
                    ),
                    values,
                )? {
                    changed.push(MessageId::new(column(&row, "id")?));
                }
            }
        }
        Ok(changed)
    })
}

pub(crate) fn fill_details(
    db: &DatabaseConnection,
    read: &[(MessageId, NewMessage)],
) -> Result<Vec<MessageSummary>, StorageError> {
    write(db, |txn| {
        let mut changed = BTreeSet::new();
        // Those that now name others, with what files them.
        let mut naming = Vec::new();
        for (id, new) in read {
            let id = id.get();
            let Some(row) = query(
                txn,
                &format!(
                    "SELECT b.account_id AS account, m.subject AS subject, m.date AS date,
                            m.size AS size, m.list_id AS list_id,
                            m.unsubscribe_hint AS unsubscribe_hint,
                            EXISTS (SELECT 1 FROM message_links AS l
                                    WHERE l.message_id = m.id AND l.kind IN ({}, {})) AS filed
                     FROM messages AS m JOIN mailboxes AS b ON b.id = m.mailbox_id
                     WHERE m.id = ?",
                    message_link::SUBJECT_PLAIN,
                    message_link::SUBJECT_REPLY
                ),
                vec![id.into()],
            )?
            .pop() else {
                continue;
            };
            let size = (column::<u32>(&row, "size")? == 0 && new.size != 0).then_some(new.size);
            let list_id = column::<Option<String>>(&row, "list_id")?
                .is_none()
                .then(|| new.list_id.clone())
                .flatten();
            let hint = column::<Option<i64>>(&row, "unsubscribe_hint")?
                .is_none()
                .then_some(new.unsubscribe_hint)
                .flatten()
                .map(crate::convert::unsubscribe_code);
            if size.is_some() || list_id.is_some() || hint.is_some() {
                exec(
                    txn,
                    "UPDATE messages SET size = COALESCE(?, size),
                        list_id = COALESCE(?, list_id),
                        unsubscribe_hint = COALESCE(?, unsubscribe_hint)
                     WHERE id = ?",
                    vec![size.into(), list_id.into(), hint.into(), id.into()],
                )?;
                changed.insert(id);
            }
            let names = !(new.links.in_reply_to.is_empty() && new.links.references.is_empty());
            if !names && column::<bool>(&row, "filed")? {
                continue;
            }
            let Some(mut links) = links(txn, MessageId::new(id))? else {
                continue;
            };
            if !links.in_reply_to.is_empty() || !links.references.is_empty() {
                continue;
            }
            links.in_reply_to.clone_from(&new.links.in_reply_to);
            links.references.clone_from(&new.links.references);
            let read = NewMessage {
                subject: column(&row, "subject")?,
                date: column(&row, "date")?,
                links: ThreadLinks {
                    in_reply_to: links.in_reply_to.clone(),
                    references: links.references.clone(),
                    ..ThreadLinks::default()
                },
                ..NewMessage::default()
            };
            let subject = subject_of(&read);
            if !names && subject.is_none() {
                continue;
            }
            // A message that names others is not filed by its subject.
            exec(
                txn,
                &format!(
                    "DELETE FROM message_links WHERE message_id = ? AND kind IN ({}, {})",
                    message_link::SUBJECT_PLAIN,
                    message_link::SUBJECT_REPLY
                ),
                vec![id.into()],
            )?;
            let account = column::<i64>(&row, "account")?;
            store_links(txn, account, &[(id, read)])?;
            naming.push((id, account, links, subject));
            changed.insert(id);
        }
        refile(txn, &changed.iter().copied().collect::<Vec<_>>())?;
        let batch: HashSet<i64> = naming.iter().map(|(id, ..)| *id).collect();
        for (id, account, links, subject) in &naming {
            crate::threads::join(
                txn,
                *account,
                *id,
                links,
                subject.as_ref(),
                &batch,
                &mut changed,
            )?;
        }
        crate::marks::mute_joined(txn, &batch, &mut changed)?;
        summaries_in_order(txn, &changed.into_iter().collect::<Vec<_>>())
    })
}

/// Sets each message's follow-up dates: the server's, so no dirty mark.
pub(crate) fn set_follow_ups(
    db: &DatabaseConnection,
    changes: &[(MessageId, Option<FollowUp>)],
) -> Result<Vec<MessageSummary>, StorageError> {
    use message::Column;

    if changes.is_empty() {
        return Ok(Vec::new());
    }
    write(db, |txn| {
        for (id, follow_up) in changes {
            let due = follow_up.and_then(|follow_up| follow_up.due);
            let done = follow_up.and_then(|follow_up| follow_up.completed);
            message::Entity::update_many()
                .set(message::ActiveModel {
                    follow_up_due: Set(due),
                    follow_up_done: Set(done),
                    ..Default::default()
                })
                .filter(Column::Id.eq(id.get()))
                .filter(
                    Condition::any()
                        .add(Expr::col(Column::FollowUpDue).is_not(due))
                        .add(Expr::col(Column::FollowUpDone).is_not(done)),
                )
                .exec(txn)
                .map_err(backend)?;
        }
        let ids: Vec<i64> = changes.iter().map(|(id, _)| id.get()).collect();
        summaries_in_order(txn, &ids)
    })
}

/// Takes the edits that were sent off those of each message.
pub(crate) fn clear_dirty(
    db: &DatabaseConnection,
    sent: &[DirtyMessage],
) -> Result<(), StorageError> {
    if sent.is_empty() {
        return Ok(());
    }
    let ids: Vec<i64> = sent.iter().map(|message| message.id.get()).collect();
    write(db, |txn| {
        rewrite_marks(txn, &ids, |marks| {
            for sent in sent {
                if let Some(Marks {
                    flags,
                    keywords,
                    edits,
                }) = marks.get_mut(&sent.id.get())
                {
                    edits.settle(&sent.edits, sent.flags, *flags, keywords);
                }
            }
        })
    })
}

pub(crate) fn delete(db: &DatabaseConnection, ids: &[MessageId]) -> Result<(), StorageError> {
    if ids.is_empty() {
        return Ok(());
    }
    write(db, |txn| delete_in(txn, ids))
}

pub(crate) fn delete_in(txn: &DatabaseTransaction, ids: &[MessageId]) -> Result<(), StorageError> {
    for chunk in ids.chunks(CHUNK) {
        message::Entity::delete_many()
            .filter(message::Column::Id.is_in(chunk.iter().map(|id| id.get())))
            .exec(txn)
            .map_err(backend)?;
    }
    Ok(())
}

#[derive(Debug, FromQueryResult)]
struct DirtyRow {
    id: i64,
    mailbox_id: i64,
    remote: String,
    uid: u32,
    remote_id: Option<String>,
    seen: bool,
    flagged: bool,
    answered: bool,
    draft: bool,
    forwarded: bool,
    keywords: String,
    edited_flags: i64,
    added_keywords: String,
    removed_keywords: String,
}

/// The query of the account's settled messages whose flags or keywords have
/// to reach the server.
///
/// `dirty = 1` is written into the SQL rather than bound: only then does
/// SQLite see that `messages_dirty`, a partial index, covers the query.
pub(crate) fn dirty_query(account: AccountId) -> Select<message::Entity> {
    use message::Column;

    message::Entity::find()
        .select_only()
        .columns([
            Column::Id,
            Column::MailboxId,
            Column::Uid,
            Column::RemoteId,
            Column::Seen,
            Column::Flagged,
            Column::Answered,
            Column::Draft,
            Column::Forwarded,
            Column::Keywords,
            Column::EditedFlags,
            Column::AddedKeywords,
            Column::RemovedKeywords,
        ])
        .column(mailbox::Column::Remote)
        .join(JoinType::InnerJoin, message::Relation::Mailbox.def())
        .filter(mailbox::Column::AccountId.eq(account.get()))
        .filter(Column::Dirty.into_expr().eq(Expr::cust("1")))
        .filter(Column::Pending.eq(false))
        .order_by_asc(Column::MailboxId)
        .order_by_asc(Column::Uid)
}

pub(crate) fn dirty(
    db: &impl ConnectionTrait,
    account: AccountId,
) -> Result<Vec<DirtyMessage>, StorageError> {
    let rows = dirty_query(account)
        .into_model::<DirtyRow>()
        .all(db)
        .map_err(backend)?;
    rows.into_iter()
        .map(|row| {
            Ok(DirtyMessage {
                id: MessageId::new(row.id),
                mailbox: MailboxId::new(row.mailbox_id),
                remote: row.remote,
                uid: row.uid,
                remote_id: row.remote_id,
                flags: flags(
                    row.seen,
                    row.flagged,
                    row.answered,
                    row.draft,
                    row.forwarded,
                ),
                keywords: decode(&row.keywords)?,
                edits: edits(row.edited_flags, &row.added_keywords, &row.removed_keywords)?,
            })
        })
        .collect()
}

/// Every copy of the message with `id` in its account, in id order.
pub(crate) fn copies_of(
    db: &impl ConnectionTrait,
    id: MessageId,
) -> Result<Vec<MessageSummary>, StorageError> {
    let same = same_server_message_sql("m", "home");
    let sql = format!(
        "SELECT m.id FROM messages AS m
         JOIN messages AS home ON home.id = ?
         JOIN mailboxes AS home_box ON home_box.id = home.mailbox_id
         WHERE m.mailbox_id IN (
             SELECT id FROM mailboxes WHERE account_id = home_box.account_id
         )
           AND m.draft = home.draft
           AND (m.id = home.id OR {same})
         ORDER BY m.id"
    );
    let rows = query(db, &sql, vec![id.get().into()])?;
    let ids: Vec<i64> = rows
        .iter()
        .map(|row| column(row, "id"))
        .collect::<Result<_, StorageError>>()?;
    summaries_in_order(db, &ids)
}

#[derive(Debug, FromQueryResult)]
struct LocationRow {
    account_id: i64,
    mailbox_id: i64,
    remote: String,
    local: bool,
    uid: u32,
    uid_validity: Option<u32>,
    remote_id: Option<String>,
    seen: bool,
    flagged: bool,
    answered: bool,
    draft: bool,
    forwarded: bool,
    keywords: String,
    edited_flags: i64,
    added_keywords: String,
    removed_keywords: String,
    has_attachments: Option<bool>,
    saved_at: Option<i64>,
    arrived_at: Option<i64>,
}

pub(crate) fn location(
    db: &impl ConnectionTrait,
    id: MessageId,
) -> Result<Option<MessageLocation>, StorageError> {
    use message::Column;

    let row = message::Entity::find_by_id(id.get())
        .select_only()
        .columns([
            Column::MailboxId,
            Column::Uid,
            Column::RemoteId,
            Column::Seen,
            Column::Flagged,
            Column::Answered,
            Column::Draft,
            Column::Forwarded,
            Column::Keywords,
            Column::EditedFlags,
            Column::AddedKeywords,
            Column::RemovedKeywords,
            Column::HasAttachments,
            Column::SavedAt,
            Column::ArrivedAt,
        ])
        .columns([
            mailbox::Column::AccountId,
            mailbox::Column::Remote,
            mailbox::Column::Local,
            mailbox::Column::UidValidity,
        ])
        .join(JoinType::InnerJoin, message::Relation::Mailbox.def())
        .into_model::<LocationRow>()
        .one(db)
        .map_err(backend)?;
    row.map(|row| {
        Ok(MessageLocation {
            account: AccountId::new(row.account_id),
            mailbox: MailboxId::new(row.mailbox_id),
            remote: row.remote,
            local: row.local,
            uid: row.uid,
            uid_validity: row.uid_validity,
            remote_id: row.remote_id,
            flags: flags(
                row.seen,
                row.flagged,
                row.answered,
                row.draft,
                row.forwarded,
            ),
            keywords: decode(&row.keywords)?,
            edits: edits(row.edited_flags, &row.added_keywords, &row.removed_keywords)?,
            has_attachments: row.has_attachments,
            saved: row.saved_at,
            arrived: row.arrived_at,
        })
    })
    .transpose()
}

#[cfg(test)]
mod tests;
