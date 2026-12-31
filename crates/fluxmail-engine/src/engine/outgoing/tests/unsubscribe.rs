use fluxmail_proto::{
    Command, EmailAddress, Event, Failure, FailureKind, IdentityFields, MailboxRole, MessageId,
    MessageScope, Query, Response, SignaturePosition, UnsubscribeMethod,
};

use super::{Http, setup, start, start_with_verifier, until};
use crate::engine::Engine;
use crate::testing::{person, unseen};
use crate::{Clock, parse};

const ONE_CLICK: &[u8] = b"Subject: one-click\r\nList-Unsubscribe: <https://lists.example.org/u/abc>, <mailto:list@example.org?subject=remove>\r\nList-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n\r\nBody";
const ONE_CLICK_PAGE_ONLY: &[u8] = b"Subject: one-click page\r\nList-Unsubscribe: <https://lists.example.org/u/def>\r\nList-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n\r\nBody";
const MAILTO: &[u8] = b"Subject: mailto\r\nList-Unsubscribe: <mailto:leave%2Bme@example.org?subject=Stop%20now&body=please%0Aquickly>\r\n\r\nBody";
const PAGE: &[u8] =
    b"Subject: page\r\nList-Unsubscribe: <https://lists.example.org/page>\r\n\r\nBody";
const NOTHING: &[u8] = b"Subject: plain\r\n\r\nBody";

fn method_of(engine: &Engine, subject: &str) -> UnsubscribeMethod {
    let message = by_subject(engine, subject);
    match engine.query(Query::UnsubscribeMethod { message }).unwrap() {
        Response::UnsubscribeMethod(method) => method,
        response => panic!("unexpected response: {response:?}"),
    }
}

fn by_subject(engine: &Engine, subject: &str) -> MessageId {
    let Response::Messages(messages) = engine
        .query(Query::Messages {
            scope: MessageScope::Role(MailboxRole::Inbox),
            before: None,
            limit: 50,
        })
        .unwrap()
    else {
        panic!("not messages");
    };
    messages
        .into_iter()
        .find(|message| message.subject == subject)
        .unwrap_or_else(|| panic!("no message {subject}"))
        .id
}

#[test]
fn a_signed_one_click_list_is_named_one_click_and_the_rest_by_what_they_offer() {
    let (fixture, _, smtp) = setup();
    for raw in [ONE_CLICK, MAILTO, PAGE, NOTHING] {
        fixture.server.deliver_raw("INBOX", raw, unseen());
    }
    let http = Http::default();
    let (engine, _events) = start(&fixture, &smtp, http.clone());

    assert_eq!(method_of(&engine, "one-click"), UnsubscribeMethod::OneClick);
    assert_eq!(
        method_of(&engine, "mailto"),
        UnsubscribeMethod::Mailto {
            address: "leave+me@example.org".to_owned(),
            subject: Some("Stop now".to_owned()),
            body: Some("please\nquickly".to_owned()),
            cc: Vec::new(),
        }
    );
    assert_eq!(
        method_of(&engine, "page"),
        UnsubscribeMethod::Web {
            url: "https://lists.example.org/page".to_owned()
        }
    );
    assert_eq!(method_of(&engine, "plain"), UnsubscribeMethod::None);
    // Asking is not doing: nothing was posted or mailed.
    assert!(http.0.lock().unwrap().is_empty());
    assert!(smtp.0.lock().unwrap().sends.is_empty());
}

#[test]
fn a_one_click_list_whose_signature_does_not_cover_it_falls_back_to_what_else_it_offers() {
    let (fixture, _, smtp) = setup();
    for raw in [ONE_CLICK, ONE_CLICK_PAGE_ONLY] {
        fixture.server.deliver_raw("INBOX", raw, unseen());
    }
    let (engine, _events) = start_with_verifier(&fixture, &smtp, Http::default(), false);

    assert_eq!(
        method_of(&engine, "one-click"),
        UnsubscribeMethod::Mailto {
            address: "list@example.org".to_owned(),
            subject: Some("remove".to_owned()),
            body: None,
            cc: Vec::new(),
        }
    );
    // Only a page is left, and the command refuses to open it: the client does.
    assert_eq!(
        method_of(&engine, "one-click page"),
        UnsubscribeMethod::Web {
            url: "https://lists.example.org/u/def".to_owned()
        }
    );
    let message = by_subject(&engine, "one-click page");
    let refused = engine
        .execute(Command::Unsubscribe { message })
        .unwrap_err();
    assert_eq!(Failure::from(refused).kind, FailureKind::InvalidInput);
}

