//! [`SearchCriteria`] in Graph's two query languages.
//!
//! Graph cannot combine `$search` (KQL) with `$filter` or `$orderby`, and
//! KQL has no unread, flagged or category terms. So a search with text goes
//! through `$search` and what KQL cannot say (and what its day granularity
//! blurs) is checked on the results; a search without text is an exact,
//! newest-first `$filter`.

use std::borrow::Cow;

use fluxmail_engine::RemoteItem;
use fluxmail_proto::SearchCriteria;

use crate::stamp;

/// How a search runs.
pub(crate) enum Plan {
    /// `$search="…"`; results are checked with [`matches`].
    Keywords(String),
    /// `$filter=…&$orderby=receivedDateTime desc`.
    Filter(String),
}

pub(crate) fn plan(criteria: &SearchCriteria) -> Plan {
    match keywords(criteria) {
        Some(query) => Plan::Keywords(query),
        None => Plan::Filter(filter(criteria)),
    }
}

/// The KQL for a search with text terms; `None` when there are none.
fn keywords(criteria: &SearchCriteria) -> Option<String> {
    let mut terms = Vec::new();
    let mut text = false;
    if let Some(term) = criteria.text.as_deref().and_then(term) {
        terms.push(format!(
            "(participants:{term} OR subject:{term} OR body:{term})"
        ));
        text = true;
    }
    for (field, wanted) in [
        ("from", &criteria.from),
        ("recipients", &criteria.to),
        ("subject", &criteria.subject),
        ("body", &criteria.body),
    ] {
        if let Some(term) = wanted.as_deref().and_then(term) {
            terms.push(format!("{field}:{term}"));
            text = true;
        }
    }
    if !text {
        return None;
    }
    if let Some(wanted) = criteria.has_attachments {
        terms.push(format!("hasAttachments:{wanted}"));
    }
    // KQL dates are whole days: widen to the day, `matches` is exact.
    if let Some(since) = criteria.since {
        terms.push(format!("received>={}", stamp::day(since)));
    }
    if let Some(before) = criteria.before {
        terms.push(format!("received<={}", stamp::day(before)));
    }
    Some(terms.join(" AND "))
}

