//! Folders, listings, older messages, search and chunking.

use fluxmail_engine::RemoteErrorKind;
use fluxmail_proto::{MailboxRole, SearchCriteria};
use serde_json::json;

use super::fake::{Fake, Mail, USER};
use super::{connect, inbox, seed, subjects};

#[test]
fn folders_carry_roles_counts_parents_and_subscriptions() {
    let fake = Fake::start();
    let (work, archive) = fake.with(|model| {
        model.add_email(&["Inbox"], Mail::new("a").seen());
        model.add_email(&["Inbox"], Mail::new("b"));
        model.add_email(&["Inbox"], Mail::new("c"));
        let inbox = model.mailbox("Inbox");
        let work = model.add_mailbox("Work", Some(&inbox), None);
        let archive = model.mailbox("Archive");
        model.mailboxes.get_mut(&archive).unwrap().subscribed = false;
        (work, archive)
    });
    let mut session = connect(&fake);
    fake.clear_log();
    let folders = session.folders().unwrap();
    assert_eq!(fake.api_requests().len(), 1);

    let find = |name: &str| folders.iter().find(|f| f.name == name).unwrap();
    let inbox_folder = find("Inbox");
    assert_eq!(inbox_folder.role, Some(MailboxRole::Inbox));
    assert_eq!((inbox_folder.total, inbox_folder.unread), (3, 2));
    assert_eq!(inbox_folder.parent, None);
    assert!(inbox_folder.subscribed);
    assert_eq!(find("Drafts").role, Some(MailboxRole::Drafts));
    assert_eq!(find("Sent").role, Some(MailboxRole::Sent));
    assert_eq!(find("Archive").id, archive);
    assert_eq!(find("Archive").role, Some(MailboxRole::Archive));
    assert!(!find("Archive").subscribed);
    assert_eq!(find("Work").id, work);
    assert_eq!(
        find("Work").parent.as_deref(),
        Some(inbox_folder.id.as_str())
    );
    assert_eq!(find("Work").role, None);
}

#[test]
fn messages_are_looked_up_where_the_folder_lists_them() {
    let fake = Fake::start();
    let ids = seed(&fake, 3);
    let elsewhere = fake.with(|model| model.add_email(&["Archive"], Mail::new("elsewhere")));
    let folder = inbox(&fake);
    let mut session = connect(&fake);
    let listed = session.changes(&folder, None, 50).unwrap().upserted;
    fake.with(|model| model.remove(&ids[1]));
    fake.clear_log();
    let asked = [ids[1].as_str(), &ids[0], &elsewhere];
    let answers = session.items(&folder, &asked).unwrap();
    assert_eq!(fake.api_requests().len(), 1);
    let [Ok(None), Ok(Some(found)), Ok(None)] = answers.as_slice() else {
        panic!("{answers:?}");
    };
    assert_eq!(Some(found), listed.last());
}

#[test]
fn a_look_up_that_fails_does_not_say_the_message_is_gone() {
    let fake = Fake::start();
    let ids = seed(&fake, 1);
    let folder = inbox(&fake);
    let mut session = connect(&fake);
    for (kind, expected) in [
        ("serverUnavailable", RemoteErrorKind::Deferred),
        ("rateLimit", RemoteErrorKind::RateLimited),
    ] {
        fake.with(|model| model.config.fail_method = Some(("Email/get", kind)));
        let error = session.items(&folder, &[&ids[0]]).unwrap_err();
        assert_eq!(error.kind, expected, "{error}");
    }
    fake.with(|model| {
        model.config.fail_method = None;
        model.config.garble = Some(("Email/get", super::fake::Garble::Empty));
    });
    let answers = session.items(&folder, &[&ids[0]]);
    assert!(!matches!(answers.as_deref(), Ok([Ok(_)])), "{answers:?}");
}

