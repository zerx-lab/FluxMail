//! UIDONLY (RFC 9586): once the session enabled it, no command carries a
//! message number. The server plays one that answers any command that does
//! with `BAD [UIDREQUIRED]` and fails the script at its end
//! ([`Step::RequireUids`]).

use fluxmail_proto::SearchCriteria;

use super::*;

fn enabled() -> Step {
    expect(
        "ENABLE UIDONLY",
        "* ENABLED UIDONLY\r\n<TAG> OK Enabled\r\n",
    )
}

/// [`after_login_with`] a server that offers `extensions`, takes the
/// session's `ENABLE UIDONLY` and refuses message numbers from then on.
fn after_enabled(
    extensions: &str,
    steps: Vec<Step>,
    test: impl FnOnce(&mut ImapSession),
) -> Vec<String> {
    let mut script = vec![enabled(), Step::RequireUids];
    script.extend(steps);
    after_login_with(extensions, script, test)
}

/// What a server answers a fetch with under UIDONLY: `UIDFETCH`, numbered
/// by uid, and without the `UID` item.
fn uid_envelope(uid: u32, flags: &str, date: &str, size: u32, header: &str) -> String {
    envelope(uid, uid, flags, date, size, header).replacen(
        &format!("* {uid} FETCH (UID {uid} "),
        &format!("* {uid} UIDFETCH ("),
        1,
    )
}

fn uid_envelope_103() -> String {
    uid_envelope(
        103,
        "\\Seen \\Flagged",
        " 7-Feb-2024 21:52:25 +0100",
        2048,
        HEADER_103,
    )
}

fn uid_envelope_104() -> String {
    uid_envelope(104, "", "05-Mar-2024 08:30:00 -0500", 512, HEADER_104)
}

fn unread() -> SearchCriteria {
    SearchCriteria {
        unread: Some(true),
        ..SearchCriteria::default()
    }
}

#[test]
fn uidonly_is_enabled_after_login() {
    after_login_with("UIDONLY", vec![enabled()], |session| {
        assert!(session.features().uidonly)
    });
}

#[test]
fn a_server_that_does_not_enable_it_keeps_message_numbers() {
    let steps = vec![
        expect("ENABLE UIDONLY", "<TAG> NO Not now\r\n"),
        expect(SELECT_INBOX, &select_reply(4)),
        expect(
            &format!("FETCH 4:* {ENVELOPE_QUERY}"),
            &format!("{}<TAG> OK Fetch completed\r\n", envelope_104()),
        ),
    ];
    after_login_with("UIDONLY", steps, |session| {
        assert!(!session.features().uidonly);
        session.select("INBOX").unwrap();
        assert_eq!(session.fetch_newest(1).unwrap().len(), 1);
    });
}