#[test]
fn a_verified_post_requires_the_confirmed_method() {
    let (fixture, _, smtp) = setup();
    fixture.server.deliver_raw("INBOX", ONE_CLICK, unseen());
    let http = Http::default();
    let (engine, events) = start(&fixture, &smtp, http.clone());
    let id = by_subject(&engine, "one-click");
    let mail = UnsubscribeMethod::Mailto {
        address: "list@example.org".into(),
        subject: Some("changed".into()),
        body: None,
        cc: vec![],
    };
    let error = engine
        .execute(Command::UnsubscribeConfirmed { id, method: mail })
        .unwrap_err();
    assert_eq!(
        Failure::from(error).kind,
        FailureKind::Unsubscribe(fluxmail_proto::UnsubscribeError::Changed)
    );
    assert!(http.0.lock().unwrap().is_empty());
    let requested = Event::UnsubscribeRequested {
        message: id,
        at: fixture.clock.now(),
    };
    assert!(!std::iter::from_fn(|| events.try_recv().ok()).any(|e| e == requested));
    engine
        .execute(Command::UnsubscribeConfirmed {
            id,
            method: method_of(&engine, "one-click"),
        })
        .unwrap();
    assert_eq!(*http.0.lock().unwrap(), ["https://lists.example.org/u/abc"]);
    assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|e| e == requested));
    assert!(smtp.0.lock().unwrap().sends.is_empty());
}

fn issue(title: &str, day: u8) -> String {
    format!(
        "From: News <News@example.org>\r\nSubject: {title}\r\nDate: {day} Dec 2023 12:00:00 +0000\r\nList-Id: <Weekly.Example.org>\r\nList-Unsubscribe: <https://lists.example.org/{title}>\r\nList-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n\r\nRead me."
    )
}

#[test]
fn a_successful_post_survives_cleanup_while_waiting_for_the_response() {
    use crate::{Storage, UnsubscribeHttp};
    use fluxmail_proto::UnsubscribeError;
    use std::sync::mpsc;

    struct Delayed {
        http: Http,
        posted: mpsc::Sender<()>,
        resume: async_channel::Receiver<()>,
    }
    impl UnsubscribeHttp for Delayed {
        fn allows_url(&self, url: &str) -> bool {
            self.http.allows_url(url)
        }

        fn post_one_click(&self, url: &str) -> Result<(), UnsubscribeError> {
            self.http.post_one_click(url)?;
            if url.ends_with("/current") {
                self.posted.send(()).unwrap();
                self.resume.recv_blocking().unwrap();
            }
            Ok(())
        }
    }

    let (fixture, _, smtp) = setup();
    fixture
        .server
        .deliver_raw("INBOX", issue("previous", 1).as_bytes(), unseen());
    fixture
        .server
        .deliver_raw("INBOX", issue("current", 2).as_bytes(), unseen());
    let http = Http::default();
    let (posted, reached) = mpsc::channel();
    let (release, resume) = async_channel::bounded(1);
    let delayed = Delayed {
        http: http.clone(),
        posted,
        resume,
    };
    let (engine, events) = start_with_verifier(&fixture, &smtp, delayed, true);
    let previous = by_subject(&engine, "previous");
    let current = by_subject(&engine, "current");
    let (key, _) = fixture
        .storage
        .subscription_target(current)
        .unwrap()
        .unwrap();
    let batch = |message| {
        engine.execute(Command::UnsubscribeListOnce {
            message,
            expected: key.clone(),
        })
    };
    std::thread::scope(|scope| {
        let post = scope.spawn(|| batch(current));
        let arrived = reached.recv_timeout(std::time::Duration::from_secs(5));
        if arrived.is_ok() {
            engine
                .shared
                .lock()
                .unwrap()
                .delete_messages(&[current])
                .unwrap();
        }
        release.send_blocking(()).unwrap();
        arrived.unwrap();
        post.join().unwrap().unwrap();
    });
    assert!(fixture.storage.subscription_requested(&key).unwrap());
    assert!(
        std::iter::from_fn(|| events.try_recv().ok()).any(
            |e| matches!(e, Event::UnsubscribeRequested { message, .. } if message == current)
        )
    );
    assert!(matches!(
        batch(previous),
        Err(crate::Error::Unsubscribe(UnsubscribeError::Changed))
    ));
    assert_eq!(
        *http.0.lock().unwrap(),
        ["https://lists.example.org/current"]
    );
    engine
        .execute(Command::UnsubscribeConfirmed {
            id: previous,
            method: UnsubscribeMethod::OneClick,
        })
        .unwrap();
    assert_eq!(
        *http.0.lock().unwrap(),
        [
            "https://lists.example.org/current",
            "https://lists.example.org/previous"
        ]
    );
}

