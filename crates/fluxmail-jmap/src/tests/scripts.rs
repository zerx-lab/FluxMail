//! The account's Sieve scripts as the engine's script commands see them: a
//! ManageSieve-shaped session over `SieveScript/get`, `/set` and `/validate`
//! (RFC 9661).

use fluxmail_engine::{RemoteErrorKind, SieveSession};
use serde_json::Value;

use super::connect;
use super::fake::Fake;

const KEEP: &str = "keep;\r\n";

fn scripts(fake: &Fake) -> Box<dyn SieveSession> {
    connect(fake).sieve().expect("the account has scripts")
}

fn sieve_calls(fake: &Fake) -> Vec<(String, Value)> {
    fake.api_requests()
        .iter()
        .flat_map(|request| request.calls())
        .filter(|(name, _)| name.starts_with("SieveScript/") && name != "SieveScript/get")
        .collect()
}

fn names(session: &mut dyn SieveSession) -> Vec<(String, bool)> {
    session.list().unwrap()
}

#[test]
fn the_scripts_are_listed_with_the_active_one_marked_and_read_by_name() {
    let fake = Fake::start();
    fake.with(|model| {
        model.add_script(
            "filters",
            "require \"fileinto\";\r\nfileinto \"Old\";\r\n",
            true,
        );
        model.add_script("spare", KEEP, false);
    });
    let mut session = scripts(&fake);

    assert_eq!(
        names(&mut *session),
        [("filters".to_owned(), true), ("spare".to_owned(), false)]
    );
    assert_eq!(
        session.get("filters").unwrap(),
        "require \"fileinto\";\r\nfileinto \"Old\";\r\n"
    );
    let missing = session.get("nothing").unwrap_err();
    assert_eq!(missing.kind, RemoteErrorKind::Protocol);
    assert!(missing.message.contains("nothing"), "{}", missing.message);
}

#[test]
fn what_the_server_offers_is_what_the_session_reports() {
    let fake = Fake::start();
    fake.with(|model| {
        model.config.sieve_extensions.push("enotify");
        model.config.notification_methods = vec!["mailto"];
        model.config.max_redirects = Some(3);
    });
    let session = scripts(&fake);
    let capabilities = session.capabilities();
    assert!(capabilities.supports("fileinto"));
    assert!(capabilities.supports("MAILBOXID"));
    assert!(!capabilities.supports("regex"));
    assert!(capabilities.notifies("mailto"));
    assert!(!capabilities.notifies("xmpp"));
    assert_eq!(capabilities.max_redirects, Some(3));
}

#[test]
fn a_put_creates_the_script_then_changes_it_and_never_turns_it_on() {
    let fake = Fake::start();
    let mut session = scripts(&fake);
    fake.clear_log();

    assert!(session.put("fresh", KEEP).unwrap().is_empty());
    assert_eq!(
        fake.with(|model| model.script_text("fresh")),
        Some(KEEP.to_owned())
    );
    assert_eq!(fake.with(|model| model.active_script()), None);

    let changed = "discard;\r\n";
    session.put("fresh", changed).unwrap();
    assert_eq!(
        fake.with(|model| model.script_text("fresh")),
        Some(changed.to_owned())
    );
    assert_eq!(names(&mut *session), [("fresh".to_owned(), false)]);

    let calls = sieve_calls(&fake);
    let kinds: Vec<&str> = calls.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(kinds, ["SieveScript/set", "SieveScript/set"]);
    assert_eq!(calls[0].1["create"]["script"]["name"], "fresh");
    assert!(calls[0].1.get("onSuccessActivateScript").is_none());
    assert!(calls[1].1["update"].is_object());
    assert!(calls[1].1["update"]["sc1"]["name"].is_null());
}

