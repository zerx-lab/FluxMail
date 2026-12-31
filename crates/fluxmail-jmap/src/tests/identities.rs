//! The account's identities: what the engine imports and keeps in step
//! (`Identity/get`, `Identity/changes`), and sending as one of them by id.

use fluxmail_engine::{Envelope, RemoteErrorKind, ServerIdentity};

use super::connect;
use super::fake::{Fake, USER};

const RAW: &[u8] =
    b"From: Ada <ada@example.com>\r\nTo: bob@example.org\r\nSubject: Hi\r\nMessage-ID: <i1@client.test>\r\n\r\nHello Bob";

fn addresses(identities: &[ServerIdentity]) -> Vec<(&str, &str)> {
    identities
        .iter()
        .map(|identity| (identity.remote_id.as_str(), identity.address.as_str()))
        .collect()
}

fn calls(fake: &Fake) -> Vec<Vec<String>> {
    fake.api_requests()
        .iter()
        .map(|request| request.methods())
        .collect()
}

#[test]
fn identities_come_as_the_engine_keeps_them() {
    let fake = Fake::start();
    fake.with(|model| {
        model.add_identity("i2", "alias@example.com");
        model.edit_identity("i2", |identity| {
            identity.name = "Ada Alias".to_owned();
            identity.reply_to = Some("replies@example.org".to_owned());
            identity.text_signature = "-- \nAda".to_owned();
            identity.html_signature = "<b>Ada</b>".to_owned();
        });
        // Not a mailbox: the engine cannot send as it.
        model.add_identity("i3", "*@example.net");
    });
    let mut session = connect(&fake);
    let identities = session.server_identities().unwrap();

    assert_eq!(
        addresses(&identities),
        [("i1", USER), ("i2", "alias@example.com")]
    );
    assert_eq!(identities[0].name, "Ada");
    assert_eq!(identities[0].reply_to, None);
    assert_eq!(identities[0].signature_html, None);
    let alias = &identities[1];
    assert_eq!(alias.name, "Ada Alias");
    assert_eq!(
        alias.reply_to.as_ref().map(|address| address.as_str()),
        Some("replies@example.org")
    );
    assert_eq!(alias.signature, "-- \nAda");
    assert_eq!(alias.signature_html.as_deref(), Some("<b>Ada</b>"));
    // JMAP has no default: the engine keeps the one the account has.
    assert!(identities.iter().all(|identity| !identity.is_default));
}

#[test]
fn a_later_look_fetches_only_what_changed() {
    let fake = Fake::start();
    fake.with(|model| model.add_identity("i2", "alias@example.com"));
    let mut session = connect(&fake);
    session.server_identities().unwrap();
    fake.clear_log();

    fake.with(|model| {
        model.edit_identity("i2", |identity| identity.name = "Renamed".to_owned());
        model.add_identity("i4", "new@example.com");
        model.remove_identity("i1");
    });
    let identities = session.server_identities().unwrap();
    assert_eq!(
        addresses(&identities),
        [("i2", "alias@example.com"), ("i4", "new@example.com")]
    );
    assert_eq!(identities[0].name, "Renamed");

    // One request: what changed, and the gets of the changed ids by
    // back-reference; never everything again.
    assert_eq!(
        calls(&fake),
        [["Identity/changes", "Identity/get", "Identity/get"]]
    );
    let request = &fake.api_requests()[0];
    for (_, args) in &request.calls()[1..] {
        assert!(args["ids"].is_null() && args["#ids"].is_object(), "{args}");
    }
}

#[test]
fn an_unchanged_account_is_one_cheap_request() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    let first = session.server_identities().unwrap();
    fake.clear_log();
    let second = session.server_identities().unwrap();
    assert_eq!(first, second);
    assert_eq!(calls(&fake).len(), 1);
}

