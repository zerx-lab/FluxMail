//! A message stored or sent in place of an earlier one, the date a stored
//! message keeps, and a send the server holds until a time.

use fluxmail_engine::{Envelope, FutureRelease, RemoteErrorKind};
use fluxmail_proto::MessageFlags;
use serde_json::json;

use super::connect;
use super::fake::{Fake, Mail, USER};
use crate::email::format_utc;

const FIRST: &[u8] =
    b"From: ada@example.com\r\nTo: bob@example.org\r\nSubject: First\r\nMessage-ID: <r1@client.test>\r\n\r\nHello";
const SECOND: &[u8] =
    b"From: ada@example.com\r\nTo: bob@example.org\r\nSubject: Second\r\nMessage-ID: <r2@client.test>\r\n\r\nHello again";

fn draft() -> MessageFlags {
    MessageFlags {
        seen: true,
        draft: true,
        ..MessageFlags::default()
    }
}

fn folder(fake: &Fake, name: &str) -> String {
    fake.with(|model| model.mailbox(name))
}

fn old_draft(fake: &Fake) -> String {
    fake.with(|model| {
        let id = model.add_email(&["Drafts"], Mail::new("old"));
        let email = model.emails.get_mut(&id).unwrap();
        email.keywords.insert("$draft".to_owned());
        id
    })
}

fn envelope() -> Envelope {
    Envelope::new(USER, vec!["bob@example.org".to_owned()])
}

#[test]
fn a_stored_message_keeps_the_date_it_was_received() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    let inbox = folder(&fake, "Inbox");
    let id = session
        .append(&inbox, FIRST, MessageFlags::default(), Some(1_600_000_000))
        .unwrap();
    let request = fake.api_requests().pop().unwrap();
    assert_eq!(
        request.calls()[0].1["emails"]["m"]["receivedAt"],
        "2020-09-13T12:26:40Z"
    );
    fake.with(|model| assert_eq!(model.email(&id).received, 1_600_000_000));
}

#[test]
fn a_stored_message_without_a_date_is_left_to_the_server() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    let inbox = folder(&fake, "Inbox");
    let id = session
        .append(&inbox, FIRST, MessageFlags::default(), None)
        .unwrap();
    let request = fake.api_requests().pop().unwrap();
    assert!(
        request.calls()[0].1["emails"]["m"]
            .get("receivedAt")
            .is_none()
    );
    fake.with(|model| assert!(model.email(&id).received >= model.now() - 60));
}

#[test]
fn a_replacement_is_stored_before_the_old_message_is_removed() {
    let fake = Fake::start();
    let drafts = folder(&fake, "Drafts");
    let old = old_draft(&fake);
    let mut session = connect(&fake);
    fake.clear_log();
    let (id, removed) = session
        .append_replacing(&drafts, SECOND, draft(), None, &old)
        .unwrap();
    assert!(removed);
    assert_ne!(id, old);
    // Import first: a refusal then leaves the old message where it is.
    let sets: Vec<Vec<String>> = fake
        .api_requests()
        .iter()
        .map(|request| request.methods())
        .collect();
    assert_eq!(
        sets,
        [vec!["Email/import"], vec!["Email/get"], vec!["Email/set"]]
    );
    fake.with(|model| {
        assert_eq!(model.ids_in("Drafts"), std::slice::from_ref(&id));
        assert!(!model.emails.contains_key(&old));
    });
}

#[test]
fn a_replacement_the_server_refuses_leaves_the_old_message() {
    let fake = Fake::start();
    let old = old_draft(&fake);
    let mut session = connect(&fake);
    let error = session
        .append_replacing("no-such-folder", SECOND, draft(), None, &old)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    fake.with(|model| assert!(model.emails.contains_key(&old)));
}