#[test]
fn the_first_listing_is_the_newest_few_in_one_request() {
    let fake = Fake::start();
    let ids = seed(&fake, 5);
    let mut session = connect(&fake);
    fake.clear_log();
    let delta = session.changes(&inbox(&fake), None, 3).unwrap();

    assert_eq!(subjects(&delta.upserted), ["m5", "m4", "m3"]);
    assert_eq!(delta.upserted[0].id, ids[4]);
    assert!(delta.removed.is_empty() && !delta.more && !delta.reset);
    assert!(!delta.state.is_empty());

    let requests = fake.api_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].methods(),
        ["Email/get", "Email/query", "Email/get"]
    );
    let calls = requests[0].calls();
    // The state is read first, then the query, then the emails by back reference.
    assert_eq!(calls[0].1["ids"], json!([]));
    assert_eq!(calls[1].1["filter"], json!({"inMailbox": inbox(&fake)}));
    assert_eq!(
        calls[1].1["sort"],
        json!([{"property": "receivedAt", "isAscending": false}])
    );
    assert_eq!(calls[1].1["limit"], 3);
    assert_eq!(
        calls[2].1["#ids"],
        json!({"resultOf": "c1", "name": "Email/query", "path": "/ids"})
    );
    let properties = calls[2].1["properties"].to_string();
    for wanted in [
        "threadId",
        "keywords",
        "messageId",
        "inReplyTo",
        "references",
        "hasAttachment",
        "preview",
        "size",
        "receivedAt",
        "sentAt",
        "blobId",
    ] {
        assert!(
            properties.contains(wanted),
            "{wanted} missing from {properties}"
        );
    }
}

#[test]
fn a_listed_message_carries_everything_the_engine_stores() {
    let fake = Fake::start();
    let (first, reply) = fake.with(|model| {
        let first = model.add_email(&["Inbox"], Mail::new("Question").at(1_700_000_100));
        let thread = model.email(&first).thread.clone();
        let message_id = model.email(&first).message_id.clone();
        let reply = model.add_email(
            &["Inbox", "Archive"],
            Mail::new("Re: Question")
                .from("carol@example.net")
                .cc("dave@example.net")
                .at(1_700_000_200)
                .sent_at(1_700_000_150)
                .seen()
                .keyword("$Flagged")
                .keyword("$Answered")
                .keyword("project-x")
                .attachment()
                .body("Thanks, see attached.")
                .reply_to(&message_id, &thread),
        );
        (first, reply)
    });
    let mut session = connect(&fake);
    let delta = session.changes(&inbox(&fake), None, 10).unwrap();
    let item = &delta.upserted[0];
    let (message_id, thread, archive) = fake.with(|model| {
        (
            model.email(&reply).message_id.clone(),
            model.email(&first).thread.clone(),
            model.mailbox("Archive"),
        )
    });

    assert_eq!(item.id, reply);
    let mut folders = item.folders.clone();
    folders.sort();
    let mut expected = vec![inbox(&fake), archive];
    expected.sort();
    assert_eq!(folders, expected);
    assert_eq!(item.thread.as_deref(), Some(thread.as_str()));
    assert_eq!(item.message_id.as_deref(), Some(message_id.as_str()));
    assert_eq!(
        item.in_reply_to,
        [format!("{}@fake.test", fake.with(|m| m.email(&first).seq))]
    );
    assert_eq!(item.subject, "Re: Question");
    assert_eq!(item.from.as_ref().unwrap().address, "carol@example.net");
    assert_eq!(item.to[0].address, USER);
    assert_eq!(item.cc[0].address, "dave@example.net");
    // The Date header wins over the arrival time.
    assert_eq!(item.date, 1_700_000_150);
    assert!(item.size > 0);
    assert!(item.flags.seen && item.flags.flagged && item.flags.answered);
    assert!(!item.flags.draft && !item.flags.forwarded);
    assert_eq!(item.keywords, ["project-x"]);
    assert_eq!(item.has_attachments, Some(true));
    assert_eq!(item.preview.as_deref(), Some("Thanks, see attached."));
    // Without a Date header the arrival time stands in.
    assert_eq!(delta.upserted[1].date, 1_700_000_100);
}

