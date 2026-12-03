//! `Email/query` filters and sorting (RFC 8621 §4.4).

use fluxmail_proto::SearchCriteria;
use serde_json::{Value, json};

use crate::email::format_utc;

/// Newest first, by arrival: stable, and the order lists show.
pub(crate) fn sort() -> Value {
    json!([{ "property": "receivedAt", "isAscending": false }])
}

/// The filter for the messages in `folder` (everywhere when `None`) that
/// match `criteria`. `null` when nothing restricts the query.
pub(crate) fn email_filter(folder: Option<&str>, criteria: &SearchCriteria) -> Value {
    let mut all: Vec<Value> = Vec::new();
    if let Some(folder) = folder {
        all.push(json!({ "inMailbox": folder }));
    }
    if let Some(text) = &criteria.text {
        all.push(json!({ "text": text }));
    }
    if let Some(from) = &criteria.from {
        all.push(json!({ "from": from }));
    }
    if let Some(to) = &criteria.to {
        all.push(json!({
            "operator": "OR",
            "conditions": [{ "to": to }, { "cc": to }, { "bcc": to }]
        }));
    }
    if let Some(subject) = &criteria.subject {
        all.push(json!({ "subject": subject }));
    }
    if let Some(body) = &criteria.body {
        all.push(json!({ "body": body }));
    }
    if let Some(since) = criteria.since {
        all.push(json!({ "after": format_utc(since) }));
    }
    if let Some(before) = criteria.before {
        all.push(json!({ "before": format_utc(before) }));
    }
    if let Some(unread) = criteria.unread {
        all.push(keyword_condition("$seen", !unread));
    }
    if let Some(flagged) = criteria.flagged {
        all.push(keyword_condition("$flagged", flagged));
    }
    if let Some(has_attachments) = criteria.has_attachments {
        all.push(json!({ "hasAttachment": has_attachments }));
    }
    if let Some(keyword) = &criteria.keyword {
        all.push(keyword_condition(&keyword.to_ascii_lowercase(), true));
    }
    match all.len() {
        0 => Value::Null,
        1 => all.pop().unwrap_or(Value::Null),
        _ => json!({ "operator": "AND", "conditions": all }),
    }
}

/// `filter` also requiring a mailbox other than `hidden`: for a message to
/// match, it must be in at least one mailbox not listed (RFC 8621 §4.4.1).
pub(crate) fn outside(filter: Value, hidden: &[String]) -> Value {
    if hidden.is_empty() {
        return filter;
    }
    let others = json!({ "inMailboxOtherThan": hidden });
    if filter.is_null() {
        others
    } else {
        json!({ "operator": "AND", "conditions": [filter, others] })
    }
}

/// A condition on one keyword: set, or not.
fn keyword_condition(keyword: &str, set: bool) -> Value {
    if set {
        json!({ "hasKeyword": keyword })
    } else {
        json!({ "notKeyword": keyword })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_restriction_is_a_null_filter() {
        assert_eq!(email_filter(None, &SearchCriteria::default()), Value::Null);
    }

    #[test]
    fn a_folder_alone_is_one_condition() {
        assert_eq!(
            email_filter(Some("m1"), &SearchCriteria::default()),
            json!({"inMailbox": "m1"})
        );
    }

    #[test]
    fn every_criterion_becomes_a_condition() {
        let criteria = SearchCriteria {
            text: Some("invoice".into()),
            from: Some("ada".into()),
            to: Some("bob".into()),
            subject: Some("Q3".into()),
            body: Some("total".into()),
            since: Some(1_700_000_000),
            before: Some(1_700_086_400),
            unread: Some(true),
            flagged: Some(false),
            has_attachments: Some(true),
            keyword: Some("Work".into()),
            ..SearchCriteria::default()
        };
        assert_eq!(
            email_filter(Some("m1"), &criteria),
            json!({"operator": "AND", "conditions": [
                {"inMailbox": "m1"},
                {"text": "invoice"},
                {"from": "ada"},
                {"operator": "OR", "conditions": [{"to": "bob"}, {"cc": "bob"}, {"bcc": "bob"}]},
                {"subject": "Q3"},
                {"body": "total"},
                {"after": "2023-11-14T22:13:20Z"},
                {"before": "2023-11-15T22:13:20Z"},
                {"notKeyword": "$seen"},
                {"notKeyword": "$flagged"},
                {"hasAttachment": true},
                {"hasKeyword": "work"}
            ]})
        );
    }

    #[test]
    fn read_and_flagged_mean_the_keyword_is_set() {
        let criteria = SearchCriteria {
            unread: Some(false),
            ..SearchCriteria::default()
        };
        assert_eq!(
            email_filter(None, &criteria),
            json!({"hasKeyword": "$seen"})
        );
    }
}
