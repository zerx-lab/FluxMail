//! What real servers refuse or garble, and what the session makes of it.

use fluxmail_engine::RemoteMessage;

use super::*;

const UNREADABLE: &str = "<TAG> NO Some messages could not be FETCHed (Failure)\r\n";

/// A command answered with `lines` and a plain `OK`.
fn answered(command: &str, lines: &str) -> Step {
    expect(command, &format!("{lines}<TAG> OK Completed\r\n"))
}

fn uids_of(messages: &[RemoteMessage]) -> Vec<u32> {
    messages.iter().map(|message| message.uid).collect()
}

#[test]
fn a_refused_lsub_or_namespace_costs_only_that_feature() {
    let list = "* LIST () \"/\" \"INBOX\"\r\n* LIST () \"/\" \"Work\"\r\n";
    let steps = vec![
        answered("LIST \"\" \"*\"", list),
        expect("LSUB \"\" \"*\"", "<TAG> BAD LSUB failed\r\n"),
        refused_status("\"INBOX\""),
        refused_status("\"Work\""),
        expect("NAMESPACE", "<TAG> NO Not now\r\n"),
        // Neither is asked for again.
        answered("LIST \"\" \"*\"", list),
        refused_status("\"INBOX\""),
        refused_status("\"Work\""),
    ];
    after_login_with("NAMESPACE", steps, |session| {
        for _ in 0..2 {
            let listed = session.list().unwrap();
            assert_eq!(listed.len(), 2);
            assert!(
                listed
                    .iter()
                    .all(|mailbox| mailbox.subscribed.is_none() && !mailbox.shared)
            );
        }
    });
}

#[test]
fn abandoning_an_imap_search_skips_the_next_message_limit_window() {
    let steps = vec![
        expect(
            "UID SEARCH ALL",
            "* SEARCH 104\r\n<TAG> OK [MESSAGELIMIT 1 104] Partial\r\n",
        ),
        answered("UID SEARCH ALL", "* SEARCH 105\r\n"),
    ];
    after_login_with("MESSAGELIMIT=1", steps, |session| {
        let criteria = fluxmail_proto::SearchCriteria::default();
        let first = std::cell::Cell::new(true);
        session
            .search_newest_while(&criteria, 2, &|| first.replace(false))
            .unwrap();
        assert_eq!(session.search_newest(&criteria, 2).unwrap(), [105]);
    });
}

#[test]
fn a_message_limit_is_paged_through_from_the_highest_uid_down() {
    let fetch = |set: &str| format!("UID FETCH {set} {ENVELOPE_QUERY}");
    let steps = vec![
        // Arrivals: the limit named in the completion, then, beside another
        // code, in an untagged status.
        expect(
            &fetch("101:*"),
            &format!(
                "{}<TAG> NO [MESSAGELIMIT 1 104] Partial\r\n",
                envelope_104()
            ),
        ),
        answered(
            &fetch("101:103"),
            &format!("{}* NO [MESSAGELIMIT 1 103] Partial\r\n", envelope_103()),
        ),
        answered(&fetch("101:102"), ""),
        // A search that only says a limit was reached.
        expect(
            "UID SEARCH UID 1:*",
            "* SEARCH 104\r\n<TAG> NO [LIMIT] Too many\r\n",
        ),
        answered("UID SEARCH UID 1:103", "* SEARCH 103\r\n"),
        // Flags.
        expect(
            "UID FETCH 103:104 (UID FLAGS)",
            "* 4 FETCH (UID 104 FLAGS ())\r\n<TAG> OK [MESSAGELIMIT 1 104] Partial\r\n",
        ),
        answered(
            "UID FETCH 103:103 (UID FLAGS)",
            "* 3 FETCH (UID 103 FLAGS ())\r\n",
        ),
        // The first window: searched in pages, fetched in sets of one.
        expect(SELECT_INBOX, &select_reply(2)),
        expect(
            "UID SEARCH ALL",
            "* SEARCH 104\r\n<TAG> OK [MESSAGELIMIT 1 104] Partial\r\n",
        ),
        expect(
            "UID SEARCH ALL UID 1:103",
            "* SEARCH 103\r\n<TAG> OK [MESSAGELIMIT 1 103] Partial\r\n",
        ),
        answered(&fetch("103"), &envelope_103()),
        answered(&fetch("104"), &envelope_104()),
    ];
    after_login_with("MESSAGELIMIT=1", steps, |session| {
        assert_eq!(uids_of(&session.fetch_from(101).unwrap()), [103, 104]);
        assert_eq!(session.search_uids(1..=u32::MAX).unwrap(), [103, 104]);
        let flags = session.fetch_flags(103..=104, None).unwrap();
        assert_eq!(flags.len(), 2);
        session.select("INBOX").unwrap();
        assert_eq!(uids_of(&session.fetch_newest(2).unwrap()), [103, 104]);
    });
}