#[test]
fn a_replacement_the_server_already_holds_is_the_old_message_and_stays() {
    let fake = Fake::start();
    let drafts = folder(&fake, "Drafts");
    let mut session = connect(&fake);
    let first = session.append(&drafts, SECOND, draft(), None).unwrap();
    let (id, removed) = session
        .append_replacing(&drafts, SECOND, draft(), None, &first)
        .unwrap();
    assert_eq!(id, first);
    assert!(removed, "nothing is left for the engine to remove");
    fake.with(|model| assert_eq!(model.ids_in("Drafts"), [first]));
}

#[test]
fn an_old_message_that_is_gone_counts_as_removed() {
    let fake = Fake::start();
    let drafts = folder(&fake, "Drafts");
    let mut session = connect(&fake);
    let (id, removed) = session
        .append_replacing(&drafts, SECOND, draft(), None, "e-gone")
        .unwrap();
    assert!(removed);
    fake.with(|model| assert_eq!(model.ids_in("Drafts"), [id]));
}

#[test]
fn a_sent_draft_takes_the_old_draft_with_it() {
    let fake = Fake::start();
    let sent = folder(&fake, "Sent");
    let old = old_draft(&fake);
    let mut session = connect(&fake);
    let removed = session
        .submit_replacing(FIRST, &envelope(), Some(&sent), &old)
        .unwrap();
    assert!(removed);
    fake.with(|model| {
        assert_eq!(model.sent.len(), 1);
        assert_eq!(model.ids_in("Sent").len(), 1);
        assert!(model.ids_in("Drafts").is_empty());
    });
}

#[test]
fn a_draft_sent_or_moved_on_another_device_is_not_destroyed_when_it_is_replaced() {
    for send in [false, true] {
        // (where the draft is by then, whether it is one still)
        for (name, unsent) in [("Sent", false), ("Archive", true), ("Drafts", false)] {
            let case = format!("{send} {name} {unsent}");
            let fake = Fake::start();
            let (drafts, sent) = (folder(&fake, "Drafts"), folder(&fake, "Sent"));
            let target = folder(&fake, name);
            let old = old_draft(&fake);
            let mut session = connect(&fake);
            // It is the same email all the while.
            fake.with(|model| {
                let email = model.emails.get_mut(&old).unwrap();
                email.mailboxes = [target.clone()].into();
                if !unsent {
                    email.keywords.remove("$draft");
                }
            });

            let removed = if send {
                session
                    .submit_replacing(FIRST, &envelope(), Some(&sent), &old)
                    .unwrap()
            } else {
                let (_, removed) = session
                    .append_replacing(&drafts, SECOND, draft(), None, &old)
                    .unwrap();
                removed
            };

            assert!(!removed, "{case}");
            fake.with(|model| {
                assert_eq!(model.email(&old).mailboxes, [target].into(), "{case}");
                assert_eq!(model.emails.len(), 2, "{case}");
                assert_eq!(model.sent.len(), usize::from(send), "{case}");
            });
            if name != "Drafts" {
                // The engine then deletes it from Drafts, where it is not.
                let stayed = session
                    .destroy(std::slice::from_ref(&old), &drafts)
                    .unwrap();
                assert_eq!(stayed, std::slice::from_ref(&old), "{case}");
            }
        }
    }
}

#[test]
fn a_replaced_draft_that_cannot_be_looked_up_is_left_to_the_engine() {
    for send in [false, true] {
        let fake = Fake::start();
        let (drafts, sent) = (folder(&fake, "Drafts"), folder(&fake, "Sent"));
        let old = old_draft(&fake);
        fake.with(|model| model.config.fail_method = Some(("Email/get", "serverUnavailable")));
        let mut session = connect(&fake);

        let removed = if send {
            session
                .submit_replacing(FIRST, &envelope(), Some(&sent), &old)
                .unwrap()
        } else {
            let (_, removed) = session
                .append_replacing(&drafts, SECOND, draft(), None, &old)
                .unwrap();
            removed
        };

        // Stored or sent all the same, and once.
        assert!(!removed);
        fake.with(|model| {
            assert!(model.emails.contains_key(&old));
            assert_eq!(model.emails.len(), 2);
            assert_eq!(model.sent.len(), usize::from(send));
        });
    }
}

