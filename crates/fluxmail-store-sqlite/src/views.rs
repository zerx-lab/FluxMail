//! The SQL of the sidebar's virtual views ([`MailView`]).

use fluxmail_engine::StorageError;
use fluxmail_proto::{MailView, MailboxRole, Tag, TagId};
use sea_orm::ConnectionTrait;

use crate::categories::category_text;
use crate::convert::role_text;
use crate::messages::same_server_message_sql;
use crate::tags;

/// `text` as a SQL string literal.
fn sql_string(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// Whether the server message of `alias` (any copy in its account) carries
/// `tag`: a local tag, a keyword equal to its name, or, in an account with
/// an All Mail mailbox, a copy in a folder of role Other whose last path
/// segment is its name.
pub(crate) fn tag_match_sql(alias: &str, tag: &Tag) -> String {
    let id = tag.id.get();
    let name = sql_string(&tag.name);
    let same = same_server_message_sql("c", alias);
    format!(
        "EXISTS (
            SELECT 1 FROM messages AS c
            JOIN mailboxes AS cb ON cb.id = c.mailbox_id
            JOIN mailboxes AS home ON home.id = {alias}.mailbox_id
            WHERE home.account_id = cb.account_id
              AND c.draft = {alias}.draft
              AND (c.id = {alias}.id OR {same})
              AND (
                  EXISTS (SELECT 1 FROM json_each(c.tags) AS t WHERE t.value = {id})
                  OR EXISTS (
                      SELECT 1 FROM json_each(c.keywords) AS k
                      WHERE lower(k.value) = lower({name})
                  )
                  OR (
                      cb.role = 'other'
                      AND EXISTS (
                          SELECT 1 FROM mailboxes AS all_box
                          WHERE all_box.account_id = cb.account_id
                            AND all_box.role = 'all'
                      )
                      AND lower((SELECT group_concat(value, '/') FROM json_each(cb.path))) = lower({name})
                  )
              )
        )"
    )
}

/// Whether any copy of the server message aliased `alias` is in a mailbox of
/// role `role` in its account.
fn copy_in_role_sql(alias: &str, role: &str) -> String {
    let same = same_server_message_sql("c", alias);
    format!(
        "EXISTS (
            SELECT 1 FROM messages AS c
            JOIN mailboxes AS cb ON cb.id = c.mailbox_id
            JOIN mailboxes AS home ON home.id = {alias}.mailbox_id
            WHERE home.account_id = cb.account_id
              AND c.draft = {alias}.draft
              AND (c.id = {alias}.id OR {same})
              AND cb.role = '{role}'
        )"
    )
}

/// Whether the folder the message aliased `alias` lies in lists it as far as
/// it being set aside or its sender go: All Mail, junk and trash show what
/// is set aside, and only an inbox keeps screened mail out.
pub(crate) fn listed_here_sql(alias: &str) -> String {
    let role = format!("(SELECT role FROM mailboxes WHERE id = {alias}.mailbox_id)");
    format!(
        "(({alias}.set_aside = 0 OR {role} IN ('all', 'junk', 'trash')) \
          AND ({alias}.screening = 0 OR {role} <> 'inbox'))"
    )
}

/// Whether a view across folders shows the message aliased `alias`: it is
/// not set aside, and no copy of it is kept out of an inbox.
pub(crate) fn not_withheld_sql(alias: &str) -> String {
    let same = same_server_message_sql("c", alias);
    format!(
        "({alias}.set_aside = 0 AND ({alias}.screening = 0 OR NOT EXISTS (
            SELECT 1 FROM messages AS c
            JOIN mailboxes AS cb ON cb.id = c.mailbox_id
            JOIN mailboxes AS home ON home.id = {alias}.mailbox_id
            WHERE home.account_id = cb.account_id
              AND c.draft = {alias}.draft
              AND (c.id = {alias}.id OR {same})
              AND cb.role = 'inbox' AND c.screening <> 0
        )))"
    )
}