#[test]
fn account_removal_revokes_an_in_flight_unsubscribe_even_if_its_id_is_reused() {
    let (fixture, id, smtp) = setup();
    fixture
        .server
        .deliver_raw("INBOX", issue("current", 2).as_bytes(), unseen());
    let (engine, _events) = start(&fixture, &smtp, Http::default());
    let claim = engine
        .claim_subscription(by_subject(&engine, "current"), None)
        .unwrap();
    assert!(claim.live());
    engine.execute(Command::RemoveAccount { id }).unwrap();
    assert!(!claim.live());
}

#[test]
fn batch_unsubscribe_skips_replaced_issues_and_other_windows_without_sending_twice() {
    use fluxmail_proto::{SubscriptionKey, UnsubscribeError};
    let (fixture, account, smtp) = setup();
    fixture
        .server
        .deliver_raw("INBOX", issue("previous", 1).as_bytes(), unseen());
    fixture
        .server
        .deliver_raw("INBOX", issue("current", 2).as_bytes(), unseen());
    let http = Http::default();
    let (engine, events) = start(&fixture, &smtp, http.clone());
    let previous = by_subject(&engine, "previous");
    let current = by_subject(&engine, "current");
    let group = SubscriptionKey {
        account,
        sender: "news@example.org".into(),
        list: "weekly.example.org".into(),
    };
    let run =
        |message, expected| engine.execute(Command::UnsubscribeListOnce { message, expected });
    let changed = |result: Result<(), crate::Error>| {
        assert!(
            matches!(
                result,
                Err(crate::Error::Unsubscribe(UnsubscribeError::Changed))
            ),
            "{result:?}"
        );
    };
    // No substituting the latest issue, even if it advertises the same method.
    changed(run(previous, group.clone()));
    changed(run(
        current,
        SubscriptionKey {
            sender: "another@example.org".into(),
            ..group.clone()
        },
    ));
    // A reader or another batch already verifying any issue claims the group.
    let active = engine.claim_subscription(previous, None).unwrap();
    changed(run(current, group.clone()));
    drop(active);
    assert!(http.0.lock().unwrap().is_empty());
    run(current, group.clone()).unwrap();
    changed(run(current, group.clone()));
    fixture
        .server
        .deliver_raw("INBOX", issue("later", 3).as_bytes(), unseen());
    super::sync(&engine, &events, account);
    let later = by_subject(&engine, "later");
    changed(run(later, group));
    assert_eq!(
        *http.0.lock().unwrap(),
        ["https://lists.example.org/current"]
    );
    // An explicit review and retry in the reader is still possible.
    engine
        .execute(Command::UnsubscribeConfirmed {
            id: later,
            method: UnsubscribeMethod::OneClick,
        })
        .unwrap();
    assert_eq!(
        *http.0.lock().unwrap(),
        [
            "https://lists.example.org/current",
            "https://lists.example.org/later"
        ]
    );
    assert!(smtp.0.lock().unwrap().sends.is_empty());
}