#[test]
fn a_whole_sync_sends_no_message_number() {
    let query = ENVELOPE_QUERY.replace("])", "] MODSEQ)");
    let raw = "From: bob@example.org\r\nSubject: Re: Hello\r\n\r\nSee you.\r\n";
    let steps = vec![
        expect(SELECT_INBOX_CONDSTORE, &select_reply(2)),
        // Initial: the newest two are named by a search, not counted from
        // the size of the mailbox.
        expect(
            "UID SEARCH RETURN (COUNT PARTIAL -1:-2) ALL",
            "* ESEARCH (TAG \"x\") UID COUNT 2 PARTIAL (-1:-2 103:104)\r\n\
<TAG> OK Search completed\r\n",
        ),
        expect(
            &format!("UID FETCH 103:104 {query}"),
            &format!(
                "{}{}<TAG> OK Fetch completed\r\n",
                uid_envelope_104(),
                uid_envelope_103()
            ),
        ),
        // Incremental: what is new, and what changed.
        expect(
            &format!("UID FETCH 105:* {query}"),
            &format!(
                "* 103 UIDFETCH (FLAGS (\\Seen) MODSEQ (9100))\r\n* 3 EXISTS\r\n{}\
<TAG> OK Fetch completed\r\n",
                uid_envelope(105, "", "06-Mar-2024 09:00:00 +0000", 300, HEADER_104)
            ),
        ),
        expect(
            "UID FETCH 103:105 (UID FLAGS) (CHANGEDSINCE 9000)",
            "* 103 UIDFETCH (FLAGS (\\Seen \\Flagged $Junk) MODSEQ (9100))\r\n\
* 105 UIDFETCH (UID 105 FLAGS (\\Seen) MODSEQ (9101))\r\n<TAG> OK Fetch completed\r\n",
        ),
        // Deleting: the server announces the uid it removed.
        expect(
            "UID STORE 103 +FLAGS.SILENT (\\Deleted)",
            "<TAG> OK Store completed\r\n",
        ),
        expect(
            "UID EXPUNGE 103",
            "* VANISHED 103\r\n<TAG> OK Expunge completed\r\n",
        ),
        // A body.
        expect(
            "UID FETCH 104 BODY.PEEK[]",
            &format!(
                "* 104 UIDFETCH (BODY[] {})\r\n<TAG> OK Fetch completed\r\n",
                literal(raw)
            ),
        ),
        // Searches.
        expect(
            "UID SEARCH RETURN (ALL) UNSEEN",
            "* ESEARCH (TAG \"x\") UID ALL 104:105\r\n<TAG> OK Search completed\r\n",
        ),
        expect(
            "UID SEARCH RETURN (COUNT PARTIAL -1:-1) UNSEEN",
            "* ESEARCH (TAG \"x\") UID COUNT 2 PARTIAL (-1:-1 105)\r\n\
<TAG> OK Search completed\r\n",
        ),
        // Moving.
        expect(
            "UID MOVE 104 \"Archive\"",
            "* OK [COPYUID 42 104 7] Moved\r\n* VANISHED 104\r\n<TAG> OK Move completed\r\n",
        ),
    ];
    let seen = after_enabled("UIDONLY CONDSTORE ESEARCH PARTIAL MOVE", steps, |session| {
        session.select("INBOX").unwrap();

        let newest = session.fetch_newest(2).unwrap();
        let uids: Vec<u32> = newest.iter().map(|message| message.uid).collect();
        assert_eq!(uids, [103, 104]);
        assert_eq!(newest[0].flags, flags(true, true));
        assert_eq!(newest[0].header, HEADER_103.as_bytes());
        assert_eq!(newest[1].size, 512);

        let fresh = session.fetch_from(105).unwrap();
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].uid, 105);
        let changed = session.fetch_flags(103..=105, Some(9000)).unwrap();
        assert_eq!(
            changed,
            [
                FlagState {
                    uid: 103,
                    flags: flags(true, true),
                    keywords: vec!["$Junk".to_owned()],
                    mod_seq: Some(9100),
                },
                FlagState {
                    uid: 105,
                    flags: flags(true, false),
                    keywords: Vec::new(),
                    mod_seq: Some(9101),
                },
            ]
        );

        session.expunge(&[103]).unwrap();
        assert_eq!(session.fetch_raw(104).unwrap().unwrap(), raw.as_bytes());
        assert_eq!(session.search(&unread()).unwrap(), [104, 105]);
        assert_eq!(session.search_newest(&unread(), 1).unwrap(), [105]);
        assert_eq!(
            session.move_messages(&[104], "Archive").unwrap(),
            Some(fluxmail_engine::CopyUid {
                uid_validity: 42,
                pairs: vec![(104, 7)],
            })
        );
    });
    assert_eq!(seen[5], SELECT_INBOX_CONDSTORE);
}

#[test]
fn without_partial_the_newest_come_from_a_search_of_every_uid() {
    let steps = vec![
        expect(SELECT_INBOX, &select_reply(4)),
        expect(
            "UID SEARCH RETURN (ALL) ALL",
            "* ESEARCH (TAG \"x\") UID ALL 101:104\r\n<TAG> OK Search completed\r\n",
        ),
        expect(
            &format!("UID FETCH 103:104 {ENVELOPE_QUERY}"),
            &format!(
                "{}{}<TAG> OK Fetch completed\r\n",
                uid_envelope_103(),
                uid_envelope_104()
            ),
        ),
    ];
    after_enabled("UIDONLY ESEARCH", steps, |session| {
        session.select("INBOX").unwrap();
        let uids: Vec<u32> = session
            .fetch_newest(2)
            .unwrap()
            .iter()
            .map(|message| message.uid)
            .collect();
        assert_eq!(uids, [103, 104]);
    });
}

