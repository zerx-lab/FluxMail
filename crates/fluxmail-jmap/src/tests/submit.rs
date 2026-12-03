//! Sending: identity choice, the batched import-and-submit request and
//! what happens when the server says no.

use fluxmail_engine::{
    DsnNotify, DsnRequest, DsnReturn, Envelope, RemoteErrorKind, SubmissionStatus,
};
use serde_json::json;

use super::connect;
use super::fake::{ACCOUNT, Fake, USER};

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
    fake.with(|model| model.identities.push(("i2".into(), "*@example.net".into())));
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
    fake.with(|model| {
        model
            .identities
            .push(("i9".into(), "late@example.net".into()))
    });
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
    fake.with(|model| {
        assert!(model.sent.is_empty());
        assert_eq!(model.ids_in("Sent").len(), 1);
    });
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
    assert!(
        session
            .submission_status(&format!("{ACCOUNT}/unknown"))
            .is_err()
    );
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