#[test]
fn blocked_post_needs_separate_consent_for_the_original_mail_alternative() {
    let (fixture, _, smtp) = setup();
    fixture.server.deliver_raw(
        "INBOX",
        b"Subject: blocked\r\nList-Unsubscribe: <https://lists.example.org/blocked>, <mailto:leave@example.org?cc=copy@example.org&subject=remove>\r\nList-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n\r\nBody",
        unseen(),
    );
    let http = Http::default();
    let (engine, events) = start(&fixture, &smtp, http.clone());
    let id = by_subject(&engine, "blocked");
    let failed = engine
        .execute(Command::UnsubscribeConfirmed {
            id,
            method: method_of(&engine, "blocked"),
        })
        .unwrap_err();
    assert_eq!(
        Failure::from(failed).kind,
        FailureKind::Unsubscribe(fluxmail_proto::UnsubscribeError::Blocked)
    );
    assert!(
        !std::iter::from_fn(|| events.try_recv().ok())
            .any(|e| matches!(e, Event::UnsubscribeRequested { .. }))
    );
    let Response::UnsubscribeMail(method) = engine
        .query(Query::UnsubscribeMail { message: id })
        .unwrap()
    else {
        panic!("missing mail alternative");
    };
    assert_eq!(
        engine.query(Query::Outbox).unwrap(),
        Response::Outbox(vec![])
    );
    assert!(smtp.0.lock().unwrap().sends.is_empty());
    engine
        .execute(Command::UnsubscribeConfirmed { id, method })
        .unwrap();
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let sends = smtp.0.lock().unwrap();
    let (envelope, wire) = sends.sends.first().unwrap();
    assert_eq!(
        envelope.recipients,
        ["leave@example.org", "copy@example.org"]
    );
    assert_eq!(parse::listing(wire).subject, "remove");
    assert_eq!(
        *http.0.lock().unwrap(),
        ["https://lists.example.org/blocked"]
    );
}

#[test]
fn a_confirmed_post_cannot_turn_into_mail_or_add_a_recipient() {
    let (fixture, _, smtp) = setup();
    fixture.server.deliver_raw("INBOX", ONE_CLICK, unseen());
    let http = Http::default();
    let (engine, _events) = start_with_verifier(&fixture, &smtp, http.clone(), false);
    let id = by_subject(&engine, "one-click");
    for method in [
        UnsubscribeMethod::OneClick,
        UnsubscribeMethod::Mailto {
            address: "list@example.org".into(),
            subject: Some("remove".into()),
            body: None,
            cc: vec!["extra@example.org".into()],
        },
    ] {
        let err = engine
            .execute(Command::UnsubscribeConfirmed { id, method })
            .unwrap_err();
        assert_eq!(
            Failure::from(err).kind,
            FailureKind::Unsubscribe(fluxmail_proto::UnsubscribeError::Changed)
        );
    }
    assert_eq!(
        engine.query(Query::Outbox).unwrap(),
        Response::Outbox(vec![])
    );
    assert!(http.0.lock().unwrap().is_empty());
    assert!(smtp.0.lock().unwrap().sends.is_empty());
}

#[test]
fn a_mailto_list_gets_its_mail_with_the_addresses_it_asks_to_copy_and_no_others() {
    let (fixture, _, smtp) = setup();
    fixture.server.deliver_raw(
        "INBOX",
        b"Subject: copies\r\nList-Unsubscribe: <mailto:list@example.org?cc=a%40example.com,%20b@example.com&CC=c@example.com&subject=remove&bcc=spy@example.net&to=other@example.net>\r\n\r\nBody",
        unseen(),
    );
    let (engine, events) = start(&fixture, &smtp, Http::default());

    // The method names the address the mail goes to and the addresses that
    // get a copy; `bcc` and `to` parameters are not offered.
    assert_eq!(
        method_of(&engine, "copies"),
        UnsubscribeMethod::Mailto {
            address: "list@example.org".to_owned(),
            subject: Some("remove".to_owned()),
            body: None,
            cc: vec![
                "a@example.com".to_owned(),
                "b@example.com".to_owned(),
                "c@example.com".to_owned(),
            ],
        }
    );
    let message = by_subject(&engine, "copies");
    engine
        .execute(Command::UnsubscribeConfirmed {
            id: message,
            method: method_of(&engine, "copies"),
        })
        .unwrap();
    until(&events, |event| matches!(event, Event::MessageSent { .. }));

    let sends = smtp.0.lock().unwrap();
    let (envelope, wire) = sends.sends.first().unwrap();
    assert_eq!(
        envelope.recipients,
        [
            "list@example.org",
            "a@example.com",
            "b@example.com",
            "c@example.com"
        ]
    );
    let body = parse::body(message, wire);
    assert_eq!(
        body.cc,
        [
            person(None, "a@example.com"),
            person(None, "b@example.com"),
            person(None, "c@example.com")
        ]
    );
    assert!(body.bcc.is_empty());
    let text = String::from_utf8_lossy(wire);
    assert!(!text.contains("spy@example.net"), "{text}");
    assert!(!text.contains("other@example.net"), "{text}");
    assert_eq!(parse::listing(wire).subject, "remove");
}