#[test]
fn a_script_the_server_refuses_says_why_and_is_not_stored() {
    let fake = Fake::start();
    let mut session = scripts(&fake);
    let bad = "require [\"regex\"];\r\nkeep;\r\n";

    let checked = session.check(bad).unwrap_err();
    assert_eq!(checked.kind, RemoteErrorKind::InvalidInput);
    assert!(
        checked.message.contains("unsupported extension regex"),
        "{}",
        checked.message
    );
    assert!(session.check(KEEP).unwrap().is_empty());

    let put = session.put("bad", bad).unwrap_err();
    assert_eq!(put.kind, RemoteErrorKind::InvalidInput);
    assert!(put.message.contains("regex"), "{}", put.message);
    assert!(
        put.message.contains("cannot store the Sieve script"),
        "{}",
        put.message
    );
    assert!(names(&mut *session).is_empty());
}

#[test]
fn a_server_without_validate_says_so() {
    let fake = Fake::start();
    fake.with(|model| model.config.sieve_validate = false);
    let mut session = scripts(&fake);
    let error = session.check(KEEP).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    assert!(error.message.contains("validate"), "{}", error.message);
}

#[test]
fn a_script_over_the_limit_is_refused_by_the_space_check_and_by_the_server() {
    let fake = Fake::start();
    fake.with(|model| model.config.max_script_size = Some(10));
    let mut session = scripts(&fake);

    assert!(session.have_space("small", 10).is_ok());
    let error = session.have_space("big", 11).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::OverQuota);
    assert!(error.message.contains("10"), "{}", error.message);

    let stored = session
        .put("big", "require [\"fileinto\"];\r\nkeep;\r\n")
        .unwrap_err();
    assert_eq!(stored.kind, RemoteErrorKind::OverQuota);
    assert!(names(&mut *session).is_empty());
}

#[test]
fn activating_switches_the_one_active_script_and_none_turns_them_all_off() {
    let fake = Fake::start();
    fake.with(|model| {
        model.add_script("one", KEEP, true);
        model.add_script("two", KEEP, false);
    });
    let mut session = scripts(&fake);
    fake.clear_log();

    session.activate(Some("two")).unwrap();
    assert_eq!(
        names(&mut *session),
        [("one".to_owned(), false), ("two".to_owned(), true)]
    );
    // It is on already: nothing to ask.
    fake.clear_log();
    session.activate(Some("two")).unwrap();
    assert!(sieve_calls(&fake).is_empty());

    session.activate(None).unwrap();
    assert_eq!(fake.with(|model| model.active_script()), None);
    assert_eq!(
        session.activate(Some("three")).unwrap_err().kind,
        RemoteErrorKind::Protocol
    );
}

#[test]
fn a_script_is_renamed_in_place_and_the_active_one_cannot_be_deleted() {
    let fake = Fake::start();
    fake.with(|model| {
        model.add_script("one", KEEP, true);
        model.add_script("two", KEEP, false);
    });
    let mut session = scripts(&fake);

    session.rename("one", "first").unwrap();
    assert_eq!(
        fake.with(|model| model.active_script()),
        Some("first".to_owned())
    );
    let taken = session.rename("two", "first").unwrap_err();
    assert_eq!(taken.kind, RemoteErrorKind::Protocol);
    assert!(taken.message.contains("alreadyExists"), "{}", taken.message);
    assert_eq!(
        session.rename("missing", "other").unwrap_err().kind,
        RemoteErrorKind::Protocol
    );

    let active = session.delete("first").unwrap_err();
    assert_eq!(active.kind, RemoteErrorKind::Protocol);
    assert!(
        active.message.contains("sieveIsActive"),
        "{}",
        active.message
    );
    session.delete("two").unwrap();
    assert_eq!(names(&mut *session), [("first".to_owned(), true)]);
    assert_eq!(
        session.delete("two").unwrap_err().kind,
        RemoteErrorKind::Protocol
    );
}

#[test]
fn an_account_without_sieve_has_no_scripts() {
    let fake = Fake::start();
    fake.with(|model| model.config.sieve = false);
    fake.clear_log();
    let error = connect(&fake).sieve().err().expect("no scripts");
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
}