#[test]
fn older_messages_follow_an_anchor_in_one_request() {
    let fake = Fake::start();
    let ids = seed(&fake, 6);
    let mut session = connect(&fake);
    let delta = session.changes(&inbox(&fake), None, 2).unwrap();
    assert_eq!(subjects(&delta.upserted), ["m6", "m5"]);

    fake.clear_log();
    let older = session.older(&inbox(&fake), &ids[4], 3).unwrap();
    assert_eq!(subjects(&older.items), ["m4", "m3", "m2"]);
    assert_eq!(fake.api_requests().len(), 1);
    let args = &fake.api_requests()[0].calls()[0].1;
    assert_eq!(args["anchor"], ids[4].as_str());
    assert_eq!(args["anchorOffset"], 1);

    let last = session.older(&inbox(&fake), &ids[0], 3).unwrap();
    assert!(last.items.is_empty());
    let rest = session.older(&inbox(&fake), &ids[2], 10).unwrap();
    assert_eq!(subjects(&rest.items), ["m2", "m1"]);
}

#[test]
fn old_mail_with_files_is_paged_by_date_without_images_of_the_text() {
    let fake = Fake::start();
    let ids: Vec<String> = [100, 200, 200, 300]
        .into_iter()
        .enumerate()
        .map(|(n, at)| {
            fake.with(|model| {
                // The position is a receive time, whatever the date says.
                let mail = Mail::new(&format!("f{n}"))
                    .at(1_700_000_000 + at)
                    .sent_at(1_600_000_000);
                let id = model.add_email(&["Inbox"], mail.attachment());
                model.bodies.insert(
                    id.clone(),
                    json!({ "attachments": [
                        { "blobId": "B1", "type": "application/pdf", "name": format!("f{n}.pdf"),
                          "size": 7, "disposition": "attachment" },
                        { "blobId": "B2", "type": "image/png", "name": "logo.png",
                          "size": 7, "disposition": "inline", "cid": "logo" },
                    ] }),
                );
                id
            })
        })
        .collect();
    fake.with(|model| model.add_email(&["Inbox"], Mail::new("none").at(1_700_000_900)));
    let mut session = connect(&fake);
    let folder = inbox(&fake);
    assert_eq!(session.archive_total(&folder).unwrap(), Some(4));
    let first = session.archive_page(&folder, None, 0, 2).unwrap();
    assert!(first.more);
    assert_eq!(first.messages[0].as_ref().unwrap().remote, ids[3]);
    assert_eq!(first.oldest, Some((1_700_000_200, 1)));
    let rest = session
        .archive_page(&folder, Some(1_700_000_200), 1, 5)
        .unwrap();
    assert!(!rest.more);
    let mut names: Vec<String> = first
        .messages
        .iter()
        .chain(&rest.messages)
        .flat_map(|found| &found.as_ref().unwrap().files)
        .filter_map(|file| file.name.clone())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["f0.pdf", "f1.pdf", "f2.pdf", "f3.pdf"]);
}

#[test]
fn an_anchor_that_left_the_folder_still_orders_by_arrival() {
    let fake = Fake::start();
    let ids = seed(&fake, 5);
    let mut session = connect(&fake);
    let archive = fake.with(|model| model.mailbox("Archive"));
    let inbox_id = inbox(&fake);
    fake.with(|model| {
        let (inbox_id, archive) = (inbox_id.clone(), archive.clone());
        model.edit(&ids[3], |email| {
            email.mailboxes.remove(&inbox_id);
            email.mailboxes.insert(archive);
        });
    });
    let older = session.older(&inbox_id, &ids[3], 2).unwrap();
    assert_eq!(subjects(&older.items), ["m3", "m2"]);
}

#[test]
fn an_anchor_that_is_gone_for_good_is_an_error() {
    let fake = Fake::start();
    let ids = seed(&fake, 3);
    let mut session = connect(&fake);
    fake.with(|model| model.remove(&ids[2]));
    let error = session.older(&inbox(&fake), &ids[2], 2).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("gone"), "{}", error.message);
}