#[test]
fn a_range_refused_whole_for_the_limit_is_listed_and_fetched_in_sets() {
    let fetch = |set: &str| format!("UID FETCH {set} {ENVELOPE_QUERY}");
    let flags = |uid: u32| format!("* {uid} FETCH (UID {uid} FLAGS ())\r\n");
    let steps = vec![
        // Refused outright, as Yahoo does in UID mode.
        expect(&fetch("101:*"), "<TAG> NO [LIMIT] Too many\r\n"),
        answered("UID SEARCH UID 101:*", "* SEARCH 103 104\r\n"),
        answered(&fetch("103"), &envelope_103()),
        answered(&fetch("104"), &envelope_104()),
        expect("UID FETCH 101:104 (UID FLAGS)", "<TAG> NO [LIMIT] No\r\n"),
        answered("UID SEARCH UID 101:104", "* SEARCH 103 104\r\n"),
        answered("UID FETCH 103 (UID FLAGS)", &flags(103)),
        answered("UID FETCH 104 (UID FLAGS)", &flags(104)),
    ];
    after_login_with("MESSAGELIMIT=1", steps, |session| {
        assert_eq!(uids_of(&session.fetch_from(101).unwrap()), [103, 104]);
        assert_eq!(session.fetch_flags(101..=104, None).unwrap().len(), 2);
    });
}

#[test]
fn a_limit_refusal_after_fewer_answers_than_the_limit_names_no_position() {
    let fetch = |set: &str| format!("UID FETCH {set} {ENVELOPE_QUERY}");
    let steps = vec![
        // Cut off from the lowest up: nothing says where the server stopped.
        expect(
            &fetch("103:*"),
            &format!("{}<TAG> NO [LIMIT] Slow down\r\n", envelope_103()),
        ),
        answered("UID SEARCH UID 103:*", "* SEARCH 103 104\r\n"),
        answered(&fetch("104"), &envelope_104()),
    ];
    after_login_with("MESSAGELIMIT=2", steps, |session| {
        assert_eq!(uids_of(&session.fetch_from(103).unwrap()), [103, 104]);
    });
}

#[test]
fn a_range_above_the_message_limit_is_marked_read_in_sets() {
    let steps = vec![
        expect(
            "UID SEARCH UID 1:104",
            "* SEARCH 104\r\n<TAG> OK [MESSAGELIMIT 1 104] Partial\r\n",
        ),
        answered("UID SEARCH UID 1:103", "* SEARCH 103\r\n"),
        answered("UID STORE 103 +FLAGS.SILENT (\\Seen)", ""),
        answered("UID STORE 104 +FLAGS.SILENT (\\Seen)", ""),
    ];
    after_login_with("MESSAGELIMIT=1", steps, |session| {
        session.mark_seen(1..=104).unwrap();
    });
}

