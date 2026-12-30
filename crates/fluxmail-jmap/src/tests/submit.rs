//! Sending: identity choice, the batched import-and-submit request and
//! what happens when the server says no.

use fluxmail_engine::{
    DsnNotify, DsnRequest, DsnReturn, Envelope, RemoteErrorKind, StoreSession, SubmissionStatus,
};
use serde_json::json;

use super::connect;
use super::fake::{ACCOUNT, Fake, Garble, PastLimit, USER};

const RAW: &[u8] =
    b"From: Ada <ada@example.com>\r\nTo: bob@example.org\r\nSubject: Hi\r\nMessage-ID: <s1@client.test>\r\n\r\nHello Bob";

fn envelope(from: &str, to: &[&str]) -> Envelope {
    Envelope::new(from, to.iter().map(|a| (*a).to_owned()).collect())
}

fn uploads(fake: &Fake) -> usize {
    fake.requests()
        .iter()
        .filter(|r| r.method == "POST" && r.path.starts_with("/jmap/upload/"))
        .count()
}

fn ids(fake: &Fake) -> (String, String) {
    fake.with(|model| (model.mailbox("Drafts"), model.mailbox("Sent")))
}

#[test]
fn the_drafts_mailbox_is_found_past_the_limit_of_one_get() {
    for past in [PastLimit::Truncate, PastLimit::Refuse] {
        let fake = Fake::start();
        let (drafts, sent) = ids(&fake);
        fake.with(|model| {
            model.config.max_get = 1;
            model.config.past_mailbox_limit = Some(past);
        });
        let mut session = connect(&fake);
        fake.clear_log();
        session
            .submit(RAW, &envelope(USER, &["bob@example.org"]), Some(&sent))
            .unwrap();
        let import = fake
            .api_requests()
            .iter()
            .flat_map(|request| request.calls())
            .find(|(method, _)| method == "Email/import")
            .unwrap();
        assert_eq!(
            import.1["emails"]["m"]["mailboxIds"],
            json!({ drafts: true })
        );
    }
}

#[test]
fn a_message_goes_out_as_one_batched_import_and_submission() {
    let fake = Fake::start();
    let (drafts, sent) = ids(&fake);
    let mut session = connect(&fake);
    fake.clear_log();
    // Carol is a Bcc: she is in the envelope and nowhere in the message.
    let envelope = envelope(USER, &["bob@example.org", "carol@example.net"]);
    session.submit(RAW, &envelope, Some(&sent)).unwrap();

    fake.with(|model| {
        assert_eq!(model.sent.len(), 1);
        let delivered = &model.sent[0];
        assert_eq!(delivered.from, USER);
        assert_eq!(
            delivered.recipients,
            ["bob@example.org", "carol@example.net"]
        );
        assert_eq!(delivered.raw, RAW);
        // The staged draft became the sent copy: seen, no longer a draft.
        let copy = model.email(&delivered.email);
        assert_eq!(copy.mailboxes.iter().collect::<Vec<_>>(), [&sent]);
        assert_eq!(copy.keywords.iter().collect::<Vec<_>>(), ["$seen"]);
        assert_eq!(model.emails.len(), 1);
    });

    // Identities and mailboxes in one request, the upload, then the batch.
    let requests = fake.api_requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(uploads(&fake), 1);
    assert_eq!(requests[0].methods(), ["Identity/get", "Mailbox/get"]);
    assert!(
        requests[0].body["using"]
            .to_string()
            .contains("jmap:submission")
    );
    assert_eq!(
        requests[1].methods(),
        ["Email/import", "EmailSubmission/set"]
    );

    let calls = requests[1].calls();
    assert_eq!(
        calls[0].1["emails"]["m"]["mailboxIds"],
        json!({ drafts.clone(): true })
    );
    assert_eq!(
        calls[0].1["emails"]["m"]["keywords"],
        json!({"$draft": true, "$seen": true})
    );
    let create = &calls[1].1["create"]["s"];
    assert_eq!(create["identityId"], "i1");
    assert_eq!(create["emailId"], "#m");
    assert_eq!(create["envelope"]["mailFrom"], json!({"email": USER}));
    assert_eq!(
        create["envelope"]["rcptTo"],
        json!([{"email": "bob@example.org"}, {"email": "carol@example.net"}])
    );
    assert_eq!(
        calls[1].1["onSuccessUpdateEmail"],
        json!({"#s": {
            "keywords/$draft": null,
            format!("mailboxIds/{drafts}"): null,
            format!("mailboxIds/{sent}"): true,
        }})
    );

    // The identities are remembered: the next message is one request fewer.
    fake.clear_log();
    session.submit(RAW, &envelope, Some(&sent)).unwrap();
    assert_eq!(fake.api_requests().len(), 1);
    assert_eq!(uploads(&fake), 1);
}