#[test]
fn search_turns_criteria_into_a_filter() {
    let fake = Fake::start();
    fake.with(|model| {
        model.add_email(
            &["Inbox"],
            Mail::new("Invoice March")
                .from("alice@shop.test")
                .at(1_700_000_100),
        );
        model.add_email(
            &["Inbox"],
            Mail::new("Lunch")
                .from("alice@friends.test")
                .seen()
                .attachment()
                .at(1_700_000_200),
        );
        model.add_email(
            &["Archive"],
            Mail::new("Invoice April")
                .from("bob@shop.test")
                .keyword("$flagged")
                .at(1_700_000_300),
        );
        model.add_email(
            &["Inbox"],
            Mail::new("Cc'd").cc("zed@copy.test").at(1_700_000_400),
        );
    });
    let mut session = connect(&fake);
    let inbox_id = inbox(&fake);
    let run = |session: &mut Box<dyn fluxmail_engine::StoreSession>,
               folder: Option<&str>,
               criteria: SearchCriteria,
               limit: u32| {
        let hits = session.search(folder, &criteria, limit).unwrap();
        hits.iter().map(|i| i.subject.clone()).collect::<Vec<_>>()
    };

    let text = SearchCriteria {
        text: Some("invoice".into()),
        ..SearchCriteria::default()
    };
    assert_eq!(
        run(&mut session, None, text.clone(), 10),
        ["Invoice April", "Invoice March"]
    );
    assert_eq!(
        run(&mut session, Some(&inbox_id), text, 10),
        ["Invoice March"]
    );

    let from = SearchCriteria {
        from: Some("alice".into()),
        ..SearchCriteria::default()
    };
    assert_eq!(
        run(&mut session, None, from.clone(), 10),
        ["Lunch", "Invoice March"]
    );
    assert_eq!(run(&mut session, None, from, 1), ["Lunch"]);

    let unread = SearchCriteria {
        unread: Some(true),
        ..SearchCriteria::default()
    };
    assert_eq!(
        run(&mut session, Some(&inbox_id), unread, 10),
        ["Cc'd", "Invoice March"]
    );
    let read = SearchCriteria {
        unread: Some(false),
        ..SearchCriteria::default()
    };
    assert_eq!(run(&mut session, None, read, 10), ["Lunch"]);

    let flagged = SearchCriteria {
        flagged: Some(true),
        ..SearchCriteria::default()
    };
    assert_eq!(run(&mut session, None, flagged, 10), ["Invoice April"]);
    let attached = SearchCriteria {
        has_attachments: Some(true),
        ..SearchCriteria::default()
    };
    assert_eq!(run(&mut session, None, attached, 10), ["Lunch"]);

    // Any recipient: To, Cc or Bcc.
    let to = SearchCriteria {
        to: Some("zed@copy".into()),
        ..SearchCriteria::default()
    };
    assert_eq!(run(&mut session, None, to, 10), ["Cc'd"]);
    let window = SearchCriteria {
        since: Some(1_700_000_150),
        before: Some(1_700_000_350),
        ..SearchCriteria::default()
    };
    assert_eq!(
        run(&mut session, None, window, 10),
        ["Invoice April", "Lunch"]
    );
    let subject = SearchCriteria {
        subject: Some("lunch".into()),
        ..SearchCriteria::default()
    };
    assert_eq!(run(&mut session, None, subject, 10), ["Lunch"]);
    let body = SearchCriteria {
        body: Some("body of cc".into()),
        ..SearchCriteria::default()
    };
    assert_eq!(run(&mut session, None, body, 10), ["Cc'd"]);
    let keyword = SearchCriteria {
        keyword: Some("$FLAGGED".into()),
        ..SearchCriteria::default()
    };
    assert_eq!(run(&mut session, None, keyword, 10), ["Invoice April"]);
}

