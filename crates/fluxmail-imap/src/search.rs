//! `SEARCH` commands for the criteria the engine's search takes.

use fluxmail_engine::{RemoteError, SessionFeatures};
use fluxmail_proto::SearchCriteria;

use crate::command::{Command, quote};
use crate::datetime;
use crate::error::protocol;
use crate::store::is_keyword;

/// What a search asks the server to hand back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Return {
    /// Every hit: `RETURN (ALL)` where the server has ESEARCH.
    All,
    /// The count and the newest `n` hits, in the order of the mailbox
    /// (`RETURN (COUNT PARTIAL -1:-n)`, RFC 9394).
    Newest(u32),
    /// Keeps the newest `n` hits for the next command to name as `$`
    /// (`RETURN (SAVE PARTIAL -1:-n)`, RFC 5182 and RFC 9394). `COUNT` is
    /// left out: with it the saved result would be every hit, not the
    /// window.
    SaveNewest(u32),
    /// Every hit, the newest date first (`UID SORT (REVERSE DATE)`,
    /// RFC 5256). The charset RFC 5256 requires is always `UTF-8`.
    ByDate,
    /// The `n` newest hits by date, cut by the server (`UID SORT RETURN
    /// (PARTIAL 1:n) (REVERSE DATE)`, RFC 5267 ESORT and CONTEXT=SORT).
    NewestByDate(u32),
}

/// A search the session sends, and what to do with its answer that the
/// server cannot do itself.
pub(crate) struct Search<'a> {
    pub(crate) command: Command<'a>,
    /// Filter the hits by whether they hold an attachment (the server
    /// cannot say; Gmail can, and gets it in the command).
    pub(crate) attachments: Option<bool>,
}

/// `UID SEARCH` (or `UID SORT`) for `criteria`, with every given criterion
/// required, and `returning` as what comes back. Text outside ASCII goes as
/// a literal under `CHARSET UTF-8`, or plain UTF-8 when the session enabled
/// UTF8=ACCEPT. On Gmail the `text` criterion is Gmail's own search
/// (`X-GM-RAW`), which also takes the attachment filter.
pub(crate) fn command<'a>(
    criteria: &'a SearchCriteria,
    features: SessionFeatures,
    returning: Return,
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

    let mut command = match returning {
        Return::ByDate => Command::new("UID SORT").arg("(REVERSE DATE) UTF-8"),
        Return::NewestByDate(count) => Command::new("UID SORT")
            .arg(&format!("RETURN (PARTIAL 1:{count}) (REVERSE DATE) UTF-8")),
        Return::All => {
            let search = Command::new("UID SEARCH");
            if features.esearch {
                search.arg("RETURN (ALL)")
            } else {
                search
            }
        }
        Return::Newest(count) => {
            Command::new("UID SEARCH").arg(&format!("RETURN (COUNT PARTIAL -1:-{count})"))
        }
        Return::SaveNewest(count) => {
            Command::new("UID SEARCH").arg(&format!("RETURN (SAVE PARTIAL -1:-{count})"))
        }
    };
    if wide && !utf8 && !matches!(returning, Return::ByDate | Return::NewestByDate(_)) {
        command = command.arg("CHARSET UTF-8");
    }

    add_criteria(command, criteria, features)
}

/// `ESEARCH IN (mailboxes (...))` for `criteria` (MULTISEARCH, RFC 7377): every
/// hit, uid and mailbox, of each of the mailboxes named as the server takes
/// them, none of them selected. The answer is one `ESEARCH` for each
/// mailbox with hits.
pub(crate) fn command_in<'a>(
    criteria: &'a SearchCriteria,
    features: SessionFeatures,
    mailboxes: &[String],
) -> Result<Search<'a>, RemoteError> {
    let mut command = Command::new("ESEARCH").arg("IN (mailboxes (");
    for (at, mailbox) in mailboxes.iter().enumerate() {
        command = if at == 0 {
            command.raw(&quote(mailbox)?)
        } else {
            command.mailbox(mailbox)?
        };
    }
    command = command.raw("))").arg("RETURN (ALL)");
    let wide = [
        &criteria.text,
        &criteria.from,
        &criteria.to,
        &criteria.subject,
        &criteria.body,
    ]
    .iter()
    .filter_map(|text| text.as_deref())
    .any(|text| !text.is_ascii());
    if wide && !features.utf8_accept {
        command = command.arg("CHARSET UTF-8");
    }
    add_criteria(command, criteria, features)
}

