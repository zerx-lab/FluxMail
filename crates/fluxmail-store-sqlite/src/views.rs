//! The SQL of the sidebar's virtual views ([`MailView`]), built from the
//! same rule data as the engine's in-memory classifier
//! ([`fluxmail_engine::category`]).

use fluxmail_engine::StorageError;
use fluxmail_engine::category::{
    AUTOMATED_LOCAL_PARTS, AUTOMATED_LOCAL_PREFIXES, GMAIL_CATEGORY_KEYWORDS, SOCIAL_DOMAINS,
};
use fluxmail_proto::{MailCategory, MailView, Tag, TagId};
use sea_orm::ConnectionTrait;

use crate::messages::{listed_copy_sql, same_server_message_sql};
use crate::tags;

/// `text` as a SQL string literal.
fn sql_string(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// How the database spells a [`MailCategory`] (and how `MailboxRole` and
/// the JSON columns do).
pub(crate) fn category_text(category: MailCategory) -> &'static str {
    match category {
        MailCategory::Primary => "primary",
        MailCategory::Social => "social",
        MailCategory::Promotions => "promotions",
        MailCategory::Updates => "updates",
        MailCategory::Forums => "forums",
    }
}

/// The SQL `CASE` that names the category of the message aliased `alias`:
/// the same order the engine's `category::classify` uses.
pub(crate) fn category_case_sql(alias: &str) -> String {
    let address = format!("lower(coalesce(json_extract({alias}.sender, '$.address'), ''))");
    let at = format!("instr({address}, '@')");
    let domain = format!("rtrim(substr({address}, {at} + 1), '.')");
    let local_raw = format!("substr({address}, 1, {at} - 1)");
    let local = format!(
        "CASE WHEN instr({local_raw}, '+') > 0 THEN substr({local_raw}, 1, instr({local_raw}, '+') - 1) ELSE {local_raw} END"
    );
    let mut gmail = String::new();
    for &(keyword, category) in GMAIL_CATEGORY_KEYWORDS {
        gmail.push_str(&format!(
            "WHEN EXISTS (SELECT 1 FROM json_each({alias}.keywords) AS k \
             WHERE upper(k.value) = upper({})) THEN '{}' ",
            sql_string(keyword),
            category_text(category)
        ));
    }
    let socials: Vec<String> = SOCIAL_DOMAINS
        .iter()
        .map(|domain_name| {
            let exact = sql_string(domain_name);
            let sub = sql_string(&format!("%.{domain_name}"));
            format!("({domain} = {exact} OR {domain} LIKE {sub})")
        })
        .collect();
    let social = format!("{at} > 0 AND ({})", socials.join(" OR "));
    let exact: Vec<String> = AUTOMATED_LOCAL_PARTS
        .iter()
        .map(|part| sql_string(part))
        .collect();
    let prefixes: Vec<String> = AUTOMATED_LOCAL_PREFIXES
        .iter()
        .map(|prefix| {
            format!(
                "substr({local}, 1, {}) = {}",
                prefix.len(),
                sql_string(prefix)
            )
        })
        .collect();
    let automated = format!(
        "({local} IN ({}) OR {})",
        exact.join(", "),
        prefixes.join(" OR ")
    );
    format!(
        "CASE {gmail}\
         WHEN {alias}.focused = 1 THEN 'primary' \
         WHEN {social} THEN 'social' \
         WHEN {automated} THEN 'updates' \
         WHEN {alias}.unsubscribe_hint IS NOT NULL THEN 'promotions' \
         WHEN {alias}.list_id IS NOT NULL AND trim({alias}.list_id) <> '' THEN 'forums' \
         WHEN {alias}.focused = 0 THEN 'updates' \
         ELSE 'primary' END"
    )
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
                      AND lower(json_extract(cb.path, '$[#-1]')) = lower({name})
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

/// The condition of a [`MailView`] over the message aliased `alias`. `tag`
/// is the named tag's row for [`MailView::Tag`] (`None` when it is gone, so
/// the view is empty).
pub(crate) fn view_sql(view: MailView, alias: &str, tag: Option<&Tag>) -> String {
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
            conditions.push(format!(
                "({} = '{}')",
                category_case_sql(alias),
                category_text(category)
            ));
        }
        MailView::Tag(_) => match tag {
            Some(tag) => conditions.push(tag_match_sql(alias, tag)),
            None => conditions.push(String::from("0")),
        },
    }
    if !matches!(view, MailView::Snoozed) {
        conditions.push(format!("{alias}.snoozed_until IS NULL"));
    }
    if !matches!(view, MailView::Snoozed | MailView::Reminders) {
        conditions.push(format!("{role} NOT IN ('junk', 'trash')"));
    }
    conditions.push(listed_copy_sql(alias));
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