#[test]
fn without_a_sent_folder_the_staged_copy_goes_away() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    session
        .submit(RAW, &envelope(USER, &["bob@example.org"]), None)
        .unwrap();
    fake.with(|model| {
        assert_eq!(model.sent.len(), 1);
        assert!(model.emails.is_empty());
    });
    let last = fake.api_requests().pop().unwrap();
    assert!(last.calls()[1].1["onSuccessDestroyEmail"].is_array());
}

#[test]
fn a_message_to_keep_no_copy_of_goes_out_without_a_drafts_folder() {
    let fake = Fake::start();
    let (drafts, sent) = ids(&fake);
    fake.with(|model| model.remove_mailbox(&drafts));
    let mut session = connect(&fake);
    session
        .submit_unfiled(RAW, &envelope(USER, &["carol@example.net"]), &sent)
        .unwrap();
    fake.with(|model| {
        assert_eq!(model.sent.len(), 1);
        assert!(model.emails.is_empty());
    });
}

#[test]
fn a_sender_no_identity_covers_is_refused_before_anything_is_stored() {
    let fake = Fake::start();
    let (_, sent) = ids(&fake);
    let mut session = connect(&fake);
    fake.clear_log();
    let error = session
        .submit(
            RAW,
            &envelope("eve@evil.test", &["bob@example.org"]),
            Some(&sent),
        )
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("eve@evil.test"), "{}", error.message);
    assert!(error.message.contains(USER), "{}", error.message);
    assert_eq!(uploads(&fake), 0);
    assert_eq!(fake.api_requests().len(), 1);
    fake.with(|model| assert!(model.sent.is_empty() && model.emails.is_empty()));
}

#[test]
fn a_domain_wide_identity_covers_its_addresses() {
    let fake = Fake::start();
    let (_, sent) = ids(&fake);
    fake.with(|model| model.add_identity("i2", "*@example.net"));
    let mut session = connect(&fake);
    session
        .submit(
            RAW,
            &envelope("anyone@Example.NET", &["bob@example.org"]),
            Some(&sent),
        )
        .unwrap();
    let request = fake.api_requests().pop().unwrap();
    assert_eq!(request.calls()[1].1["create"]["s"]["identityId"], "i2");
}

#[test]
fn an_identity_added_later_is_found_when_the_known_ones_do_not_fit() {
    let fake = Fake::start();
    let (_, sent) = ids(&fake);
    let mut session = connect(&fake);
    let late = envelope("late@example.net", &["bob@example.org"]);
    assert!(session.submit(RAW, &late, Some(&sent)).is_err());
    fake.with(|model| model.add_identity("i9", "late@example.net"));
    session.submit(RAW, &late, Some(&sent)).unwrap();
    assert_eq!(fake.with(|model| model.sent.len()), 1);
}

#[test]
fn a_refusal_by_the_server_removes_the_staged_message() {
    let fake = Fake::start();
    let (_, sent) = ids(&fake);
    fake.with(|model| model.config.refuse_submission = Some("tooManyRecipients"));
    let mut session = connect(&fake);
    let error = session
        .submit(RAW, &envelope(USER, &["bob@example.org"]), Some(&sent))
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(
        error.message.contains("tooManyRecipients"),
        "{}",
        error.message
    );
    fake.with(|model| assert!(model.sent.is_empty() && model.emails.is_empty()));
}