#[test]
fn a_long_listing_is_fetched_in_chunks_the_server_allows() {
    let fake = Fake::start();
    seed(&fake, 8);
    fake.with(|model| model.config.max_get = 3);
    let mut session = connect(&fake);
    fake.clear_log();
    let delta = session.changes(&inbox(&fake), None, 8).unwrap();
    assert_eq!(
        subjects(&delta.upserted),
        ["m8", "m7", "m6", "m5", "m4", "m3", "m2", "m1"]
    );

    // The ids come first; the three gets that follow share one request.
    let requests = fake.api_requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].methods(), ["Email/get", "Email/query"]);
    assert_eq!(
        requests[1].methods(),
        ["Email/get", "Email/get", "Email/get"]
    );
    for (_, args) in requests[1].calls() {
        assert!(args["ids"].as_array().unwrap().len() <= 3);
    }
}

#[test]
fn chunks_are_spread_over_requests_when_calls_are_limited() {
    let fake = Fake::start();
    seed(&fake, 8);
    fake.with(|model| {
        model.config.max_get = 3;
        model.config.max_calls = 2;
    });
    let mut session = connect(&fake);
    fake.clear_log();
    let delta = session.changes(&inbox(&fake), None, 8).unwrap();
    assert_eq!(delta.upserted.len(), 8);
    let sizes: Vec<usize> = fake
        .api_requests()
        .iter()
        .map(|r| r.methods().len())
        .collect();
    assert_eq!(sizes, [2, 2, 1]);
}

#[test]
fn a_server_that_caps_query_limits_is_paged() {
    let fake = Fake::start();
    seed(&fake, 10);
    fake.with(|model| model.config.max_query_limit = Some(4));
    let mut session = connect(&fake);
    fake.clear_log();
    let delta = session.changes(&inbox(&fake), None, 10).unwrap();
    assert_eq!(
        subjects(&delta.upserted),
        ["m10", "m9", "m8", "m7", "m6", "m5", "m4", "m3", "m2", "m1"]
    );
    assert_eq!(fake.api_requests().len(), 3);
    // Later pages start after the last id of the page before.
    let second = &fake.api_requests()[1].calls()[0].1;
    assert_eq!(second["anchorOffset"], 1);
    assert_eq!(second["limit"], 6);
}

#[test]
fn a_query_page_with_a_deleted_tail_continues_after_its_last_survivor() {
    let fake = Fake::start();
    let ids = seed(&fake, 6);
    let mut session = connect(&fake);
    fake.with(|model| model.config.remove_after_query = Some(ids[3].clone()));
    let first = session.changes(&inbox(&fake), None, 3).unwrap();
    assert_eq!(subjects(&first.upserted), ["m6", "m5", "m3"]);
    let older = session.older(&inbox(&fake), &first.state, 3).unwrap();
    assert_eq!(subjects(&older.items), ["m2", "m1"]);
    assert_eq!(
        session.checkpoint_has_older(older.state.as_deref()),
        Some(false)
    );
}

#[test]
fn backfill_checkpoint_follows_received_order_across_incremental_changes() {
    let fake = Fake::start();
    let ids = seed(&fake, 5);
    fake.with(|model| {
        model.edit(&ids[4], |email| email.sent = Some(1));
    });
    let mut session = connect(&fake);
    let folder = inbox(&fake);
    let first = session.changes(&folder, None, 2).unwrap();
    assert_eq!(subjects(&first.upserted), ["m5", "m4"]);
    assert_eq!(first.upserted[0].date, 1);
    assert_eq!(session.checkpoint_has_older(Some(&first.state)), Some(true));
    fake.clear_log();
    let zero = session.older(&folder, &first.state, 0).unwrap();
    assert!(zero.items.is_empty());
    assert_eq!(zero.state.as_deref(), Some(first.state.as_str()));
    assert!(fake.api_requests().is_empty());
    fake.with(|model| {
        model.add_email(&["Inbox"], Mail::new("m6"));
    });
    let delta = session.changes(&folder, Some(&first.state), 2).unwrap();
    assert_eq!(subjects(&delta.upserted), ["m6"]);
    let older = session.older(&folder, &delta.state, 2).unwrap();
    assert_eq!(subjects(&older.items), ["m3", "m2"]);
    assert_eq!(
        session.checkpoint_has_older(older.state.as_deref()),
        Some(true)
    );
    let older = session
        .older(&folder, older.state.as_deref().unwrap(), 2)
        .unwrap();
    assert_eq!(subjects(&older.items), ["m1"]);
    assert_eq!(
        session.checkpoint_has_older(older.state.as_deref()),
        Some(false)
    );
    fake.clear_log();
    let end = session
        .older(&folder, older.state.as_deref().unwrap(), 2)
        .unwrap();
    assert!(end.items.is_empty());
    assert_eq!(end.state, older.state);
    assert!(fake.api_requests().is_empty());
}

