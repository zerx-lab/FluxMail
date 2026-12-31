use fluxmail_proto::{
    Failure, FailureKind, GmailSettings, GmailView, MailboxRole, MessageId, MessageScope, Query,
    RemoteSearch, Response, Search, SearchCriteria, SearchResult, SearchScope, ServerSettings,
    TagId,
};

use crate::engine::rig::{Rig, server};
use crate::testing::{Call, Fixture, manual_sync, seen, unseen};
use crate::{Engine, Error, MessageText, NewMessage, Storage};

mod checked;

fn message(subject: &str, date: &str) -> Vec<u8> {
    format!(
        "Date: {date}\r\nFrom: Bob <bob@example.org>\r\nTo: Ada <ada@example.com>\r\n\
         Subject: {subject}\r\n\r\nBody of {subject}\r\n"
    )
    .into_bytes()
}

fn with_file(subject: &str, name: &str, media_type: &str) -> Vec<u8> {
    format!(
        "Date: Mon, 01 Dec 2025 10:00:00 +0000\r\nFrom: Bob <bob@example.org>\r\n\
         To: Ada <ada@example.com>\r\nSubject: {subject}\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\n\
         Content-Type: text/plain\r\n\r\nSee the attachment\r\n--x\r\n\
         Content-Type: {media_type}\r\n\
         Content-Disposition: attachment; filename=\"{name}\"\r\n\
         Content-Transfer-Encoding: base64\r\n\r\nABEiMw==\r\n--x--\r\n"
    )
    .into_bytes()
}

#[expect(
    clippy::panic_in_result_fn,
    reason = "a refusal is the result, any other answer is a test failure"
)]
fn run(rig: &Rig, search: Search) -> Result<SearchResult, Error> {
    rig.engine
        .query(Query::Search(search))
        .map(|response| match response {
            Response::Search(result) => result,
            other => panic!("{other:?}"),
        })
}

fn search(scope: SearchScope, criteria: SearchCriteria, limit: u32) -> Search {
    Search {
        scope,
        criteria,
        remote: false,
        limit,
        cursor: None,
    }
}

fn subjects(result: &SearchResult) -> Vec<&str> {
    result
        .messages
        .iter()
        .map(|message| message.subject.as_str())
        .collect()
}

/// Every page of `first`, followed by the cursors, as the subjects it holds.
fn pages(rig: &Rig, first: Search) -> Vec<Vec<String>> {
    let mut all = Vec::new();
    let mut next = first;
    loop {
        let result = run(rig, next.clone()).unwrap();
        all.push(result.messages.iter().map(|m| m.subject.clone()).collect());
        match result.next {
            Some(cursor) => next.cursor = Some(cursor),
            None => return all,
        }
        assert!(all.len() < 50, "the pages never end: {all:?}");
    }
}

#[test]
fn a_tag_filter_is_judged_here_and_not_sent_to_servers() {
    let mutual = SearchCriteria {
        tag: Some(TagId::new(1)),
        ..SearchCriteria::default()
    };
    assert!(mutual.local_only());
    assert!(!SearchCriteria::default().local_only());
}

#[test]
fn domain_pictures_are_bounded_local_lookups_even_when_the_cache_is_empty() {
    let rig = Rig::new(server());
    rig.fx.server.clear_calls();
    let limit = fluxmail_proto::DomainPictures::BATCH;
    let domains: Vec<_> = (0..limit + 2).map(|i| format!("{i}.example.org")).collect();
    let Response::DomainPictures(pictures) = rig
        .engine
        .query(Query::DomainPictures {
            domains: domains.clone(),
        })
        .unwrap()
    else {
        panic!("expected cached pictures")
    };
    assert_eq!(pictures.len(), limit);
    for (picture, domain) in pictures.iter().zip(domains) {
        assert_eq!(picture.domain, domain);
        assert!(picture.logo.is_none() && picture.icon.is_none());
    }
    assert!(rig.fx.server.calls().is_empty());
}