#[test]
fn a_failure_before_the_send_leaves_nothing_open() {
    // The lookup of the identities, then the upload of the message.
    for path in ["/jmap/api", "/jmap/upload/"] {
        let fake = Fake::start();
        let (_, sent) = ids(&fake);
        let envelope = envelope(USER, &["bob@example.org"]);
        let mut session = connect(&fake);
        fake.with(|model| model.config.fail_path = Some((path, 503)));
        let error = session.submit(RAW, &envelope, Some(&sent)).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Deferred, "{path}: {error}");
        fake.with(|model| {
            assert!(model.sent.is_empty() && model.emails.is_empty());
            model.config.fail_path = None;
        });
        session.submit(RAW, &envelope, Some(&sent)).unwrap();
        assert_eq!(fake.with(|model| model.sent.len()), 1);
    }
}

#[test]
fn a_session_that_cannot_be_refreshed_before_the_send_leaves_nothing_open() {
    let fake = Fake::start();
    let (_, sent) = ids(&fake);
    fake.with(|model| model.config.max_delayed_send = 30);
    let envelope = envelope(USER, &["bob@example.org"]);
    let mut session = connect(&fake);
    // The next answer tells the client to fetch the session again.
    fake.with(|model| model.config.session_state = "s2".into());
    session.folders().unwrap();
    fake.with(|model| model.config.fail_path = Some(("/jmap/session", 503)));
    let error = session
        .submit_delayed(RAW, &envelope, Some(&sent), 30)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Deferred, "{error}");

    // With the identities known, the refresh comes right before the send.
    fake.with(|model| model.config.fail_path = None);
    session.submit(RAW, &envelope, Some(&sent)).unwrap();
    fake.with(|model| model.config.session_state = "s3".into());
    session.folders().unwrap();
    fake.with(|model| model.config.fail_path = Some(("/jmap/session", 503)));
    let error = session.submit(RAW, &envelope, Some(&sent)).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Deferred, "{error}");
    assert_eq!(fake.with(|model| model.sent.len()), 1);
}

#[test]
fn a_send_whose_own_request_fails_is_open() {
    let fake = Fake::start();
    let (_, sent) = ids(&fake);
    let envelope = envelope(USER, &["bob@example.org"]);
    let mut session = connect(&fake);
    // Leaves the identities known: the send is then the only API request.
    session.submit(RAW, &envelope, Some(&sent)).unwrap();
    fake.with(|model| model.config.fail_path = Some(("/jmap/api", 503)));
    let error = session.submit(RAW, &envelope, Some(&sent)).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
}

#[test]
fn a_send_without_a_readable_answer_is_open_and_keeps_the_sent_copy() {
    for method in ["Email/import", "EmailSubmission/set"] {
        for garble in [
            Garble::Unanswered,
            Garble::Empty,
            Garble::Malformed,
            Garble::Truncated,
        ] {
            let fake = Fake::start();
            let (_, sent) = ids(&fake);
            fake.with(|model| model.config.garble = Some((method, garble)));
            let mut session = connect(&fake);
            let error = session
                .submit(RAW, &envelope(USER, &["bob@example.org"]), Some(&sent))
                .unwrap_err();
            assert_eq!(
                error.kind,
                RemoteErrorKind::Unreachable,
                "{method} {garble:?}: {error}"
            );
            // The message did go out, so its copy must stay.
            fake.with(|model| {
                assert_eq!(model.sent.len(), 1, "{method} {garble:?}");
                assert_eq!(model.ids_in("Sent").len(), 1, "{method} {garble:?}");
            });
        }
    }
}

