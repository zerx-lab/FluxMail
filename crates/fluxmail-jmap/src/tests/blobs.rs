//! Raw messages, attachments by blob, and storing a message.

use fluxmail_engine::RemoteErrorKind;
use fluxmail_proto::MessageFlags;

use super::fake::Fake;
use super::{connect, inbox, seed};

const RAW: &[u8] =
    b"From: ada@example.com\r\nTo: bob@example.org\r\nSubject: Hello\r\nMessage-ID: <x1@client.test>\r\n\r\nHi Bob";

fn downloads(fake: &Fake) -> Vec<super::fake::Logged> {
    fake.requests()
        .into_iter()
        .filter(|r| r.path.starts_with("/jmap/download/"))
        .collect()
}

#[test]
fn a_listed_message_is_downloaded_without_asking_for_its_blob() {
    let fake = Fake::start();
    let ids = seed(&fake, 2);
    let mut session = connect(&fake);
    session.changes(&inbox(&fake), None, 10).unwrap();
    fake.clear_log();

    let raw = session.fetch_raw(&ids[0]).unwrap().unwrap();
    let blob = fake.with(|model| model.email(&ids[0]).blob.clone());
    assert_eq!(raw, fake.with(|model| model.blobs[&blob].clone()));
    let requests = fake.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].path,
        format!("/jmap/download/A1/{blob}/message.eml")
    );
    assert_eq!(requests[0].query, "type=message%2Frfc822");
}

#[test]
fn an_unlisted_message_costs_one_lookup_and_is_remembered() {
    let fake = Fake::start();
    let ids = seed(&fake, 1);
    let mut session = connect(&fake);
    fake.clear_log();
    assert!(session.fetch_raw(&ids[0]).unwrap().is_some());
    assert_eq!(fake.api_requests().len(), 1);
    assert_eq!(downloads(&fake).len(), 1);
    assert_eq!(fake.requests().len(), 2);

    fake.clear_log();
    assert!(session.fetch_raw(&ids[0]).unwrap().is_some());
    assert_eq!(fake.requests().len(), 1);
}

#[test]
fn a_message_the_server_does_not_have_is_none_without_a_download() {
    let fake = Fake::start();
    seed(&fake, 1);
    let mut session = connect(&fake);
    fake.clear_log();
    assert_eq!(session.fetch_raw("nope").unwrap(), None);
    assert!(downloads(&fake).is_empty());
}

#[test]
fn a_blob_that_changed_is_looked_up_again() {
    let fake = Fake::start();
    let ids = seed(&fake, 1);
    let mut session = connect(&fake);
    session.changes(&inbox(&fake), None, 10).unwrap();
    fake.with(|model| {
        let old = model.email(&ids[0]).blob.clone();
        model.blobs.remove(&old);
        model.blobs.insert("b-new".into(), b"rewritten".to_vec());
        model.edit(&ids[0], |email| "b-new".clone_into(&mut email.blob));
    });
    assert_eq!(
        session.fetch_raw(&ids[0]).unwrap().as_deref(),
        Some(&b"rewritten"[..])
    );
}

#[test]
fn a_message_that_vanished_with_its_blob_is_none() {
    let fake = Fake::start();
    let ids = seed(&fake, 1);
    let mut session = connect(&fake);
    session.changes(&inbox(&fake), None, 10).unwrap();
    fake.with(|model| {
        let blob = model.email(&ids[0]).blob.clone();
        model.blobs.remove(&blob);
        model.remove(&ids[0]);
    });
    assert_eq!(session.fetch_raw(&ids[0]).unwrap(), None);
}

#[test]
fn an_attachment_is_a_blob_named_by_its_part_id() {
    let fake = Fake::start();
    seed(&fake, 1);
    fake.with(|model| drop(model.blobs.insert("att1".into(), b"%PDF-1.7".to_vec())));
    let mut session = connect(&fake);
    fake.clear_log();
    assert_eq!(
        session
            .fetch_part("any-message", "att1")
            .unwrap()
            .as_deref(),
        Some(&b"%PDF-1.7"[..])
    );
    assert_eq!(session.fetch_part("any-message", "nope").unwrap(), None);
    let requests = fake.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].path, "/jmap/download/A1/att1/attachment");
    assert_eq!(requests[0].query, "type=application%2Foctet-stream");
}

#[test]
fn appending_uploads_then_imports_with_the_flags() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    fake.clear_log();
    let flags = MessageFlags {
        seen: true,
        ..MessageFlags::default()
    };
    let id = session.append(&inbox(&fake), RAW, flags, None).unwrap();

    let requests = fake.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/jmap/upload/A1/");
    assert_eq!(requests[0].content_type.as_deref(), Some("message/rfc822"));
    assert_eq!(requests[0].length, RAW.len());
    assert_eq!(requests[1].methods(), ["Email/import"]);

    fake.with(|model| {
        let email = model.email(&id);
        assert_eq!(model.ids_in("Inbox"), std::slice::from_ref(&id));
        assert_eq!(email.subject, "Hello");
        assert_eq!(email.keywords.iter().collect::<Vec<_>>(), ["$seen"]);
        assert_eq!(model.blobs[&email.blob], RAW);
    });
    // It reads back like any other message.
    let delta = session.changes(&inbox(&fake), None, 10).unwrap();
    assert_eq!(delta.upserted[0].id, id);
    assert!(delta.upserted[0].flags.seen);
}

#[test]
fn appending_the_same_message_again_finds_the_copy_that_is_there() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    let first = session
        .append(&inbox(&fake), RAW, MessageFlags::default(), None)
        .unwrap();
    let second = session
        .append(&inbox(&fake), RAW, MessageFlags::default(), None)
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(fake.with(|model| model.emails.len()), 1);
}

#[test]
fn a_message_too_large_for_the_server_is_refused_before_uploading() {
    let fake = Fake::start();
    fake.with(|model| model.config.max_upload = 10);
    let mut session = connect(&fake);
    fake.clear_log();
    let error = session
        .append(&inbox(&fake), RAW, MessageFlags::default(), None)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(fake.requests().is_empty());
}

#[test]
fn appending_to_a_folder_that_is_gone_is_a_protocol_error() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    let error = session
        .append("no-such-folder", RAW, MessageFlags::default(), None)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(
        error.message.contains("invalidProperties"),
        "{}",
        error.message
    );
}