#[test]
fn a_mailto_list_gets_the_subject_and_body_its_link_asks_for_decoded_as_rfc_6068_says() {
    let (fixture, _, smtp) = setup();
    // Percent-encoded UTF-8, CRLF line breaks, a literal plus (not a space)
    // and a second `?` inside the value; header names in any case.
    fixture.server.deliver_raw(
        "INBOX",
        b"Subject: encoded\r\nList-Unsubscribe: <MAILTO:list@example.org?SUBJECT=Abmelden%20%C3%BCber%20a+b&Body=Line%20one%0D%0ALine%20two?%0D%0A>\r\n\r\nBody",
        unseen(),
    );
    let (engine, events) = start(&fixture, &smtp, Http::default());

    let message = by_subject(&engine, "encoded");
    engine.execute(Command::Unsubscribe { message }).unwrap();
    until(&events, |event| matches!(event, Event::MessageSent { .. }));

    let sends = smtp.0.lock().unwrap();
    let (envelope, wire) = sends.sends.first().unwrap();
    assert_eq!(envelope.recipients, ["list@example.org"]);
    assert_eq!(parse::listing(wire).subject, "Abmelden über a+b");
    let text = parse::body(message, wire).text.unwrap();
    assert_eq!(text.trim_end(), "Line one\r\nLine two?");
}

#[test]
fn a_mailto_list_is_left_as_the_address_it_writes_to() {
    let (fixture, account, smtp) = setup();
    fixture.server.deliver_raw(
        "INBOX",
        b"To: Shop@example.com\r\nSubject: offers\r\nList-Unsubscribe: <mailto:leave@example.org>\r\n\r\nBody",
        unseen(),
    );
    let (engine, events) = start(&fixture, &smtp, Http::default());
    engine
        .execute(Command::AddIdentity {
            account,
            fields: IdentityFields {
                name: "Shop".into(),
                address: EmailAddress::parse("shop@example.com").unwrap(),
                reply_to: None,
                signature: String::new(),
                signature_html: None,
                is_default: false,
                signature_position: SignaturePosition::default(),
            },
        })
        .unwrap();

    let message = by_subject(&engine, "offers");
    engine.execute(Command::Unsubscribe { message }).unwrap();
    until(&events, |event| matches!(event, Event::MessageSent { .. }));

    let sends = smtp.0.lock().unwrap();
    let (envelope, wire) = sends.sends.first().unwrap();
    assert_eq!(envelope.from, "shop@example.com");
    assert_eq!(
        parse::listing(wire).from.unwrap().address,
        "shop@example.com"
    );
}

#[test]
fn a_mailto_list_with_an_invalid_copy_address_is_refused_and_nothing_is_sent() {
    let (fixture, _, smtp) = setup();
    fixture.server.deliver_raw(
        "INBOX",
        b"Subject: bad copy\r\nList-Unsubscribe: <mailto:list@example.org?cc=not-an-address>\r\n\r\nBody",
        unseen(),
    );
    let (engine, _events) = start(&fixture, &smtp, Http::default());
    let message = by_subject(&engine, "bad copy");
    let refused = engine
        .execute(Command::Unsubscribe { message })
        .unwrap_err();
    assert_eq!(Failure::from(refused).kind, FailureKind::InvalidInput);
    assert!(smtp.0.lock().unwrap().sends.is_empty());
    assert!(
        engine
            .query(Query::Outbox)
            .is_ok_and(|outbox| outbox == Response::Outbox(Vec::new()))
    );
}