#[test]
fn a_server_that_cannot_say_what_changed_is_asked_for_everything() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    session.server_identities().unwrap();
    fake.with(|model| {
        model.add_identity("i2", "alias@example.com");
        model.forget_history();
    });
    fake.clear_log();

    let identities = session.server_identities().unwrap();
    assert_eq!(
        addresses(&identities),
        [("i1", USER), ("i2", "alias@example.com")]
    );
    let calls = calls(&fake);
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(calls[0][0], "Identity/changes");
    assert_eq!(calls[1], ["Identity/get"]);
    let asked = fake.api_requests();
    assert!(asked[1].calls()[0].1["ids"].is_null());
}

#[test]
fn a_server_that_cannot_send_has_no_identities_to_import() {
    let fake = Fake::start();
    fake.with(|model| model.config.submission = false);
    let mut session = connect(&fake);
    fake.clear_log();
    let error = session.server_identities().unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    assert!(fake.requests().is_empty());
}

#[test]
fn the_identity_the_engine_names_sends_the_message() {
    let fake = Fake::start();
    // The address alone would pick i1; the engine's choice wins.
    fake.with(|model| model.add_identity("i2", "*@example.com"));
    let mut session = connect(&fake);
    let envelope = Envelope::new(USER, vec!["bob@example.org".to_owned()]).with_identity("i2");
    session.submit(RAW, &envelope, None).unwrap();
    let request = fake.api_requests().pop().unwrap();
    let (name, args) = request
        .calls()
        .into_iter()
        .find(|(name, _)| name == "EmailSubmission/set")
        .unwrap();
    assert_eq!(name, "EmailSubmission/set");
    assert_eq!(args["create"]["s"]["identityId"], "i2");
}

#[test]
fn a_named_identity_that_changed_on_another_device_cannot_send_as_its_old_address() {
    let fake = Fake::start();
    let sent = fake.with(|model| {
        model.config.max_delayed_send = 120;
        model.add_identity("fallback", "*@example.com");
        model.mailbox("Sent")
    });
    let mut session = connect(&fake);
    let envelope = Envelope::new(USER, vec!["bob@example.org".to_owned()]).with_identity("i1");
    session.submit(RAW, &envelope, None).unwrap();
    // The old identity is still cached, and a wildcard covers the
    // address. Neither authorizes the selected id for this address.
    fake.with(|model| {
        model.edit_identity("i1", |identity| identity.email = "other@example.com".into());
    });
    fake.clear_log();
    for error in [
        session.submit(RAW, &envelope, None).unwrap_err(),
        session
            .submit_delayed(RAW, &envelope, Some(&sent), 120)
            .unwrap_err(),
    ] {
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains(USER), "{}", error.message);
        assert!(error.message.contains("i1"), "{}", error.message);
    }
    assert!(
        fake.requests()
            .iter()
            .all(|request| !request.path.starts_with("/jmap/upload/"))
    );
    fake.with(|model| {
        assert_eq!(model.sent.len(), 1);
        assert!(model.emails.is_empty());
    });
}

#[test]
fn explicit_aliases_and_wildcards_use_the_same_address_matching_as_implicit_ones() {
    let fake = Fake::start();
    fake.with(|model| {
        model.add_identity("alias", "Ada+Team@xn--bcher-kva.example");
        model.add_identity("domain", "*@xn--bcher-kva.example");
    });
    let mut session = connect(&fake);
    for (id, address) in [
        ("alias", "ada+team@xn--bcher-kva.example"),
        ("domain", "other@XN--BCHER-KVA.EXAMPLE"),
    ] {
        let envelope = Envelope::new(address, vec!["bob@example.org".to_owned()]).with_identity(id);
        session.submit(RAW, &envelope, None).unwrap();
    }
    let outside = Envelope::new(USER, vec!["bob@example.org".to_owned()]).with_identity("domain");
    let error = session.submit(RAW, &outside, None).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    fake.with(|model| assert_eq!(model.sent.len(), 2));
}

#[test]
fn an_identity_the_account_does_not_have_is_refused_before_anything_is_stored() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    fake.clear_log();
    let envelope = Envelope::new(USER, vec!["bob@example.org".to_owned()]).with_identity("i9");
    let error = session.submit(RAW, &envelope, None).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("i9"), "{}", error.message);
    assert!(
        fake.requests()
            .iter()
            .all(|request| !request.path.starts_with("/jmap/upload/"))
    );
    fake.with(|model| assert!(model.sent.is_empty() && model.emails.is_empty()));
}

