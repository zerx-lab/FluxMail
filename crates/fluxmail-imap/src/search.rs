//! `SEARCH` commands for the criteria the engine's search takes.

use fluxmail_engine::{RemoteError, SessionFeatures};
use fluxmail_proto::SearchCriteria;

use crate::command::Command;
use crate::datetime;
use crate::error::protocol;
use crate::store::is_keyword;

/// A search the session sends, and what to do with its answer that the
/// server cannot do itself.
pub(crate) struct Search<'a> {
    pub(crate) command: Command<'a>,
    /// Filter the hits by whether they hold an attachment (the server
    /// cannot say; Gmail can, and gets it in the command).
    pub(crate) attachments: Option<bool>,
}

/// `UID SEARCH` for `criteria`, with every given criterion required. Text
/// outside ASCII goes as a literal under `CHARSET UTF-8`, or plain UTF-8
/// when the session enabled UTF8=ACCEPT. On Gmail the `text` criterion is
/// Gmail's own search (`X-GM-RAW`), which also takes the attachment filter.
pub(crate) fn command<'a>(
    criteria: &'a SearchCriteria,
    features: SessionFeatures,
) -> Result<Search<'a>, RemoteError> {
    let utf8 = features.utf8_accept;
    let texts = [
        &criteria.text,
        &criteria.from,
        &criteria.to,
        &criteria.subject,
        &criteria.body,
    ];
    let wide = texts
        .iter()
        .filter_map(|text| text.as_deref())
        .any(|text| !text.is_ascii());

    let mut command = Command::new("UID SEARCH");
    if features.esearch {
        command = command.arg("RETURN (ALL)");
    }
    if wide && !utf8 {
        command = command.arg("CHARSET UTF-8");
    }

    let mut any = false;
    let mut attachments = criteria.has_attachments;
    if features.gmail && (criteria.text.is_some() || criteria.has_attachments.is_some()) {
        // Gmail searches `text` and the attachment filter in one go.
        let filter = match criteria.has_attachments {
            Some(true) => Some("has:attachment"),
            Some(false) => Some("-has:attachment"),
            None => None,
        };
        let raw = [criteria.text.as_deref(), filter]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        attachments = None;
        command = command.arg("X-GM-RAW").string(raw, utf8)?;
        any = true;
    } else if let Some(text) = &criteria.text {
        command = command.arg("TEXT").string(text, utf8)?;
        any = true;
    }
    if let Some(from) = &criteria.from {
        command = command.arg("FROM").string(from, utf8)?;
        any = true;
    }
    if let Some(to) = &criteria.to {
        // Any recipient: `To`, `Cc` or `Bcc`.
        command = command
            .arg("OR OR TO")
            .string(to, utf8)?
            .arg("CC")
            .string(to, utf8)?
            .arg("BCC")
            .string(to, utf8)?;
        any = true;
    }
    if let Some(subject) = &criteria.subject {
        command = command.arg("SUBJECT").string(subject, utf8)?;
        any = true;
    }
    if let Some(body) = &criteria.body {
        command = command.arg("BODY").string(body, utf8)?;
        any = true;
    }
    if let Some(since) = criteria.since {
        command = command.arg(&format!("SENTSINCE {}", date(since)));
        any = true;
    }
    if let Some(before) = criteria.before {
        command = command.arg(&format!("SENTBEFORE {}", date(before)));
        any = true;
    }
    if let Some(unread) = criteria.unread {
        command = command.arg(if unread { "UNSEEN" } else { "SEEN" });
        any = true;
    }
    if let Some(flagged) = criteria.flagged {
        command = command.arg(if flagged { "FLAGGED" } else { "UNFLAGGED" });
        any = true;
    }
    if let Some(keyword) = &criteria.keyword {
        if !is_keyword(keyword) {
            return Err(protocol(format!(
                "{keyword:?} is not a keyword IMAP can search"
            )));
        }
        command = command.arg(&format!("KEYWORD {keyword}"));
        any = true;
    }
    if !any {
        command = command.arg("ALL");
    }
    Ok(Search {
        command,
        attachments,
    })
}