#[test]
fn a_submission_method_that_fails_sends_nothing_and_says_whether_to_retry() {
    for (error_type, kind) in [
        ("serverUnavailable", RemoteErrorKind::Deferred),
        ("forbidden", RemoteErrorKind::Denied),
        ("invalidArguments", RemoteErrorKind::Protocol),
    ] {
        let fake = Fake::start();
        let (_, sent) = ids(&fake);
        fake.with(|model| model.config.fail_method = Some(("EmailSubmission/set", error_type)));
        let mut session = connect(&fake);
        let error = session
            .submit(RAW, &envelope(USER, &["bob@example.org"]), Some(&sent))
            .unwrap_err();
        assert_eq!(error.kind, kind, "{error_type}");
        fake.with(|model| assert!(model.sent.is_empty() && model.emails.is_empty()));
    }
}

#[test]
fn a_send_the_server_did_in_part_is_open_and_keeps_the_message() {
    let fake = Fake::start();
    let (_, sent) = ids(&fake);
    fake.with(|model| {
        model.config.fail_method = Some(("EmailSubmission/set", "serverPartialFail"));
    });
    let mut session = connect(&fake);
    let error = session
        .submit(RAW, &envelope(USER, &["bob@example.org"]), Some(&sent))
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    assert_eq!(fake.with(|model| model.emails.len()), 1);
}

#[test]
fn a_message_without_recipients_is_refused_by_the_server() {
    let fake = Fake::start();
    let (_, sent) = ids(&fake);
    let mut session = connect(&fake);
    let error = session
        .submit(RAW, &envelope(USER, &[]), Some(&sent))
        .unwrap_err();
    assert!(error.message.contains("noRecipients"), "{}", error.message);
    fake.with(|model| assert!(model.sent.is_empty() && model.emails.is_empty()));
}

#[test]
fn a_server_that_cannot_send_is_not_asked_to() {
    let fake = Fake::start();
    fake.with(|model| model.config.submission = false);
    let mut session = connect(&fake);
    fake.clear_log();
    let error = session
        .submit(RAW, &envelope(USER, &["bob@example.org"]), None)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(fake.requests().is_empty());
}

#[test]
fn without_a_drafts_folder_the_message_is_staged_in_sent() {
    let fake = Fake::start();
    fake.with(|model| {
        model
            .mailboxes
            .retain(|_, m| m.role.as_deref() != Some("drafts"))
    });
    let sent = fake.with(|model| model.mailbox("Sent"));
    let mut session = connect(&fake);
    session
        .submit(RAW, &envelope(USER, &["bob@example.org"]), Some(&sent))
        .unwrap();
    fake.with(|model| {
        let copy = model.email(&model.sent[0].email);
        assert_eq!(copy.mailboxes.iter().collect::<Vec<_>>(), [&sent]);
        assert_eq!(copy.keywords.iter().collect::<Vec<_>>(), ["$seen"]);
    });
    let last = fake.api_requests().pop().unwrap();
    assert_eq!(
        last.calls()[1].1["onSuccessUpdateEmail"],
        json!({"#s": {"keywords/$draft": null}})
    );
}

#[test]
fn a_message_larger_than_the_upload_limit_is_not_sent() {
    let fake = Fake::start();
    fake.with(|model| model.config.max_upload = 16);
    let mut session = connect(&fake);
    let error = session
        .submit(RAW, &envelope(USER, &["bob@example.org"]), None)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert_eq!(uploads(&fake), 0);
    fake.with(|model| assert!(model.sent.is_empty()));
}

#[test]
fn delivery_status_requests_travel_as_smtp_parameters() {
    let fake = Fake::start();
    let (_, sent) = ids(&fake);
    let mut session = connect(&fake);
    let dsn = DsnRequest {
        notify: DsnNotify::On {
            success: true,
            failure: true,
            delay: false,
        },
        ret: Some(DsnReturn::Headers),
        envelope_id: Some("job 7".to_owned()),
    };
    let envelope = envelope(USER, &["bob@example.org"]).with_dsn(dsn);
    session.submit(RAW, &envelope, Some(&sent)).unwrap();
    let request = fake.api_requests().pop().unwrap();
    let create = &request.calls()[1].1["create"]["s"]["envelope"];
    assert_eq!(
        create["mailFrom"],
        json!({"email": USER, "parameters": {"RET": "HDRS", "ENVID": "job 7"}})
    );
    assert_eq!(
        create["rcptTo"],
        json!([{"email": "bob@example.org", "parameters": {"NOTIFY": "SUCCESS,FAILURE"}}])
    );
}