#[test]
fn a_draft_that_is_not_sent_is_not_removed() {
    let fake = Fake::start();
    let sent = folder(&fake, "Sent");
    let old = old_draft(&fake);
    fake.with(|model| model.config.refuse_submission = Some("forbiddenToSend"));
    let mut session = connect(&fake);
    let error = session
        .submit_replacing(FIRST, &envelope(), Some(&sent), &old)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    fake.with(|model| {
        assert!(model.sent.is_empty());
        assert!(model.emails.contains_key(&old));
    });
}

fn offers_future_release(fake: &Fake, interval: u32) -> i64 {
    fake.with(|model| {
        let last = model.now() + i64::from(interval);
        model.config.future_release = Some((interval, last));
        last
    })
}

#[test]
fn a_server_with_future_release_holds_a_message_until_the_time_asked() {
    let fake = Fake::start();
    let last = offers_future_release(&fake, 86_400);
    let sent = folder(&fake, "Sent");
    let mut session = connect(&fake);
    let features = session.features();
    assert!(features.deferred_send);
    assert_eq!(
        features.hold_limit,
        Some(FutureRelease {
            max_interval: 86_400,
            max_until: last,
        })
    );

    let until = fake.with(|model| model.now()) + 3600;
    session
        .submit(FIRST, &envelope().with_hold_until(until), Some(&sent))
        .unwrap();
    let request = fake.api_requests().pop().unwrap();
    assert_eq!(
        request.calls()[1].1["create"]["s"]["envelope"]["mailFrom"],
        json!({"email": USER, "parameters": {"HOLDUNTIL": format_utc(until)}})
    );
    fake.with(|model| {
        // Held, not delivered; and the sent copy is filed at once.
        assert!(model.sent.is_empty());
        assert_eq!(model.held.len(), 1);
        assert_eq!(model.held[0].1, format_utc(until));
        assert_eq!(model.ids_in("Sent").len(), 1);
    });
}

#[test]
fn a_server_without_future_release_is_never_asked_to_hold() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    let features = session.features();
    assert!(!features.deferred_send);
    assert_eq!(features.hold_limit, None);

    fake.clear_log();
    let error = session
        .submit(FIRST, &envelope().with_hold_until(1_700_003_600), None)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    assert!(error.message.contains("FUTURERELEASE"), "{}", error.message);
    // Nothing was uploaded, stored or sent.
    assert!(fake.requests().is_empty());
    fake.with(|model| assert!(model.sent.is_empty() && model.held.is_empty()));
}

#[test]
fn a_time_past_what_the_server_holds_is_refused_and_nothing_stays_staged() {
    let fake = Fake::start();
    offers_future_release(&fake, 3600);
    let mut session = connect(&fake);
    let until = fake.with(|model| model.now()) + 7200;
    let error = session
        .submit(FIRST, &envelope().with_hold_until(until), None)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    fake.with(|model| {
        assert!(model.sent.is_empty() && model.held.is_empty());
        assert!(model.emails.is_empty(), "the staged message is removed");
    });
}

#[test]
fn a_delay_the_person_can_cancel_and_a_hold_until_a_time_do_not_mix() {
    let fake = Fake::start();
    offers_future_release(&fake, 86_400);
    fake.with(|model| model.config.max_delayed_send = 30);
    let mut session = connect(&fake);
    fake.clear_log();
    let until = fake.with(|model| model.now()) + 3600;
    let error = session
        .submit_delayed(FIRST, &envelope().with_hold_until(until), None, 30)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(
        fake.requests()
            .iter()
            .all(|request| !request.path.starts_with("/jmap/upload/"))
    );
}