#[test]
fn a_remote_request_for_a_local_folder_keeps_hits_without_claiming_a_server_answer() {
    let rig = Rig::new(server());
    let mut storage = rig.fx.storage.clone();
    let owner = rig.mailbox("INBOX").account;
    let folder = storage
        .create_local_mailbox(owner, vec!["Local".into()], MailboxRole::Other)
        .unwrap()
        .mailbox
        .id;
    storage.seed_message(folder, 1, "Local chart", 1);
    rig.fx.server.clear_calls();
    let mut request = search(SearchScope::Mailbox(folder), SearchCriteria::default(), 10);
    request.remote = true;
    let result = run(&rig, request).unwrap();
    assert_eq!(subjects(&result), ["Local chart"]);
    assert_eq!(result.remote, RemoteSearch::NotRequested);
    assert!(rig.fx.server.calls().iter().all(|call| !matches!(
        call,
        Call::Search(_) | Call::SearchMailboxes(_) | Call::SearchFetch { .. }
    )));
}

#[test]
fn gmail_archive_queries_use_cached_membership_of_the_selected_account() {
    let fx = Fixture::new();
    let owner = fx.account("ada@example.com").id;
    let other = fx.account("bob@example.com").id;
    let mut storage = fx.storage.clone();
    let all = storage.seed_mailbox(owner, "All Mail", MailboxRole::All, 1);
    let inbox = storage.seed_mailbox(owner, "INBOX", MailboxRole::Inbox, 1);
    let other_inbox = storage.seed_mailbox(other, "INBOX", MailboxRole::Inbox, 1);
    let remote = |id: &str, date| NewMessage {
        remote_id: Some(id.to_owned()),
        date,
        ..NewMessage::default()
    };
    let archived = storage
        .insert_messages(all, vec![remote("archived", 10), remote("incoming", 20)])
        .unwrap()
        .added
        .remove(0);
    storage
        .insert_messages(inbox, vec![remote("incoming", 20)])
        .unwrap();
    storage
        .insert_messages(other_inbox, vec![remote("archived", 10)])
        .unwrap();
    let engine = Engine::new(fx.services(), manual_sync(50));

    let scope = MessageScope::Gmail {
        all,
        view: GmailView::Archive,
    };
    assert_eq!(
        engine
            .query(Query::Messages {
                scope,
                before: None,
                limit: 10,
            })
            .unwrap(),
        Response::Messages(vec![archived.clone()])
    );
    let Response::Threads(threads) = engine
        .query(Query::Threads {
            scope,
            before: None,
            limit: 10,
        })
        .unwrap()
    else {
        panic!("expected conversations");
    };
    let [thread] = threads.as_slice() else {
        panic!("expected one conversation");
    };
    assert_eq!((&thread.latest, thread.count), (&archived, 1));
}

#[test]
fn thread_page_skips_the_reader_and_continues_after_a_deleted_tie() {
    let fx = server();
    for index in 0..5 {
        let raw = format!(
            "Date: Tue, 02 Dec 2025 09:00:00 +0000\r\n\
             From: Bob <bob@example.org>\r\nSubject: Report {index}\r\n\
             Message-ID: <{index}@example.org>\r\nReferences: <root@example.org>\r\n\r\nBody\r\n"
        );
        fx.server.deliver_raw("INBOX", raw.as_bytes(), seen());
    }
    let rig = Rig::new(fx);
    let exclude = rig.id_of(rig.mailbox("INBOX").id, "Report 2");
    let id = rig.stored(exclude).thread;
    let page = |after, limit| {
        let Response::ThreadPage(result) = rig
            .engine
            .query(Query::ThreadPage {
                id,
                exclude,
                after,
                limit,
            })
            .unwrap()
        else {
            panic!("expected a thread page");
        };
        result
    };
    let empty = page(None, 0);
    assert!(empty.messages.is_empty() && empty.next.is_none());
    let first = page(None, 2);
    let cursor = first.next.unwrap();
    assert_eq!(first.messages.len(), 2);
    assert_eq!(first.messages.last().unwrap().id, cursor.id);
    rig.fx
        .storage
        .clone()
        .delete_messages(&[cursor.id])
        .unwrap();
    let last = page(Some(cursor), 2);
    assert!(last.next.is_none());
    let ids: Vec<_> = first
        .messages
        .iter()
        .chain(&last.messages)
        .map(|row| row.id)
        .collect();
    assert_eq!(ids.len(), 4);
    assert!(!ids.contains(&exclude));
    assert!(ids.is_sorted_by(|a, b| a > b));
}