/// `command` with the keys of `criteria`, each required.
fn add_criteria<'a>(
    mut command: Command<'a>,
    criteria: &'a SearchCriteria,
    features: SessionFeatures,
) -> Result<Search<'a>, RemoteError> {
    let utf8 = features.utf8_accept;
    let mut any = false;
    // FUZZY (RFC 6203) goes before each text key the server may match
    // approximately; a server without it, and Gmail's own search, match as
    // they always do.
    let fuzzy = if criteria.fuzzy && features.fuzzy_search {
        "FUZZY "
    } else {
        ""
    };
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
        command = command.arg(&format!("{fuzzy}TEXT")).string(text, utf8)?;
        any = true;
    }
    if let Some(from) = &criteria.from {
        command = command.arg(&format!("{fuzzy}FROM")).string(from, utf8)?;
        any = true;
    }
    if let Some(to) = &criteria.to {
        // Any recipient: `To`, `Cc` or `Bcc`.
        command = command
            .arg(&format!("{fuzzy}OR OR TO"))
            .string(to, utf8)?
            .arg("CC")
            .string(to, utf8)?
            .arg("BCC")
            .string(to, utf8)?;
        any = true;
    }
    if let Some(subject) = &criteria.subject {
        command = command
            .arg(&format!("{fuzzy}SUBJECT"))
            .string(subject, utf8)?;
        any = true;
    }
    if let Some(body) = &criteria.body {
        command = command.arg(&format!("{fuzzy}BODY")).string(body, utf8)?;
        any = true;
    }
    // Date keys compare calendar days in a zone the client does not know, so
    // each asks for every day the moment may fall on, and the engine leaves
    // out what lies past the moment itself.
    //
    // The save date (SAVEDATE, RFC 8514); a server without it knows only
    // the internal date, which is what the engine stores as the save date
    // of a message whose server says none.
    if let Some(since) = criteria.saved_since {
        let key = if features.savedate {
            "SAVEDSINCE"
        } else {
            "SINCE"
        };
        command = command.arg(&format!("{key} {}", first_day(since)));
        any = true;
    }
    if let Some(before) = criteria.saved_before {
        let key = if features.savedate {
            "SAVEDBEFORE"
        } else {
            "BEFORE"
        };
        command = command.arg(&format!("{key} {}", day_after(before)));
        any = true;
    }
    // Ages go to the server as they are (WITHIN, RFC 5032); the engine turns
    // them into dates for a server without it, so one that arrives here
    // anyway is a mistake to report, not to guess at.
    for (key, age) in [
        ("OLDER", criteria.older_than),
        ("YOUNGER", criteria.younger_than),
    ] {
        if let Some(seconds) = age {
            if !features.within {
                return Err(protocol(format!(
                    "the server does not offer WITHIN for {key} {seconds}"
                )));
            }
            command = command.arg(&format!("{key} {seconds}"));
            any = true;
        }
    }
    if let Some(since) = criteria.since {
        command = command.arg(&format!("SENTSINCE {}", first_day(since)));
        any = true;
    }
    if let Some(before) = criteria.before {
        command = command.arg(&format!("SENTBEFORE {}", day_after(before)));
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

/// How far the clocks of the world are behind and ahead of UTC, in seconds.
const FARTHEST_BEHIND: i64 = 12 * 60 * 60;
const FARTHEST_AHEAD: i64 = 14 * 60 * 60;

/// The earliest day it is anywhere at `since`: a `SINCE` key takes that day
/// in.
fn first_day(since: i64) -> String {
    date(since.saturating_sub(FARTHEST_BEHIND))
}

/// The day after the latest one it is anywhere just ahead of `before`: a
/// `BEFORE` key leaves the day it names out.
fn day_after(before: i64) -> String {
    const DAY: i64 = 24 * 60 * 60;
    date(before.saturating_add(FARTHEST_AHEAD + DAY - 1))
}

/// The date of `seconds` as search keys take it (`7-Feb-2024`).
fn date(seconds: i64) -> String {
    let full = datetime::format(seconds);
    full.split(' ').next().unwrap_or_default().to_owned()
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::{RemoteErrorKind, SessionFeatures};
    use fluxmail_proto::SearchCriteria;

    use super::{Return, command};

    fn line(criteria: &SearchCriteria, features: SessionFeatures) -> String {
        command(criteria, features, Return::All)
            .unwrap()
            .command
            .line()
    }

    fn line_returning(
        criteria: &SearchCriteria,
        features: SessionFeatures,
        returning: Return,
    ) -> String {
        command(criteria, features, returning)
            .unwrap()
            .command
            .line()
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
            ..SearchCriteria::default()
        };
        assert_eq!(
            line(&criteria, SessionFeatures::default()),
            "UID SEARCH TEXT \"invoice\" FROM \"ann@example.org\" \
OR OR TO \"bob@example.org\" CC \"bob@example.org\" BCC \"bob@example.org\" \
SUBJECT \"Q1\" BODY \"total\" SENTSINCE 07-Feb-2024 SENTBEFORE 07-Mar-2024 \
UNSEEN UNFLAGGED KEYWORD $label1"
        );
    }

    #[test]
    fn dates_take_in_every_day_the_moment_falls_on_somewhere() {
        // Midnight UTC, 6 March 2024: still the 5th in the west, and the
        // second before it already the 6th in the east.
        let midnight = Some(1_709_683_200);
        let criteria = SearchCriteria {
            since: midnight,
            before: midnight,
            ..SearchCriteria::default()
        };
        assert_eq!(
            line(&criteria, SessionFeatures::default()),
            "UID SEARCH SENTSINCE 05-Mar-2024 SENTBEFORE 07-Mar-2024"
        );
    }

    #[test]
    fn save_dates_use_savedate_keys_or_fall_back_to_the_internal_date() {
        let criteria = SearchCriteria {
            saved_since: Some(1_707_307_200),
            saved_before: Some(1_709_640_000),
            ..SearchCriteria::default()
        };
        let savedate = SessionFeatures {
            savedate: true,
            ..SessionFeatures::default()
        };
        assert_eq!(
            line(&criteria, savedate),
            "UID SEARCH SAVEDSINCE 07-Feb-2024 SAVEDBEFORE 07-Mar-2024"
        );
        assert_eq!(
            line(&criteria, SessionFeatures::default()),
            "UID SEARCH SINCE 07-Feb-2024 BEFORE 07-Mar-2024"
        );
    }

    #[test]
    fn ages_go_to_a_within_server_and_are_refused_without_it() {
        let criteria = SearchCriteria {
            older_than: Some(86_400),
            younger_than: Some(604_800),
            ..SearchCriteria::default()
        };
        let within = SessionFeatures {
            within: true,
            ..SessionFeatures::default()
        };
        assert_eq!(
            line(&criteria, within),
            "UID SEARCH OLDER 86400 YOUNGER 604800"
        );
        let error = command(&criteria, SessionFeatures::default(), Return::All)
            .err()
            .unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
    }

    #[test]
    fn fuzzy_marks_each_text_key_only_where_the_server_has_it() {
        let criteria = SearchCriteria {
            text: Some("invoice".to_owned()),
            to: Some("bob".to_owned()),
            subject: Some("Q1".to_owned()),
            unread: Some(true),
            fuzzy: true,
            ..SearchCriteria::default()
        };
        let fuzzy = SessionFeatures {
            fuzzy_search: true,
            ..SessionFeatures::default()
        };
        assert_eq!(
            line(&criteria, fuzzy),
            "UID SEARCH FUZZY TEXT \"invoice\" FUZZY OR OR TO \"bob\" CC \"bob\" BCC \"bob\" \
FUZZY SUBJECT \"Q1\" UNSEEN"
        );
        assert_eq!(
            line(&criteria, SessionFeatures::default()),
            "UID SEARCH TEXT \"invoice\" OR OR TO \"bob\" CC \"bob\" BCC \"bob\" \
SUBJECT \"Q1\" UNSEEN"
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
        let search = command(&criteria, gmail, Return::All).unwrap();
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
        let search = command(&criteria, SessionFeatures::default(), Return::All).unwrap();
        assert_eq!(search.command.line(), "UID SEARCH ALL");
        assert_eq!(search.attachments, Some(true));
    }

    #[test]
    fn a_keyword_that_is_no_atom_is_refused() {
        let criteria = SearchCriteria {
            keyword: Some("two words".to_owned()),
            ..SearchCriteria::default()
        };
        assert!(command(&criteria, SessionFeatures::default(), Return::All).is_err());
    }

    #[test]
    fn the_newest_hits_are_asked_for_as_a_window_from_the_end() {
        let criteria = SearchCriteria {
            unread: Some(true),
            ..SearchCriteria::default()
        };
        let features = SessionFeatures::default();
        assert_eq!(
            line_returning(&criteria, features, Return::Newest(50)),
            "UID SEARCH RETURN (COUNT PARTIAL -1:-50) UNSEEN"
        );
        assert_eq!(
            line_returning(&criteria, features, Return::SaveNewest(50)),
            "UID SEARCH RETURN (SAVE PARTIAL -1:-50) UNSEEN"
        );
    }

    #[test]
    fn a_sort_names_its_charset_even_for_ascii_and_never_prefixes_a_second() {
        let ascii = SearchCriteria {
            from: Some("ann@example.org".to_owned()),
            ..SearchCriteria::default()
        };
        let features = SessionFeatures::default();
        assert_eq!(
            line_returning(&ascii, features, Return::ByDate),
            "UID SORT (REVERSE DATE) UTF-8 FROM \"ann@example.org\""
        );
        let wide = SearchCriteria {
            subject: Some("Grüße".to_owned()),
            ..SearchCriteria::default()
        };
        assert_eq!(
            line_returning(&wide, features, Return::ByDate),
            "UID SORT (REVERSE DATE) UTF-8 SUBJECT {7}"
        );
    }
}