#[test]
fn a_deleted_checkpoint_anchor_revisits_ties_without_skipping_mail() {
    let fake = Fake::start();
    let ids = seed(&fake, 4);
    fake.with(|model| {
        for id in &ids {
            model.edit(id, |email| email.received = 1_700_000_000);
        }
    });
    let mut session = connect(&fake);
    let folder = inbox(&fake);
    let first = session.changes(&folder, None, 2).unwrap();
    assert_eq!(subjects(&first.upserted), ["m4", "m3"]);
    fake.with(|model| model.remove(&ids[2]));
    let delta = session.changes(&folder, Some(&first.state), 2).unwrap();
    assert!(delta.removed.contains(&ids[2]));
    let older = session.older(&folder, &delta.state, 2).unwrap();
    assert_eq!(subjects(&older.items), ["m4", "m2"]);
    let older = session
        .older(&folder, older.state.as_deref().unwrap(), 2)
        .unwrap();
    assert_eq!(subjects(&older.items), ["m1"]);
    assert_eq!(
        session.checkpoint_has_older(older.state.as_deref()),
        Some(false)
    );
}

/// A server as Apache James is: no `anchor`, a low limit on queries and no
/// query changes.
fn without_anchor(limit: usize) -> Fake {
    let fake = Fake::start();
    fake.with(|model| {
        model.config.refuse_anchor = true;
        model.config.max_query_limit = Some(limit);
        model.config.query_changes = false;
    });
    fake
}

/// The `Email/query` calls so far that named an anchor.
fn anchored(fake: &Fake) -> usize {
    fake.api_requests()
        .iter()
        .flat_map(|request| request.calls())
        .filter(|(method, args)| method == "Email/query" && !args["anchor"].is_null())
        .count()
}

#[test]
fn a_folder_past_the_query_limit_keeps_syncing_without_anchors() {
    let fake = without_anchor(3);
    let ids = seed(&fake, 8);
    let folder = inbox(&fake);
    let mut session = connect(&fake);
    let first = session.changes(&folder, None, 3).unwrap();
    assert_eq!(subjects(&first.upserted), ["m8", "m7", "m6"]);

    let new = fake.with(|model| {
        let new = model.add_email(&["Inbox"], Mail::new("m9"));
        model.edit(&ids[7], |email| {
            email.keywords.insert("$seen".to_owned());
        });
        model.remove(&ids[6]);
        new
    });
    fake.clear_log();
    let delta = session.changes(&folder, Some(&first.state), 3).unwrap();
    assert_eq!(subjects(&delta.upserted), ["m9", "m8"]);
    assert!(delta.arrived.contains(&new));
    assert_eq!(delta.removed, [ids[6].clone()]);
    assert!(!delta.reset);
    assert_eq!(anchored(&fake), 1);

    // Mail older than the newest page changes: it is not news.
    fake.with(|model| {
        model.edit(&ids[1], |email| {
            email.keywords.insert("$flagged".to_owned());
        });
    });
    let delta = session.changes(&folder, Some(&delta.state), 3).unwrap();
    assert_eq!(subjects(&delta.upserted), ["m2"]);
    assert!(delta.arrived.is_empty());

    // Older mail is paged by date.
    let older = session.older(&folder, &delta.state, 3).unwrap();
    assert_eq!(subjects(&older.items), ["m5", "m4", "m3"]);
    let older = session
        .older(&folder, older.state.as_deref().unwrap(), 3)
        .unwrap();
    assert_eq!(subjects(&older.items), ["m2", "m1"]);
    assert_eq!(
        session.checkpoint_has_older(older.state.as_deref()),
        Some(false)
    );
    // The refusal was remembered.
    assert_eq!(anchored(&fake), 1);
}