#[test]
fn a_server_without_dsn_is_not_asked_for_it() {
    let fake = Fake::start();
    fake.with(|model| model.config.dsn = false);
    let mut session = connect(&fake);
    fake.clear_log();
    let dsn = DsnRequest {
        notify: DsnNotify::Never,
        ret: None,
        envelope_id: None,
    };
    let asking = envelope(USER, &["bob@example.org"]).with_dsn(dsn);
    let error = session.submit(RAW, &asking, None).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    assert!(error.message.contains("DSN"), "{}", error.message);
    assert!(fake.requests().is_empty());
    // Without the request the same server sends fine.
    session
        .submit(RAW, &envelope(USER, &["bob@example.org"]), None)
        .unwrap();
}

#[test]
fn delayed_send_survives_reconnect_and_cancel_prevents_delivery() {
    let fake = Fake::start();
    let (_, sent) = ids(&fake);
    fake.with(|model| model.config.max_delayed_send = 120);
    let mut session = connect(&fake);
    assert_eq!(session.max_delayed_send(), 120);
    let envelope = envelope(USER, &["bob@example.org"]).with_dsn(DsnRequest {
        notify: DsnNotify::Never,
        ret: Some(DsnReturn::Headers),
        envelope_id: None,
    });

    let (reference, status) = session
        .submit_delayed(RAW, &envelope, Some(&sent), 120)
        .unwrap();
    assert_eq!(status, SubmissionStatus::Pending);
    let request = fake.api_requests().pop().unwrap();
    assert_eq!(
        request.calls()[1].1["create"]["s"]["envelope"]["mailFrom"],
        json!({"email": USER, "parameters": {"HOLDFOR": "120", "RET": "HDRS"}})
    );
    fake.with(|model| {
        assert!(model.sent.is_empty());
        assert_eq!(model.ids_in("Sent").len(), 1);
    });

    drop(session);
    let mut session = connect(&fake);
    assert_eq!(
        session.submission_status(&reference).unwrap(),
        SubmissionStatus::Pending
    );
    session.cancel_submission(&reference).unwrap();
    assert_eq!(
        session.submission_status(&reference).unwrap(),
        SubmissionStatus::Canceled
    );
    // Nothing went out, so nothing stays filed as sent.
    fake.with(|model| assert!(model.sent.is_empty() && model.emails.is_empty()));
}

/// A session with a message held by the server, and the submission.
fn held(fake: &Fake) -> (Box<dyn StoreSession>, String) {
    let (_, sent) = ids(fake);
    fake.with(|model| model.config.max_delayed_send = 30);
    let mut session = connect(fake);
    let (reference, _) = session
        .submit_delayed(RAW, &envelope(USER, &["bob@example.org"]), Some(&sent), 30)
        .unwrap();
    (session, reference)
}

#[test]
fn a_message_that_went_out_before_the_cancellation_keeps_its_sent_copy() {
    let fake = Fake::start();
    let (mut session, reference) = held(&fake);
    let (_, id) = reference.split_once('/').unwrap();
    fake.with(|model| model.release_submission(id));
    let error = session.cancel_submission(&reference).unwrap_err();
    assert_eq!(error.message, "cannotUnsend");
    fake.with(|model| {
        assert_eq!(model.sent.len(), 1);
        assert_eq!(model.ids_in("Sent").len(), 1);
    });
}

#[test]
fn a_copy_that_cannot_be_removed_does_not_undo_the_cancellation() {
    let fake = Fake::start();
    let (mut session, reference) = held(&fake);
    fake.with(|model| model.config.fail_method = Some(("Email/set", "serverFail")));
    session.cancel_submission(&reference).unwrap();
    assert_eq!(
        session.submission_status(&reference).unwrap(),
        SubmissionStatus::Canceled
    );
}