#[test]
fn correspondence_page_cursor_is_stable_among_ties_and_after_a_deleted_anchor() {
    use fluxmail_proto::{Correspondence, CorrespondenceDirection};

    let fx = server();
    for index in 0..5 {
        let raw = format!(
            "Date: Tue, 02 Dec 2025 09:00:00 +0000\r\n\
             From: Bob <bob@example.org>\r\nTo: Ada <ada@example.com>\r\n\
             Subject: Correspondence {index}\r\n\r\nMessage {index}\r\n"
        );
        fx.server.deliver_raw("INBOX", raw.as_bytes(), seen());
    }
    let rig = Rig::new(fx);
    let mut request = Correspondence {
        addresses: vec!["BOB@example.org".into()],
        direction: CorrespondenceDirection::From,
        account: None,
        exclude_thread: None,
        after: None,
        limit: 2,
    };
    let Response::Correspondence(first) = rig
        .engine
        .query(Query::Correspondence(request.clone()))
        .unwrap()
    else {
        panic!("expected a correspondence page");
    };
    assert_eq!(first.messages.len(), 2);
    let cursor = first.next.unwrap();
    assert_eq!(cursor.id, first.messages.last().unwrap().id);
    rig.fx
        .storage
        .clone()
        .delete_messages(&[cursor.id])
        .unwrap();

    request.after = Some(cursor);
    let Response::Correspondence(second) = rig
        .engine
        .query(Query::Correspondence(request.clone()))
        .unwrap()
    else {
        panic!("expected a correspondence page");
    };
    assert_eq!(second.messages.len(), 2);
    assert!(
        second
            .messages
            .iter()
            .all(|message| message.date == cursor.date && message.id < cursor.id)
    );
    request.after = second.next;
    assert!(request.after.is_some());
    let Response::Correspondence(last) = rig.engine.query(Query::Correspondence(request)).unwrap()
    else {
        panic!("expected a correspondence page");
    };
    assert_eq!(last.messages.len(), 1);
    assert!(last.messages.first().unwrap().id < second.messages.last().unwrap().id);
    assert!(last.next.is_none());
}

#[test]
fn correspondence_stats_answer_each_person_in_order() {
    use fluxmail_proto::CorrespondenceStats;

    let fx = server();
    for hour in [9, 10] {
        let raw = format!(
            "Date: Tue, 02 Dec 2025 {hour:02}:00:00 +0000\r\n\
             From: Bob <bob@example.org>\r\nTo: Ada <ada@example.com>\r\n\
             Subject: Hour {hour}\r\n\r\nBody\r\n"
        );
        fx.server.deliver_raw("INBOX", raw.as_bytes(), seen());
    }
    let rig = Rig::new(fx);
    let latest = rig
        .stored(rig.id_of(rig.mailbox("INBOX").id, "Hour 10"))
        .date;
    let Response::CorrespondenceStats(stats) = rig
        .engine
        .query(Query::CorrespondenceStats {
            people: vec![
                vec![" ".into()],
                vec!["BOB@example.org".into()],
                Vec::new(),
                vec!["ada@example.com".into(), "bob@example.org".into()],
            ],
        })
        .unwrap()
    else {
        panic!("expected correspondence stats");
    };
    let both = CorrespondenceStats {
        messages: 2,
        last: Some(latest),
    };
    assert_eq!(
        stats,
        [
            CorrespondenceStats::default(),
            both,
            CorrespondenceStats::default(),
            both,
        ]
    );
}