/// The date of `seconds` as search keys take it (`7-Feb-2024`).
fn date(seconds: i64) -> String {
    let full = datetime::format(seconds);
    full.split(' ').next().unwrap_or_default().to_owned()
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::SessionFeatures;
    use fluxmail_proto::SearchCriteria;

    use super::command;

    fn line(criteria: &SearchCriteria, features: SessionFeatures) -> String {
        command(criteria, features).unwrap().command.line()
    }

    #[test]
    fn no_criteria_means_everything() {
        assert_eq!(
            line(&SearchCriteria::default(), SessionFeatures::default()),
            "UID SEARCH ALL"
        );
    }

    #[test]
    fn every_criterion_must_hold() {
        let criteria = SearchCriteria {
            text: Some("invoice".to_owned()),
            from: Some("ann@example.org".to_owned()),
            to: Some("bob@example.org".to_owned()),
            subject: Some("Q1".to_owned()),
            body: Some("total".to_owned()),
            since: Some(1_707_339_145),
            before: Some(1_709_645_400),
            unread: Some(true),
            flagged: Some(false),
            keyword: Some("$label1".to_owned()),
            has_attachments: None,
        };
        assert_eq!(
            line(&criteria, SessionFeatures::default()),
            "UID SEARCH TEXT \"invoice\" FROM \"ann@example.org\" \
OR OR TO \"bob@example.org\" CC \"bob@example.org\" BCC \"bob@example.org\" \
SUBJECT \"Q1\" BODY \"total\" SENTSINCE 07-Feb-2024 SENTBEFORE 05-Mar-2024 \
UNSEEN UNFLAGGED KEYWORD $label1"
        );
    }

    #[test]
    fn esearch_servers_get_a_compact_answer_asked_for() {
        let features = SessionFeatures {
            esearch: true,
            ..SessionFeatures::default()
        };
        let criteria = SearchCriteria {
            unread: Some(false),
            ..SearchCriteria::default()
        };
        assert_eq!(line(&criteria, features), "UID SEARCH RETURN (ALL) SEEN");
    }

    #[test]
    fn text_outside_ascii_is_a_literal_under_a_charset() {
        let criteria = SearchCriteria {
            subject: Some("Grüße".to_owned()),
            ..SearchCriteria::default()
        };
        assert_eq!(
            line(&criteria, SessionFeatures::default()),
            "UID SEARCH CHARSET UTF-8 SUBJECT {7}"
        );
        let utf8 = SessionFeatures {
            utf8_accept: true,
            ..SessionFeatures::default()
        };
        assert_eq!(line(&criteria, utf8), "UID SEARCH SUBJECT \"Grüße\"");
    }

    #[test]
    fn gmail_searches_text_with_its_own_syntax() {
        let gmail = SessionFeatures {
            gmail: true,
            ..SessionFeatures::default()
        };
        let criteria = SearchCriteria {
            text: Some("from:ann larger:5M".to_owned()),
            has_attachments: Some(true),
            unread: Some(true),
            ..SearchCriteria::default()
        };
        let search = command(&criteria, gmail).unwrap();
        assert_eq!(
            search.command.line(),
            "UID SEARCH X-GM-RAW \"from:ann larger:5M has:attachment\" UNSEEN"
        );
        assert_eq!(search.attachments, None);

        let only_attachments = SearchCriteria {
            has_attachments: Some(false),
            ..SearchCriteria::default()
        };
        assert_eq!(
            line(&only_attachments, gmail),
            "UID SEARCH X-GM-RAW \"-has:attachment\""
        );
    }

    #[test]
    fn other_servers_filter_attachments_after_the_search() {
        let criteria = SearchCriteria {
            has_attachments: Some(true),
            ..SearchCriteria::default()
        };
        let search = command(&criteria, SessionFeatures::default()).unwrap();
        assert_eq!(search.command.line(), "UID SEARCH ALL");
        assert_eq!(search.attachments, Some(true));
    }

    #[test]
    fn a_keyword_that_is_no_atom_is_refused() {
        let criteria = SearchCriteria {
            keyword: Some("two words".to_owned()),
            ..SearchCriteria::default()
        };
        assert!(command(&criteria, SessionFeatures::default()).is_err());
    }
}