#[test]
fn a_submission_the_server_forgot_is_unknown() {
    let fake = Fake::start();
    let (mut session, reference) = held(&fake);
    let (_, id) = reference.split_once('/').unwrap();
    fake.with(|model| model.forget_submission(id));
    assert_eq!(
        session.submission_status(&reference).unwrap(),
        SubmissionStatus::Unknown
    );
}

#[test]
fn a_delayed_send_answered_without_an_id_is_open() {
    let fake = Fake::start();
    let (_, sent) = ids(&fake);
    fake.with(|model| {
        model.config.max_delayed_send = 30;
        model.config.garble = Some(("EmailSubmission/set", Garble::Empty));
    });
    let mut session = connect(&fake);
    let error = session
        .submit_delayed(RAW, &envelope(USER, &["bob@example.org"]), Some(&sent), 30)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    assert_eq!(fake.with(|model| model.ids_in("Sent").len()), 1);
}

#[test]
fn a_delayed_send_whose_answer_was_lost_is_found_by_its_message_id() {
    let fake = Fake::start();
    let (_, sent) = ids(&fake);
    fake.with(|model| {
        model.config.max_delayed_send = 30;
        model.config.garble = Some(("EmailSubmission/set", Garble::Unanswered));
    });
    let mut session = connect(&fake);
    let error = session
        .submit_delayed(RAW, &envelope(USER, &["bob@example.org"]), Some(&sent), 30)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    fake.with(|model| model.config.garble = None);

    let found = session.find_submissions("s1@client.test").unwrap();
    let [submission] = found.as_slice() else {
        panic!("one submission: {found:?}");
    };
    assert_eq!(
        session.submission_status(submission).unwrap(),
        SubmissionStatus::Pending
    );
    session.cancel_submission(submission).unwrap();
    fake.with(|model| assert!(model.sent.is_empty()));
}

#[test]
fn every_submission_of_a_message_is_found_whatever_the_page_size() {
    let fake = Fake::start();
    let (mut session, first) = held(&fake);
    let (_, sent) = ids(&fake);
    let (second, _) = session
        .submit_delayed(RAW, &envelope(USER, &["bob@example.org"]), Some(&sent), 30)
        .unwrap();
    let (_, id) = first.split_once('/').unwrap();
    fake.with(|model| {
        model.release_submission(id);
        model.config.max_query_limit = Some(1);
    });

    let mut found = session.find_submissions("s1@client.test").unwrap();
    found.sort_unstable();
    let mut expected = [first.clone(), second.clone()];
    expected.sort_unstable();
    assert_eq!(found, expected);
    assert_eq!(
        session.submission_status(&first).unwrap(),
        SubmissionStatus::Final
    );
    assert_eq!(
        session.submission_status(&second).unwrap(),
        SubmissionStatus::Pending
    );
}

#[test]
fn a_submission_of_a_message_with_a_longer_id_is_not_taken_for_this_one() {
    let fake = Fake::start();
    let (mut session, reference) = held(&fake);
    // The server's filter finds it: the id it has contains this one.
    let found = session.find_submissions("1@client.test").unwrap();
    assert_eq!(found, Vec::<String>::new());
    assert_eq!(
        session.find_submissions("s1@client.test").unwrap(),
        [reference]
    );
}

#[test]
fn a_search_for_submissions_that_fails_is_an_error_and_not_an_empty_answer() {
    let fake = Fake::start();
    let (mut session, _) = held(&fake);
    for (method, fault, kind) in [
        ("Email/query", "serverFail", RemoteErrorKind::Deferred),
        ("Email/get", "serverFail", RemoteErrorKind::Deferred),
        (
            "EmailSubmission/query",
            "rateLimit",
            RemoteErrorKind::RateLimited,
        ),
        (
            "Email/query",
            "unsupportedFilter",
            RemoteErrorKind::Unsupported,
        ),
        (
            "EmailSubmission/query",
            "unknownMethod",
            RemoteErrorKind::Unsupported,
        ),
    ] {
        fake.with(|model| model.config.fail_method = Some((method, fault)));
        let error = session.find_submissions("s1@client.test").unwrap_err();
        assert_eq!(error.kind, kind, "{method}: {fault}");
    }
}