#[test]
fn reading_cached_mime_corrects_the_attachment_flag_and_search_index() {
    let fx = server();
    fx.server.deliver("INBOX", "Cached MIME", seen());
    let rig = Rig::new(fx);
    let id = rig.id_of(rig.mailbox("INBOX").id, "Cached MIME");
    let mut storage = rig.fx.storage.clone();
    storage
        .set_message_text(id, &MessageText::default())
        .unwrap();
    storage
        .set_message_body(
            id,
            with_file("Cached MIME", "Report.pdf", "application/pdf"),
            String::new(),
        )
        .unwrap();

    rig.engine.query(Query::MessageBody { id }).unwrap();

    assert_eq!(rig.stored(id).has_attachments, Some(true));
    let criteria = SearchCriteria {
        has_attachments: Some(true),
        attachment_name: Some("Report.pdf".into()),
        ..SearchCriteria::default()
    };
    let result = run(&rig, search(SearchScope::All, criteria, 10)).unwrap();
    assert_eq!(subjects(&result), ["Cached MIME"]);
}

#[test]
fn pages_follow_each_other_exactly_even_among_messages_of_one_date() {
    let fx = server();
    let same = "Tue, 02 Dec 2025 09:00:00 +0000";
    for index in 0..7 {
        fx.server
            .deliver_raw("INBOX", &message(&format!("same {index}"), same), unseen());
    }
    fx.server.deliver_raw(
        "INBOX",
        &message("older", "Mon, 01 Dec 2025 09:00:00 +0000"),
        unseen(),
    );
    fx.server.deliver_raw(
        "INBOX",
        &message("newest", "Wed, 03 Dec 2025 09:00:00 +0000"),
        unseen(),
    );
    let rig = Rig::new(fx);
    let everything = SearchCriteria::default();

    let whole = run(&rig, search(SearchScope::All, everything.clone(), 50)).unwrap();
    assert_eq!(whole.messages.len(), 9);
    assert_eq!(whole.next, None);
    let order: Vec<String> = whole.messages.iter().map(|m| m.subject.clone()).collect();

    for size in [1, 2, 3, 4, 8] {
        let paged = pages(&rig, search(SearchScope::All, everything.clone(), size));
        let flat: Vec<String> = paged.iter().flatten().cloned().collect();
        assert_eq!(flat, order, "pages of {size}: {paged:?}");
        for page in &paged[..paged.len() - 1] {
            assert_eq!(page.len(), usize::try_from(size).unwrap(), "{paged:?}");
        }
    }
    // A page that ends exactly at the last match has no successor.
    let exact = pages(&rig, search(SearchScope::All, everything, 9));
    assert_eq!(exact.len(), 1);
}

#[test]
fn a_cursor_that_no_search_gave_is_refused_and_a_stale_one_is_harmless() {
    let fx = server();
    fx.server.deliver("INBOX", "Lunch", seen());
    let rig = Rig::new(fx);
    let mut asked = search(SearchScope::All, SearchCriteria::default(), 10);
    asked.cursor = Some(serde_json::from_str("\"not a cursor\"").unwrap());

    let error = run(&rig, asked.clone()).unwrap_err();
    assert!(matches!(error, Error::InvalidSearch(_)), "{error:?}");
    assert_eq!(Failure::from(error).kind, FailureKind::InvalidInput);

    // A cursor after everything leaves nothing.
    asked.cursor = Some(serde_json::from_str("\"0.0\"").unwrap());
    let result = run(&rig, asked).unwrap();
    assert!(result.messages.is_empty());
    assert_eq!(result.next, None);
}