#[test]
fn a_changed_identity_is_not_sent_as_from_a_stale_list() {
    let fake = Fake::start();
    fake.with(|model| model.add_identity("i2", "alias@example.com"));
    let mut session = connect(&fake);
    let as_alias = Envelope::new("alias@example.com", vec!["bob@example.org".to_owned()]);
    session.submit(RAW, &as_alias, None).unwrap();
    session.server_identities().unwrap();

    fake.with(|model| {
        model.edit_identity("i2", |identity| {
            identity.email = "moved@example.com".to_owned();
        });
    });
    // Seeing the change is what makes sending look at the identities again.
    session.server_identities().unwrap();
    let error = session.submit(RAW, &as_alias, None).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(
        error.message.contains("alias@example.com"),
        "{}",
        error.message
    );
    let as_moved = Envelope::new("moved@example.com", vec!["bob@example.org".to_owned()]);
    session.submit(RAW, &as_moved, None).unwrap();
}

fn edited(remote_id: Option<&str>) -> fluxmail_proto::Identity {
    fluxmail_proto::Identity {
        id: fluxmail_proto::IdentityId::new(1),
        account: fluxmail_proto::AccountId::new(1),
        name: "Ada Lovelace".to_owned(),
        address: fluxmail_proto::EmailAddress::parse(USER).unwrap(),
        reply_to: Some(fluxmail_proto::EmailAddress::parse("replies@example.org").unwrap()),
        signature: "-- Ada".to_owned(),
        signature_html: Some("<b>Ada</b>".to_owned()),
        is_default: true,
        remote_id: remote_id.map(str::to_owned),
        signature_position: fluxmail_proto::SignaturePosition::Below,
    }
}

#[test]
fn an_edited_identity_is_written_to_the_server_and_listed_as_edited() {
    let fake = Fake::start();
    // A bcc the engine does not model must survive the edit.
    fake.with(|model| {
        model.edit_identity("i1", |identity| {
            identity.bcc = Some("audit@example.com".to_owned());
        });
    });
    let mut session = connect(&fake);
    session.server_identities().unwrap();
    fake.clear_log();
    session.update_identity(&edited(Some("i1"))).unwrap();

    assert_eq!(calls(&fake), [["Identity/set"]]);
    fake.with(|model| {
        let identity = &model.identities["i1"];
        assert_eq!(identity.name, "Ada Lovelace");
        assert_eq!(identity.reply_to.as_deref(), Some("replies@example.org"));
        assert_eq!(identity.text_signature, "-- Ada");
        assert_eq!(identity.html_signature, "<b>Ada</b>");
        assert_eq!(identity.bcc.as_deref(), Some("audit@example.com"));
    });
    let listed = session.server_identities().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "Ada Lovelace");
    assert_eq!(
        listed[0].reply_to.as_ref().map(|address| address.as_str()),
        Some("replies@example.org")
    );
    assert_eq!(listed[0].signature, "-- Ada");
    assert_eq!(listed[0].signature_html.as_deref(), Some("<b>Ada</b>"));
}

#[test]
fn removing_the_reply_to_and_the_html_signature_clears_them_on_the_server() {
    let fake = Fake::start();
    fake.with(|model| {
        model.edit_identity("i1", |identity| {
            identity.reply_to = Some("old@example.org".to_owned());
            identity.html_signature = "<i>old</i>".to_owned();
        });
    });
    let mut session = connect(&fake);
    let plain = fluxmail_proto::Identity {
        reply_to: None,
        signature_html: None,
        ..edited(Some("i1"))
    };
    session.update_identity(&plain).unwrap();
    fake.with(|model| {
        let identity = &model.identities["i1"];
        assert_eq!(identity.reply_to, None);
        assert_eq!(identity.html_signature, "");
        assert_eq!(identity.text_signature, "-- Ada");
    });
}

#[test]
fn an_identity_the_server_does_not_keep_is_refused_without_a_request() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    fake.clear_log();
    let error = session.update_identity(&edited(None)).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    assert!(fake.requests().is_empty());
}