#[test]
fn an_accepted_id_is_kept_when_initial_status_is_missing() {
    let fake = Fake::start();
    fake.with(|model| {
        model.config.max_delayed_send = 30;
        model.config.omit_created_undo_status = true;
    });
    let mut session = connect(&fake);
    let (reference, status) = session
        .submit_delayed(RAW, &envelope(USER, &["bob@example.org"]), None, 30)
        .unwrap();
    assert_eq!(status, SubmissionStatus::Pending);
    let (account, submission_id) = reference.split_once('/').unwrap();
    assert_eq!(account, ACCOUNT);
    fake.with(|model| {
        model.script.push_back(503);
        model.release_submission(submission_id);
    });

    assert_eq!(
        session.submission_status(&reference).unwrap_err().kind,
        RemoteErrorKind::Unreachable
    );
    let mut session = connect(&fake);
    assert_eq!(
        session.submission_status(&reference).unwrap(),
        SubmissionStatus::Final
    );
    let error = session.cancel_submission(&reference).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert_eq!(error.message, "cannotUnsend");
    fake.with(|model| {
        assert_eq!(model.sent.len(), 1);
        assert_eq!(model.sent[0].raw, RAW);
    });
}

#[test]
fn a_changed_primary_account_cannot_cancel_an_older_submission() {
    let fake = Fake::start();
    fake.with(|model| model.config.max_delayed_send = 30);
    let mut session = connect(&fake);
    let (reference, _) = session
        .submit_delayed(RAW, &envelope(USER, &["bob@example.org"]), None, 30)
        .unwrap();
    fake.with(|model| {
        model.config.primary_account = "B2";
        model.config.session_state = "s2".into();
    });
    assert_eq!(
        session.submission_status(&reference).unwrap(),
        SubmissionStatus::Pending
    );
    fake.clear_log();
    let error = session.cancel_submission(&reference).unwrap_err();
    assert!(
        error.message.contains("different account"),
        "{}",
        error.message
    );
    assert!(session.submission_status(&reference).is_err());
    assert!(fake.api_requests().is_empty());
}

#[test]
fn unsupported_or_out_of_range_delays_do_not_submit() {
    let fake = Fake::start();
    let envelope = envelope(USER, &["bob@example.org"]);
    let mut session = connect(&fake);
    assert_eq!(session.max_delayed_send(), 0);
    fake.clear_log();
    assert!(session.submit_delayed(RAW, &envelope, None, 15).is_err());
    assert!(fake.requests().is_empty());
    session.submit(RAW, &envelope, None).unwrap();

    fake.with(|model| model.config.max_delayed_send = 30);
    let mut session = connect(&fake);
    fake.clear_log();
    for seconds in [0, 31] {
        assert!(
            session
                .submit_delayed(RAW, &envelope, None, seconds)
                .is_err()
        );
    }
    assert!(fake.requests().is_empty());
}

#[test]
fn the_server_can_refuse_a_delayed_submission_without_leaving_a_draft() {
    let fake = Fake::start();
    let (_, sent) = ids(&fake);
    fake.with(|model| {
        model.config.max_delayed_send = 30;
        model.config.refuse_submission = Some("forbiddenToSend");
    });
    let mut session = connect(&fake);
    let error = session
        .submit_delayed(RAW, &envelope(USER, &["bob@example.org"]), Some(&sent), 30)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(
        error.message.contains("forbiddenToSend"),
        "{}",
        error.message
    );
    fake.with(|model| assert!(model.sent.is_empty() && model.emails.is_empty()));
}