#[test]
fn a_role_scope_searches_the_folders_of_that_role_only() {
    let fx = server();
    fx.server.deliver("INBOX", "Invoice inbox", seen());
    fx.server.deliver("Archive", "Invoice archive", seen());
    let rig = Rig::new(fx);
    let invoices = SearchCriteria {
        subject: Some("invoice".to_owned()),
        ..SearchCriteria::default()
    };
    for (role, expected) in [
        (MailboxRole::Inbox, "Invoice inbox"),
        (MailboxRole::Archive, "Invoice archive"),
    ] {
        let found = run(&rig, search(SearchScope::Role(role), invoices.clone(), 10)).unwrap();
        assert_eq!(subjects(&found), [expected], "{role:?}");
    }
    let none = run(
        &rig,
        search(SearchScope::Role(MailboxRole::Trash), invoices, 10),
    )
    .unwrap();
    assert!(none.messages.is_empty());
}

#[test]
fn a_remote_search_of_a_role_asks_the_servers_folders_of_that_role_only() {
    let fx = server();
    fx.server.offer(|features| features.multisearch = true);
    fx.server.deliver("INBOX", "Invoice inbox", seen());
    fx.server.deliver("Archive", "Invoice archive", seen());
    let rig = Rig::new(fx);
    rig.fx.server.clear_calls();

    let mut asked = search(
        SearchScope::Role(MailboxRole::Inbox),
        SearchCriteria {
            subject: Some("invoice".to_owned()),
            ..SearchCriteria::default()
        },
        10,
    );
    asked.remote = true;
    let found = run(&rig, asked).unwrap();

    assert_eq!(subjects(&found), ["Invoice inbox"]);
    assert_eq!(found.remote, RemoteSearch::Complete);
    let calls = rig.fx.server.calls();
    assert!(
        calls.iter().any(|call| matches!(
            call,
            Call::Search(_) | Call::SearchFetch { .. } | Call::SearchMailboxes(_)
        )),
        "{calls:?}"
    );
    assert!(
        calls.contains(&Call::Select("INBOX".to_owned())),
        "{calls:?}"
    );
    assert!(
        !calls.contains(&Call::Select("Archive".to_owned())),
        "{calls:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|call| matches!(call, Call::SearchMailboxes(folders) if folders.iter().any(|f| f == "Archive"))),
        "{calls:?}"
    );
}

/// A search of the servers for Bob's messages, `limit` a page.
fn from_bob(limit: u32) -> Search {
    let criteria = SearchCriteria {
        from: Some("bob@example.org".to_owned()),
        ..SearchCriteria::default()
    };
    Search {
        remote: true,
        ..search(SearchScope::All, criteria, limit)
    }
}

#[test]
fn a_remote_search_pages_through_more_hits_of_one_day_than_a_page_holds() {
    let rig = Rig::new(server());
    // Delivered after the sync: only the server has them.
    for minute in 0..45 {
        let date = format!("Tue, 05 Mar 2024 09:{minute:02}:00 +0000");
        rig.fx
            .server
            .deliver_raw("INBOX", &message(&format!("at {minute}"), &date), unseen());
    }
    let newest_first: Vec<String> = (0..45).rev().map(|minute| format!("at {minute}")).collect();

    let paged = pages(&rig, from_bob(20));

    assert_eq!(paged.concat(), newest_first);
    let lengths: Vec<usize> = paged.iter().map(Vec::len).collect();
    assert_eq!(lengths, [20, 20, 5]);
}

#[test]
fn stored_hits_wait_for_the_newer_ones_a_server_has_yet_to_give() {
    let fx = server();
    let january = message("stored", "Mon, 01 Jan 2024 09:00:00 +0000");
    fx.server.deliver_raw("INBOX", &january, unseen());
    let rig = Rig::new(fx);
    let mut expected = vec!["stored".to_owned()];
    let days = [(5, 16), (8, 4)];
    for (day, count) in days {
        for minute in 0..count {
            let subject = format!("{day} at {minute}");
            let date = format!("{day} Mar 2024 09:{minute:02}:00 +0000");
            rig.fx
                .server
                .deliver_raw("INBOX", &message(&subject, &date), unseen());
            expected.push(subject);
        }
    }
    expected.reverse();

    // The second page repeats six messages of the 5th, so it has room for
    // the stored one while the server still holds newer ones.
    assert_eq!(pages(&rig, from_bob(10)).concat(), expected);
}