/// A KQL term for `text`: several words must all occur. KQL's own syntax is
/// not passed through: its characters, a leading `-` or `+` (which would
/// exclude or require a word) and its operators, which it reads in capitals
/// only.
fn term(text: &str) -> Option<String> {
    let cleaned: String = text
        .chars()
        .map(|c| {
            if matches!(c, '"' | '\\' | '(' | ')' | ':') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let words: Vec<Cow<'_, str>> = cleaned
        .split_whitespace()
        .map(|word| word.trim_start_matches(['-', '+']))
        .filter(|word| !word.is_empty())
        .map(|word| match word {
            "AND" | "OR" | "NOT" | "NEAR" | "ONEAR" => Cow::Owned(word.to_ascii_lowercase()),
            _ => Cow::Borrowed(word),
        })
        .collect();
    match words.as_slice() {
        [] => None,
        [word] => Some(word.to_string()),
        words => Some(format!("({})", words.join(" "))),
    }
}

/// The `$filter` for a search without text. It starts with the date, which
/// Graph demands of a filter that is ordered by it.
fn filter(criteria: &SearchCriteria) -> String {
    let mut clauses = vec![format!(
        "receivedDateTime ge {}",
        stamp::format(criteria.since.unwrap_or(-2_208_988_800))
    )];
    if let Some(before) = criteria.before {
        clauses.push(format!("receivedDateTime lt {}", stamp::format(before)));
    }
    if let Some(unread) = criteria.unread {
        clauses.push(format!("isRead eq {}", !unread));
    }
    if let Some(flagged) = criteria.flagged {
        let op = if flagged { "eq" } else { "ne" };
        clauses.push(format!("flag/flagStatus {op} 'flagged'"));
    }
    if let Some(attachments) = criteria.has_attachments {
        clauses.push(format!("hasAttachments eq {attachments}"));
    }
    if let Some(keyword) = &criteria.keyword {
        clauses.push(format!(
            "categories/any(c:c eq '{}')",
            keyword.replace('\'', "''")
        ));
    }
    clauses.join(" and ")
}

/// Whether `item` meets what a `$search` cannot promise: the criteria KQL
/// lacks and the exact times.
pub(crate) fn matches(item: &RemoteItem, criteria: &SearchCriteria) -> bool {
    criteria
        .unread
        .is_none_or(|unread| item.flags.seen != unread)
        && criteria
            .flagged
            .is_none_or(|flagged| item.flags.flagged == flagged)
        && criteria
            .has_attachments
            .is_none_or(|wanted| item.has_attachments == Some(wanted))
        && criteria.keyword.as_ref().is_none_or(|keyword| {
            item.keywords
                .iter()
                .any(|own| own.eq_ignore_ascii_case(keyword))
        })
        && criteria.since.is_none_or(|since| item.date >= since)
        && criteria.before.is_none_or(|before| item.date < before)
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::MessageFlags;

    use super::*;

    fn criteria() -> SearchCriteria {
        SearchCriteria::default()
    }

    #[test]
    fn text_criteria_become_kql() {
        let Plan::Keywords(query) = plan(&SearchCriteria {
            text: Some("invoice".into()),
            from: Some("ada@example.com".into()),
            to: Some("bob".into()),
            subject: Some("Q2 report".into()),
            body: Some("net \"30\" (days)".into()),
            has_attachments: Some(true),
            since: Some(1_714_552_200),
            before: Some(1_714_900_000),
            ..criteria()
        }) else {
            panic!("expected a $search");
        };
        assert_eq!(
            query,
            "(participants:invoice OR subject:invoice OR body:invoice) \
             AND from:ada@example.com AND recipients:bob AND subject:(Q2 report) \
             AND body:(net 30 days) AND hasAttachments:true \
             AND received>=2024-05-01 AND received<=2024-05-05"
        );
    }

    #[test]
    fn criteria_without_text_become_an_ordered_filter() {
        let Plan::Filter(filter) = plan(&SearchCriteria {
            since: Some(1_714_552_200),
            before: Some(1_714_900_000),
            unread: Some(true),
            flagged: Some(false),
            has_attachments: Some(false),
            keyword: Some("O'Brien".into()),
            ..criteria()
        }) else {
            panic!("expected a $filter");
        };
        assert_eq!(
            filter,
            "receivedDateTime ge 2024-05-01T08:30:00Z and receivedDateTime lt 2024-05-05T09:06:40Z \
             and isRead eq false and flag/flagStatus ne 'flagged' and hasAttachments eq false \
             and categories/any(c:c eq 'O''Brien')"
        );
        // Whatever else is asked, the date leads, as `$orderby` requires.
        let Plan::Filter(filter) = plan(&SearchCriteria {
            unread: Some(false),
            ..criteria()
        }) else {
            panic!("expected a $filter");
        };
        assert_eq!(
            filter,
            "receivedDateTime ge 1900-01-01T00:00:00Z and isRead eq true"
        );
    }

    #[test]
    fn words_kql_would_read_as_operators_are_searched_for() {
        let Plan::Keywords(query) = plan(&SearchCriteria {
            subject: Some("Do NOT -reply OR else".into()),
            from: Some("NEAR".into()),
            ..criteria()
        }) else {
            panic!("expected a $search");
        };
        assert_eq!(query, "from:near AND subject:(Do not reply or else)");
    }

    #[test]
    fn blank_text_is_not_a_search_term() {
        assert!(matches!(
            plan(&SearchCriteria {
                text: Some(" ( ) ".into()),
                ..criteria()
            }),
            Plan::Filter(_)
        ));
    }

    #[test]
    fn results_are_checked_for_what_kql_cannot_say() {
        let item = |seen: bool, date: i64| RemoteItem {
            received: Some(date),
            id: "m".into(),
            folders: vec![],
            thread: None,
            message_id: None,
            in_reply_to: vec![],
            references: vec![],
            subject: String::new(),
            from: None,
            to: vec![],
            cc: vec![],
            date,
            size: 0,
            flags: MessageFlags {
                seen,
                ..MessageFlags::default()
            },
            keywords: vec!["Red".into()],
            has_attachments: Some(false),
            preview: None,
            focused: None,
            priority: None,
            unsubscribe_hint: None,
            list_id: None,
            follow_up: None,
        };
        let want = SearchCriteria {
            unread: Some(true),
            keyword: Some("red".into()),
            since: Some(100),
            before: Some(200),
            ..criteria()
        };
        assert!(matches(&item(false, 150), &want));
        assert!(!matches(&item(true, 150), &want));
        assert!(!matches(&item(false, 99), &want));
        assert!(!matches(&item(false, 200), &want));
        assert!(!matches(
            &item(false, 150),
            &SearchCriteria {
                keyword: Some("blue".into()),
                ..criteria()
            }
        ));
    }
}
