//! The automatic reply: `VacationResponse/get` and `VacationResponse/set`.

use fluxmail_engine::RemoteErrorKind;
use fluxmail_proto::{IdentityId, MailboxId, Vacation};
use serde_json::{Value, json};

use super::connect;
use super::fake::Fake;

const FROM: i64 = 1_700_000_000;
const UNTIL: i64 = 1_700_086_400;

fn away() -> Vacation {
    Vacation {
        enabled: true,
        subject: Some("Away".to_owned()),
        text: "Back on Monday.".to_owned(),
        html: Some("<p>Back on <b>Monday</b>.</p>".to_owned()),
        from: Some(FROM),
        until: Some(UNTIL),
        days: None,
        identity: None,
        seconds: None,
        fcc: None,
    }
}

fn vacation_calls(fake: &Fake) -> Vec<(String, Value)> {
    fake.api_requests()
        .iter()
        .flat_map(|request| request.calls())
        .filter(|(name, _)| name.starts_with("VacationResponse/"))
        .collect()
}

#[test]
fn an_account_with_a_vacation_response_offers_the_reply() {
    let fake = Fake::start();
    assert!(connect(&fake).features().vacation);
    fake.with(|model| model.config.vacation = false);
    assert!(!connect(&fake).features().vacation);
}

#[test]
fn a_reply_that_was_never_set_reads_as_off() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    assert_eq!(session.vacation().unwrap(), Vacation::default());
    let requests = fake.api_requests();
    assert_eq!(
        requests[0].body["using"][2],
        "urn:ietf:params:jmap:vacationresponse"
    );
}

#[test]
fn the_reply_is_written_to_the_singleton_and_read_back() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    session.set_vacation(&away()).unwrap();

    let stored = fake.with(|model| Value::Object(model.vacation.clone()));
    assert_eq!(
        stored,
        json!({
            "isEnabled": true,
            "fromDate": "2023-11-14T22:13:20Z",
            "toDate": "2023-11-15T22:13:20Z",
            "subject": "Away",
            "textBody": "Back on Monday.",
            "htmlBody": "<p>Back on <b>Monday</b>.</p>",
        })
    );
    let calls = vacation_calls(&fake);
    assert_eq!(calls[0].0, "VacationResponse/set");
    assert_eq!(calls[0].1["update"]["singleton"]["isEnabled"], true);
    assert_eq!(session.vacation().unwrap(), away());
}

#[test]
fn what_the_reply_leaves_out_is_cleared() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    session.set_vacation(&away()).unwrap();
    // A reply without a subject, dates, HTML or text, as the person turned
    // it off: every property is sent, so the old ones do not linger.
    session.set_vacation(&Vacation::default()).unwrap();

    let stored = fake.with(|model| Value::Object(model.vacation.clone()));
    assert_eq!(
        stored,
        json!({
            "isEnabled": false, "fromDate": null, "toDate": null,
            "subject": null, "textBody": null, "htmlBody": null,
        })
    );
    assert_eq!(session.vacation().unwrap(), Vacation::default());
}

#[test]
fn a_reply_the_server_cannot_express_is_refused_before_anything_is_sent() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    fake.clear_log();
    for vacation in [
        Vacation {
            days: Some(7),
            ..away()
        },
        Vacation {
            identity: Some(IdentityId::new(3)),
            ..away()
        },
        Vacation {
            seconds: Some(3_600),
            ..away()
        },
        Vacation {
            fcc: Some(MailboxId::new(1)),
            ..away()
        },
    ] {
        let error = session.set_vacation(&vacation).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unsupported, "{error:?}");
    }
    assert!(fake.requests().is_empty());

    // One day is the interval a JMAP server uses anyway.
    session
        .set_vacation(&Vacation {
            days: Some(1),
            ..away()
        })
        .unwrap();
}

#[test]
fn a_date_the_server_cannot_write_is_invalid_input() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    fake.clear_log();
    let error = session
        .set_vacation(&Vacation {
            until: Some(i64::MAX),
            ..away()
        })
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::InvalidInput, "{error:?}");
    assert!(fake.requests().is_empty());
}

#[test]
fn a_change_the_server_refuses_says_why() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    let error = session
        .set_vacation(&Vacation {
            from: Some(UNTIL),
            until: Some(FROM),
            ..away()
        })
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(
        error.message.contains("cannot change the automatic reply")
            && error.message.contains("toDate is before fromDate"),
        "{}",
        error.message
    );
    // Nothing was stored.
    assert_eq!(session.vacation().unwrap(), Vacation::default());
}

#[test]
fn an_account_without_the_capability_has_no_reply() {
    let fake = Fake::start();
    fake.with(|model| model.config.vacation = false);
    let mut session = connect(&fake);
    fake.clear_log();
    assert_eq!(
        session.vacation().unwrap_err().kind,
        RemoteErrorKind::Unsupported
    );
    assert_eq!(
        session.set_vacation(&away()).unwrap_err().kind,
        RemoteErrorKind::Unsupported
    );
    assert!(fake.requests().is_empty());
}