#[test]
fn a_remote_search_keeps_to_the_second_whatever_the_zone_of_a_message() {
    let rig = Rig::new(server());
    for (subject, date) in [
        ("before", "Tue, 05 Mar 2024 23:59:59 +0000"),
        ("in the west", "Tue, 05 Mar 2024 23:30:00 -0800"),
        ("in the east", "Thu, 07 Mar 2024 08:00:00 +1400"),
        ("after", "Thu, 07 Mar 2024 00:00:00 +0000"),
    ] {
        rig.fx
            .server
            .deliver_raw("INBOX", &message(subject, date), unseen());
    }
    let mut asked = from_bob(10);
    asked.criteria.since = Some(1_709_683_200);
    asked.criteria.before = Some(1_709_683_200 + 86_400);

    let found = run(&rig, asked).unwrap();

    assert_eq!(subjects(&found), ["in the east", "in the west"]);
}

#[test]
fn a_remote_search_keeps_to_the_second_of_the_save_date() {
    let rig = Rig::new(server());
    // The server files each message a second after the one before.
    for minute in 0..3 {
        let date = format!("Tue, 05 Mar 2024 09:{minute:02}:00 +0000");
        rig.fx
            .server
            .deliver_raw("INBOX", &message(&format!("at {minute}"), &date), unseen());
    }
    let mut asked = from_bob(10);
    asked.criteria.saved_since = Some(1_700_000_002);
    asked.criteria.saved_before = Some(1_700_000_003);

    let found = run(&rig, asked).unwrap();

    assert_eq!(subjects(&found), ["at 1"]);
}

#[test]
fn a_search_of_a_whole_gmail_account_leaves_out_the_labels_all_mail_covers() {
    let fx = Fixture::new();
    let gmail = fx.account("ada@gmail.com").id;
    let unsynced = fx.account("bob@gmail.com").id;
    let mut storage = fx.storage.clone();
    for account in [gmail, unsynced] {
        let settings = ServerSettings::Gmail(GmailSettings::default());
        storage.set_account_settings(account, &settings).unwrap();
    }
    let inbox = storage.seed_mailbox(gmail, "INBOX", MailboxRole::Inbox, 1);
    storage.seed_mailbox(gmail, "Work", MailboxRole::Other, 1);
    let whole = [
        storage.seed_mailbox(gmail, "All Mail", MailboxRole::All, 1),
        storage.seed_mailbox(gmail, "SPAM", MailboxRole::Junk, 1),
        storage.seed_mailbox(gmail, "TRASH", MailboxRole::Trash, 1),
    ];
    // Without All Mail every folder has to be asked.
    let other = storage.seed_mailbox(unsynced, "INBOX", MailboxRole::Inbox, 1);

    let asked = |scope| super::searchable(&storage, scope).unwrap();

    let all = asked(SearchScope::All);
    assert_eq!(all[&gmail], whole);
    assert_eq!(all[&unsynced], [other]);
    assert_eq!(asked(SearchScope::Account(gmail))[&gmail], whole);
    assert_eq!(asked(SearchScope::Mailbox(inbox))[&gmail], [inbox]);
    assert_eq!(
        asked(SearchScope::Role(MailboxRole::Inbox))[&gmail],
        [inbox]
    );
}

#[test]
fn unread_and_flagged_filters_combine_with_a_role_and_a_cursor() {
    let fx = server();
    fx.server.deliver("INBOX", "Read one", seen());
    fx.server.deliver("INBOX", "Unread one", unseen());
    fx.server.deliver("INBOX", "Unread two", unseen());
    fx.server.deliver("Archive", "Unread archived", unseen());
    let rig = Rig::new(fx);
    let unread = SearchCriteria {
        unread: Some(true),
        ..SearchCriteria::default()
    };

    let paged = pages(
        &rig,
        search(SearchScope::Role(MailboxRole::Inbox), unread, 1),
    );
    assert_eq!(paged.len(), 2, "{paged:?}");
    let mut flat: Vec<&str> = paged.iter().flatten().map(String::as_str).collect();
    flat.sort_unstable();
    assert_eq!(flat, ["Unread one", "Unread two"]);
}