#[test]
fn a_refused_or_vanished_identity_reports_what_the_server_said() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    let gone = session.update_identity(&edited(Some("i9"))).unwrap_err();
    assert_eq!(gone.kind, RemoteErrorKind::Protocol);
    assert!(gone.message.contains("notFound"), "{}", gone.message);

    fake.with(|model| model.config.refuse_identity_set = Some("forbidden"));
    let refused = session.update_identity(&edited(Some("i1"))).unwrap_err();
    assert_eq!(refused.kind, RemoteErrorKind::Denied);
    assert!(refused.message.contains("forbidden"), "{}", refused.message);
    fake.with(|model| assert_eq!(model.identities["i1"].name, "Ada"));
}

fn new_identity(address: &str) -> fluxmail_proto::IdentityFields {
    fluxmail_proto::IdentityFields {
        name: "Support".to_owned(),
        address: fluxmail_proto::EmailAddress::parse(address).unwrap(),
        reply_to: Some(fluxmail_proto::EmailAddress::parse("replies@example.org").unwrap()),
        signature: "-- Support".to_owned(),
        signature_html: Some("<b>Support</b>".to_owned()),
        is_default: false,
        signature_position: fluxmail_proto::SignaturePosition::default(),
    }
}

#[test]
fn an_identity_is_made_on_the_server_and_listed_with_the_others() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    assert_eq!(session.server_identities().unwrap().len(), 1);
    fake.clear_log();

    let id = session
        .create_identity(&new_identity("support@example.com"))
        .unwrap();

    assert_eq!(calls(&fake), [["Identity/set"]]);
    let made = fake.with(|model| model.identities[&id].clone());
    assert_eq!(made.email, "support@example.com");
    assert_eq!(made.name, "Support");
    assert_eq!(made.reply_to.as_deref(), Some("replies@example.org"));
    assert_eq!(made.text_signature, "-- Support");
    assert_eq!(made.html_signature, "<b>Support</b>");
    // The next look fetches just the new one.
    let identities = session.server_identities().unwrap();
    assert_eq!(
        addresses(&identities),
        [("i1", USER), (id.as_str(), "support@example.com")]
    );
}

#[test]
fn a_refused_identity_reports_what_the_server_said() {
    let fake = Fake::start();
    fake.with(|model| model.config.refuse_identity_create = Some("forbiddenFrom"));
    let mut session = connect(&fake);

    let error = session
        .create_identity(&new_identity("boss@other.example"))
        .unwrap_err();

    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("forbiddenFrom"), "{}", error.message);
    assert!(
        error.message.contains("boss@other.example"),
        "{}",
        error.message
    );
    assert_eq!(fake.with(|model| model.identities.len()), 1);
}

#[test]
fn an_identity_made_here_is_deleted_and_one_the_server_keeps_is_not() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    let id = session
        .create_identity(&new_identity("support@example.com"))
        .unwrap();

    session.destroy_identity(&id).unwrap();
    assert_eq!(fake.with(|model| model.identities.len()), 1);
    assert_eq!(session.server_identities().unwrap().len(), 1);
    // Gone already: nothing left to delete.
    session.destroy_identity(&id).unwrap();

    let kept = session.destroy_identity("i1").unwrap_err();
    assert_eq!(kept.kind, RemoteErrorKind::Denied);
    assert!(kept.message.contains("forbidden"), "{}", kept.message);
    assert_eq!(fake.with(|model| model.identities.len()), 1);
}

#[test]
fn an_account_that_cannot_send_makes_and_deletes_no_identity() {
    let fake = Fake::start();
    fake.with(|model| model.config.submission = false);
    let mut session = connect(&fake);
    fake.clear_log();

    let made = session
        .create_identity(&new_identity("support@example.com"))
        .unwrap_err();
    let deleted = session.destroy_identity("i1").unwrap_err();

    assert_eq!(made.kind, RemoteErrorKind::Unsupported);
    assert_eq!(deleted.kind, RemoteErrorKind::Unsupported);
    assert!(fake.requests().is_empty());
}