/// The conditions of a [`MailView`] on one message row aliased `alias`:
/// the view itself, the snooze and junk/trash exclusion, and nothing about
/// sibling copies. `by_view` lets the view's own index find the rows; a row
/// that is looked up by something else goes without.
fn view_match_sql(view: MailView, alias: &str, tag: Option<&Tag>, by_view: bool) -> Vec<String> {
    let role = format!("(SELECT role FROM mailboxes WHERE id = {alias}.mailbox_id)");
    let mut conditions: Vec<String> = Vec::new();
    match view {
        MailView::Everything => {}
        MailView::Starred => conditions.push(format!("{alias}.flagged = 1")),
        MailView::Important => {
            let important_copy = copy_in_role_sql(alias, "important");
            conditions.push(format!(
                "(EXISTS (SELECT 1 FROM json_each({alias}.keywords) AS k \
                  WHERE lower(k.value) IN ('important', '$important')) \
                 OR {alias}.priority = 1 \
                 OR {important_copy})"
            ));
        }
        MailView::Snoozed => conditions.push(format!("{alias}.snoozed_until IS NOT NULL")),
        MailView::Reminders => conditions.push(format!(
            "EXISTS (SELECT 1 FROM reply_reminders AS r WHERE r.message_id = {alias}.id)"
        )),
        MailView::Category(category) => {
            conditions.push(format!("{role} = 'inbox'"));
            // A unary plus keeps SQLite from using an index for the term.
            let plain = if by_view { "" } else { "+" };
            conditions.push(format!(
                "{plain}{alias}.category = '{}'",
                category_text(category)
            ));
        }
        MailView::Tag(_) => match tag {
            Some(tag) => conditions.push(tag_match_sql(alias, tag)),
            None => conditions.push(String::from("0")),
        },
        MailView::Pinned => conditions.push(format!("{alias}.pinned = 1")),
        MailView::SetAside => conditions.push(format!("{alias}.set_aside = 1")),
        MailView::Screened => conditions.push(format!(
            "{alias}.screening = 1 AND {alias}.set_aside = 0 AND {role} = 'inbox'"
        )),
    }
    if !matches!(
        view,
        MailView::Everything | MailView::Snoozed | MailView::SetAside | MailView::Screened
    ) {
        conditions.push(not_withheld_sql(alias));
    }
    if !matches!(view, MailView::Snoozed) {
        conditions.push(format!("{alias}.snoozed_until IS NULL"));
    }
    if !matches!(view, MailView::Snoozed | MailView::Reminders) {
        conditions.push(format!("{role} NOT IN ('junk', 'trash')"));
    }
    conditions
}

/// SQL keeping one representative of each server message among the copies
/// that themselves satisfy `twin_conditions` (written for the alias `twin`):
/// the copy outside All Mail first, then the lowest id. A view thus never
/// lets an ineligible sibling hide the only copy that matches it.
///
/// The twins are found by their ids: the unary plus keeps SQLite from walking
/// the whole folder for each message instead.
pub(crate) fn listed_matching_copy_sql(alias: &str, twin_conditions: &str) -> String {
    let all = role_text(MailboxRole::All);
    let same = same_server_message_sql("twin", alias);
    format!(
        "({alias}.remote_id IS NULL AND {alias}.email_id IS NULL OR NOT EXISTS (
             SELECT 1 FROM mailboxes AS home
             JOIN mailboxes AS twin_box ON twin_box.account_id = home.account_id
             JOIN messages AS twin ON +twin.mailbox_id = twin_box.id
             WHERE home.id = {alias}.mailbox_id
               AND twin.draft = {alias}.draft
               AND (twin.id = {alias}.id OR {same})
               AND ({twin_conditions})
               AND (twin_box.role = '{all}', twin.id) < (home.role = '{all}', {alias}.id)
         ))"
    )
}

/// The condition of a [`MailView`] over the message aliased `alias`. `tag`
/// is the named tag's row for [`MailView::Tag`] (`None` when it is gone, so
/// the view is empty).
pub(crate) fn view_sql(view: MailView, alias: &str, tag: Option<&Tag>) -> String {
    let own = view_match_sql(view, alias, tag, true);
    let twin = view_match_sql(view, "twin", tag, false);
    let mut conditions = own;
    conditions.push(listed_matching_copy_sql(alias, &twin.join(" AND ")));
    format!("({})", conditions.join(" AND "))
}

/// The tag named by `view`, when it is [`MailView::Tag`] and still exists.
pub(crate) fn view_tag(
    db: &impl ConnectionTrait,
    view: MailView,
) -> Result<Option<Tag>, StorageError> {
    match view {
        MailView::Tag(id) => tags::get(db, id),
        _ => Ok(None),
    }
}

/// The tag with `id`, if any (for searches by tag).
pub(crate) fn tag(db: &impl ConnectionTrait, id: TagId) -> Result<Option<Tag>, StorageError> {
    tags::get(db, id)
}