#[test]
fn original_availability_is_local_even_if_a_search_asks_for_server_results() {
    let fx = server();
    for subject in ["Flight", "Ticket"] {
        fx.server.deliver_raw(
            "INBOX",
            &message(subject, "Mon, 01 Dec 2025 11:00:00 +0000"),
            unseen(),
        );
    }
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    let id = rig.id_of(inbox, "Flight");
    rig.engine.query(Query::MessageSource { id }).unwrap();
    rig.fx.server.clear_calls();
    for (ready, expected) in [(true, "Flight"), (false, "Ticket")] {
        let mut request = search(
            SearchScope::All,
            SearchCriteria {
                local_original: Some(ready),
                ..SearchCriteria::default()
            },
            1,
        );
        request.remote = true;
        let result = run(&rig, request).unwrap();
        assert_eq!(result.remote, RemoteSearch::NotRequested);
        assert_eq!(subjects(&result), [expected]);
        assert!(result.next.is_none());
    }
    assert!(rig.fx.server.calls().iter().all(|call| !matches!(
        call,
        Call::Search(_) | Call::SearchMailboxes(_) | Call::SearchFetch { .. }
    )));
}

#[test]
fn attachment_names_and_types_are_searched_among_the_stored_bodies_and_ask_no_server() {
    let fx = server();
    fx.server.deliver_raw(
        "INBOX",
        &with_file("Quarterly", "Report-Q3.pdf", "application/pdf"),
        unseen(),
    );
    fx.server.deliver_raw(
        "INBOX",
        &with_file("Holiday", "beach.jpg", "image/jpeg"),
        unseen(),
    );
    fx.server.deliver_raw(
        "INBOX",
        &message("Plain", "Mon, 01 Dec 2025 11:00:00 +0000"),
        unseen(),
    );
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    // Reading a body is what indexes its files.
    for subject in ["Quarterly", "Holiday", "Plain"] {
        let id: MessageId = rig.id_of(inbox, subject);
        rig.engine.query(Query::MessageBody { id }).unwrap();
    }
    rig.fx.server.clear_calls();

    let by = |name: Option<&str>, kind: Option<&str>, remote: bool| {
        let mut asked = search(
            SearchScope::All,
            SearchCriteria {
                attachment_name: name.map(str::to_owned),
                attachment_type: kind.map(str::to_owned),
                ..SearchCriteria::default()
            },
            10,
        );
        asked.remote = remote;
        run(&rig, asked).unwrap()
    };
    assert_eq!(subjects(&by(Some("report-q3"), None, false)), ["Quarterly"]);
    assert_eq!(subjects(&by(Some(".JPG"), None, false)), ["Holiday"]);
    // Two characters: the short criterion scans instead of using the index.
    assert_eq!(subjects(&by(Some("q3"), None, false)), ["Quarterly"]);
    assert_eq!(subjects(&by(None, Some("image/"), false)), ["Holiday"]);
    assert_eq!(
        subjects(&by(Some("report"), Some("application/pdf"), false)),
        ["Quarterly"]
    );
    assert!(
        by(Some("report"), Some("image/"), false)
            .messages
            .is_empty()
    );

    // The servers cannot judge a file name here: none is asked, and the
    // answer says so rather than failing.
    let remote = by(Some("report"), None, true);
    assert_eq!(subjects(&remote), ["Quarterly"]);
    assert_eq!(remote.remote, RemoteSearch::NotRequested);
    assert!(
        rig.fx.server.calls().iter().all(|call| !matches!(
            call,
            Call::Search(_) | Call::SearchMailboxes(_) | Call::SearchFetch { .. }
        )),
        "{:?}",
        rig.fx.server.calls()
    );
}