#[test]
fn a_listing_longer_than_one_page_goes_on_by_date_without_anchors() {
    let fake = without_anchor(3);
    seed(&fake, 8);
    let mut session = connect(&fake);
    let first = session.changes(&inbox(&fake), None, 7).unwrap();
    assert_eq!(
        subjects(&first.upserted),
        ["m8", "m7", "m6", "m5", "m4", "m3", "m2"]
    );
    let older = session.older(&inbox(&fake), &first.state, 7).unwrap();
    assert_eq!(subjects(&older.items), ["m1"]);
}

#[test]
fn mail_of_one_second_is_all_paged_without_anchors() {
    let fake = without_anchor(2);
    let ids = seed(&fake, 6);
    fake.with(|model| {
        for id in &ids {
            model.edit(id, |email| email.received = 1_700_000_000);
        }
    });
    let folder = inbox(&fake);
    let mut session = connect(&fake);
    let first = session.changes(&folder, None, 2).unwrap();
    let mut listed: Vec<String> = first.upserted.iter().map(|i| i.subject.clone()).collect();
    let mut state = first.state;
    // A message the next page starts after leaves: nothing is skipped.
    fake.with(|model| model.remove(&ids[4]));
    for _ in 0..6 {
        if session.checkpoint_has_older(Some(&state)) == Some(false) {
            break;
        }
        let older = session.older(&folder, &state, 2).unwrap();
        listed.extend(older.items.iter().map(|i| i.subject.clone()));
        state = older.state.unwrap();
    }
    assert_eq!(session.checkpoint_has_older(Some(&state)), Some(false));
    listed.sort_unstable();
    listed.dedup();
    assert_eq!(listed, ["m1", "m2", "m3", "m4", "m5", "m6"]);
}

#[test]
fn another_invalid_argument_is_not_taken_for_a_refused_anchor() {
    let fake = Fake::start();
    let ids = seed(&fake, 4);
    let folder = inbox(&fake);
    let mut session = connect(&fake);
    fake.with(|model| model.config.fail_method = Some(("Email/query", "invalidArguments")));
    let error = session.older(&folder, &ids[2], 2).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    fake.with(|model| model.config.fail_method = None);
    fake.clear_log();
    let older = session.older(&folder, &ids[2], 2).unwrap();
    assert_eq!(subjects(&older.items), ["m2", "m1"]);
    assert_eq!(anchored(&fake), 1);
}

#[test]
fn small_requests_respect_the_advertised_call_limit() {
    for max_calls in [1, 2, 3] {
        let fake = Fake::start();
        seed(&fake, 4);
        fake.with(|model| model.config.max_calls = max_calls);
        let folder = inbox(&fake);
        let mut session = connect(&fake);
        let first = session.changes(&folder, None, 2).unwrap();
        assert_eq!(subjects(&first.upserted), ["m4", "m3"]);
        fake.with(|model| {
            model.add_email(&["Inbox"], Mail::new("m5"));
        });
        let delta = session.changes(&folder, Some(&first.state), 2).unwrap();
        assert_eq!(subjects(&delta.upserted), ["m5"]);
        assert!(!delta.reset);
        for request in fake.api_requests() {
            assert!(u64::try_from(request.calls().len()).unwrap() <= max_calls);
        }
    }
}