#[test]
fn a_conversation_is_searched_for_past_the_message_limit() {
    let search = "UID SEARCH OR OR HEADER Message-ID \"<a@x>\" HEADER References \"<a@x>\" \
HEADER In-Reply-To \"<a@x>\"";
    let steps = vec![
        expect(
            search,
            "* SEARCH 104\r\n<TAG> OK [MESSAGELIMIT 1 104] Partial\r\n",
        ),
        answered(&format!("{search} UID 1:103"), "* SEARCH 103\r\n"),
        // A mailbox above the limit cannot be threaded (RFC 9738).
        expect(
            "UID THREAD REFERENCES UTF-8 ALL",
            "<TAG> NO [MESSAGELIMIT 1] Too many\r\n",
        ),
    ];
    after_login_with("THREAD=REFERENCES MESSAGELIMIT=1", steps, |session| {
        let ids = ["a@x".to_owned()];
        assert_eq!(session.search_thread(&ids).unwrap(), [103, 104]);
    });
}

#[test]
fn a_refused_uid_search_is_answered_by_fetching_the_uids_from_then_on() {
    let steps = vec![
        expect(
            "UID SEARCH UID 101:104",
            "<TAG> BAD invalid command or parameters\r\n",
        ),
        answered(
            "UID FETCH 101:104 (UID)",
            "* 1 FETCH (UID 101)\r\n* 3 FETCH (UID 103)\r\n",
        ),
        answered("UID FETCH 102:* (UID)", "* 3 FETCH (UID 103)\r\n"),
    ];
    after_login(steps, |session| {
        assert_eq!(session.search_uids(101..=104).unwrap(), [101, 103]);
        assert_eq!(session.search_uids(102..=u32::MAX).unwrap(), [103]);
    });
}

#[test]
fn one_unreadable_message_does_not_keep_the_others_from_being_fetched() {
    let fetch = |set: &str| format!("UID FETCH {set} {ENVELOPE_QUERY}");
    let steps = vec![
        expect(&fetch("103:*"), &format!("{}{UNREADABLE}", envelope_103())),
        answered("UID SEARCH UID 103:*", "* SEARCH 103 104 105\r\n"),
        expect(&fetch("104:105"), UNREADABLE),
        answered(&fetch("104"), &envelope_104()),
        expect(&fetch("105"), UNREADABLE),
        // The unreadable one alone: the server still gives another, so it
        // is the message that is refused.
        expect(&fetch("105:*"), UNREADABLE),
        answered("UID SEARCH UID 105:*", "* SEARCH 105\r\n"),
        expect(&fetch("105"), UNREADABLE),
        answered("UID SEARCH UID 1:*", "* SEARCH 104 105\r\n"),
        answered(&fetch("104"), &envelope_104()),
    ];
    after_login(steps, |session| {
        assert_eq!(uids_of(&session.fetch_from(103).unwrap()), [103, 104]);
        assert!(session.fetch_from(105).unwrap().is_empty());
    });
}

#[test]
fn highestmodseq_counts_only_with_condstore() {
    let reply =
        select_reply(2).replace("<TAG> OK", "* OK [HIGHESTMODSEQ 4054] Highest\r\n<TAG> OK");
    after_login(vec![expect(SELECT_INBOX, &reply)], |session| {
        assert_eq!(session.select("INBOX").unwrap().highest_mod_seq, None);
    });
}

#[test]
fn a_part_without_a_type_is_a_file_of_an_unknown_kind() {
    let steps = vec![answered(
        "UID FETCH 101 BODYSTRUCTURE",
        "* 1 FETCH (UID 101 BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 5 1)\
(\"RELATED\" NIL (\"ATTACHMENT\" NIL) NIL) \"MIXED\"))\r\n",
    )];
    after_login(steps, |session| {
        let root = session.fetch_structure(101).unwrap().unwrap();
        let types: Vec<&str> = root
            .parts
            .iter()
            .map(|part| part.mime_type.as_str())
            .collect();
        assert_eq!(types, ["text/plain", "application/octet-stream"]);
    });
}