#[test]
fn a_server_without_esearch_lists_the_uids_plainly() {
    let steps = vec![
        expect(SELECT_INBOX, &select_reply(4)),
        expect(
            "UID SEARCH ALL",
            "* SEARCH 101 102 103 104\r\n<TAG> OK Search completed\r\n",
        ),
        expect(
            &format!("UID FETCH 104 {ENVELOPE_QUERY}"),
            &format!("{}<TAG> OK Fetch completed\r\n", uid_envelope_104()),
        ),
        // An empty mailbox has nothing to fetch.
        expect(
            "UID SEARCH ALL",
            "* SEARCH\r\n<TAG> OK Search completed\r\n",
        ),
    ];
    after_enabled("UIDONLY", steps, |session| {
        session.select("INBOX").unwrap();
        // Nothing is asked for none.
        assert!(session.fetch_newest(0).unwrap().is_empty());
        assert_eq!(session.fetch_newest(1).unwrap()[0].uid, 104);
        assert!(session.fetch_newest(1).unwrap().is_empty());
    });
}

#[test]
fn fetching_the_newest_needs_a_selected_mailbox() {
    after_enabled("UIDONLY", Vec::new(), |session| {
        let error = session.fetch_newest(1).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
    });
}

#[test]
fn a_refusal_for_message_numbers_is_a_protocol_error() {
    let steps = vec![
        expect(SELECT_INBOX, &select_reply(4)),
        expect(
            "UID SEARCH UNSEEN",
            "<TAG> BAD [UIDREQUIRED] Message numbers are not allowed once UIDONLY is enabled\r\n",
        ),
    ];
    after_enabled("UIDONLY", steps, |session| {
        session.select("INBOX").unwrap();
        let error = session.search(&unread()).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("UIDONLY"), "{error}");
    });
}

mod waiting {
    use super::*;

    fn idling(news: &str, done: &str) -> Vec<Step> {
        let mut steps = select_inbox(4);
        steps.push(expect("IDLE", "+ idling\r\n"));
        if !news.is_empty() {
            steps.push(Step::Send(format!("{news}\r\n")));
        }
        steps.push(expect(
            "DONE",
            &format!("{done}<TAG> OK Idle terminated\r\n"),
        ));
        steps
    }

    #[test]
    fn a_uidfetch_or_vanished_answer_ends_the_wait() {
        for news in ["* 104 UIDFETCH (FLAGS (\\Seen))", "* VANISHED 103:104"] {
            after_enabled("UIDONLY IDLE", idling(news, ""), |session| {
                session.select("INBOX").unwrap();
                assert_eq!(
                    session.idle(Duration::from_secs(30)).unwrap(),
                    IdleOutcome::Changed,
                    "{news}"
                );
            });
        }
    }

    #[test]
    fn a_vanished_answer_to_done_is_a_change() {
        after_enabled(
            "UIDONLY IDLE",
            idling("", "* VANISHED 104\r\n"),
            |session| {
                session.select("INBOX").unwrap();
                assert_eq!(
                    session.idle(Duration::from_millis(50)).unwrap(),
                    IdleOutcome::Changed
                );
            },
        );
    }

    #[test]
    fn notify_names_the_mailbox_of_a_uidfetch_or_vanished_answer() {
        const SET: &str = "NOTIFY SET (selected (MessageNew (UID FLAGS) MessageExpunge \
FlagChange)) (personal (MailboxName SubscriptionChange))";
        for news in ["* 104 UIDFETCH (FLAGS (\\Seen))", "* VANISHED 104"] {
            let mut steps = select_inbox(4);
            steps.push(expect(SET, "<TAG> OK NOTIFY completed\r\n"));
            steps.push(Step::Send(format!("{news}\r\n")));
            after_enabled("UIDONLY NOTIFY", steps, |session| {
                session.select("INBOX").unwrap();
                session.notify(Some("INBOX"), &[]).unwrap();
                let changed = session.wait_changes(Duration::from_secs(30)).unwrap();
                assert_eq!(changed.mailboxes, ["INBOX"], "{news}");
            });
        }
    }
}