#[test]
fn a_thread_is_every_email_of_it_in_whatever_mailbox_in_one_request() {
    let fake = Fake::start();
    let (first, filed, other) = fake.with(|model| {
        let first = model.add_email(&["Inbox"], Mail::new("Question"));
        let thread = model.email(&first).thread.clone();
        let message_id = model.email(&first).message_id.clone();
        let filed = model.add_email(
            &["Archive"],
            Mail::new("Re: Question").reply_to(&message_id, &thread),
        );
        let other = model.add_email(&["Inbox"], Mail::new("Unrelated"));
        (first, filed, other)
    });
    let (thread, archive) =
        fake.with(|model| (model.email(&first).thread.clone(), model.mailbox("Archive")));
    let mut session = connect(&fake);
    fake.clear_log();
    let items = session.thread(&thread).unwrap();

    let mut ids: Vec<&str> = items.iter().map(|item| item.id.as_str()).collect();
    ids.sort_unstable();
    let mut expected = vec![first.as_str(), filed.as_str()];
    expected.sort_unstable();
    assert_eq!(ids, expected);
    assert!(!ids.contains(&other.as_str()));
    let reply = items.iter().find(|item| item.id == filed).unwrap();
    assert_eq!(reply.folders, [archive]);
    assert_eq!(reply.thread.as_deref(), Some(thread.as_str()));

    let requests = fake.api_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].methods(), ["Thread/get", "Email/get"]);
    assert_eq!(
        requests[0].calls()[1].1["#ids"],
        json!({"resultOf": "c0", "name": "Thread/get", "path": "/list/*/emailIds"})
    );
    // A thread the server does not know has no emails.
    assert!(session.thread("nowhere").unwrap().is_empty());
}

#[test]
fn an_account_wide_search_leaves_out_trash_and_junk() {
    let fake = Fake::start();
    let (trash, junk) = fake.with(|model| {
        let trash = model.add_mailbox("Trash", None, Some("trash"));
        let junk = model.add_mailbox("Junk", None, Some("junk"));
        model.add_email(&["Inbox"], Mail::new("Invoice kept"));
        model.add_email(&["Trash"], Mail::new("Invoice deleted"));
        model.add_email(&["Junk"], Mail::new("Invoice spam"));
        // Kept in Archive too: not lost to a search.
        model.add_email(&["Trash", "Archive"], Mail::new("Invoice filed"));
        (trash, junk)
    });
    let mut session = connect(&fake);
    let criteria = SearchCriteria {
        text: Some("invoice".to_owned()),
        ..SearchCriteria::default()
    };
    let found = |items: &[fluxmail_engine::RemoteItem]| {
        let mut subjects: Vec<String> = items.iter().map(|i| i.subject.clone()).collect();
        subjects.sort_unstable();
        subjects
    };

    fake.clear_log();
    let everywhere = session.search(None, &criteria, 10).unwrap();
    assert_eq!(found(&everywhere), ["Invoice filed", "Invoice kept"]);
    let query = fake
        .api_requests()
        .iter()
        .flat_map(|r| r.calls())
        .find(|(name, _)| name == "Email/query")
        .unwrap()
        .1;
    let conditions = &query["filter"]["conditions"];
    assert_eq!(conditions[0], json!({"text": "invoice"}));
    let mut hidden: Vec<String> =
        serde_json::from_value(conditions[1]["inMailboxOtherThan"].clone()).unwrap();
    hidden.sort_unstable();
    let mut expected = vec![trash.clone(), junk];
    expected.sort_unstable();
    assert_eq!(hidden, expected);

    // Looking at the mailbox itself shows what is in it.
    let inside = session.search(Some(&trash), &criteria, 10).unwrap();
    assert_eq!(found(&inside), ["Invoice deleted", "Invoice filed"]);
    // So do the excerpts of a search.
    let hits = session.search_hits(None, &criteria, 10).unwrap();
    assert_eq!(found(&hits.items), ["Invoice filed", "Invoice kept"]);

    // A search of everything with nothing to leave out has no extra condition.
    let plain = Fake::start();
    plain.with(|model| model.add_email(&["Inbox"], Mail::new("Invoice")));
    let mut session = connect(&plain);
    plain.clear_log();
    assert_eq!(session.search(None, &criteria, 10).unwrap().len(), 1);
    let query = plain
        .api_requests()
        .iter()
        .flat_map(|r| r.calls())
        .find(|(name, _)| name == "Email/query")
        .unwrap()
        .1;
    assert_eq!(query["filter"], json!({"text": "invoice"}));
}
