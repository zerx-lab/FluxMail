//! Raw messages, attachments by blob, and storing a message.

use fluxmail_engine::RemoteErrorKind;
use fluxmail_proto::{InvitationMethod, MessageFlags, MessageId};
use serde_json::json;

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
fn plain_text_in_the_html_body_is_text_and_makes_no_html_by_itself() {
    let fake = Fake::start();
    let ids = seed(&fake, 2);
    let leaf = |part: &str, mime: &str| json!({ "partId": part, "blobId": format!("b{part}"), "size": 9, "type": mime });
    let (text, html, footer) = (
        leaf("1", "text/plain"),
        leaf("2", "text/html"),
        leaf("3", "text/plain"),
    );
    fake.with(|model| {
        model.bodies.insert(
            ids[0].clone(),
            json!({
                "bodyStructure": { "type": "multipart/mixed", "subParts": [
                    { "type": "multipart/alternative", "subParts": [text, html] }, footer,
                ] },
                "textBody": [text, footer],
                "htmlBody": [html, footer],
                "attachments": [],
                "bodyValues": {
                    "1": { "value": "Hello" },
                    "2": { "value": "<p>Hello</p>" },
                    "3": { "value": "List <l@x>" },
                },
            }),
        );
        model.bodies.insert(
            ids[1].clone(),
            json!({
                "bodyStructure": text,
                "textBody": [text],
                "htmlBody": [text],
                "attachments": [],
                "bodyValues": { "1": { "value": "one\ntwo <three>" } },
            }),
        );
    });
    let mut session = connect(&fake);
    let mut read = |id: &str| session.fetch_body(id, MessageId::new(1)).unwrap().unwrap();

    assert_eq!(
        read(&ids[0]).html.as_deref(),
        Some("<p>Hello</p>\n\n<div style=\"white-space:pre-wrap\">List &lt;l@x&gt;</div>")
    );
    let plain = read(&ids[1]);
    assert_eq!(plain.html, None);
    assert_eq!(plain.text.as_deref(), Some("one\ntwo <three>"));
}

#[test]
fn a_large_invitation_costs_its_calendar_and_not_the_message() {
    let fake = Fake::start();
    let ids = seed(&fake, 1);
    let leaf = |blob: &str, mime: &str, name: Option<&str>| {
        json!({
            "partId": null, "blobId": blob, "size": 9, "type": mime, "name": name,
            "disposition": name.map(|_| "attachment"),
        })
    };
    let text = json!({ "partId": "1", "blobId": "text1", "size": 9, "type": "text/plain" });
    // The first calendar holds no event: the attached one is the invitation.
    let empty = leaf("cal1", "Text/Calendar", None);
    let attached = leaf("cal2", "application/ics", Some("invite.ics"));
    let slides = leaf("pdf1", "application/pdf", Some("slides.pdf"));
    fake.with(|model| {
        model.bodies.insert(
            ids[0].clone(),
            json!({
                "bodyStructure": { "type": "multipart/mixed", "subParts": [
                    { "type": "multipart/alternative", "subParts": [text, empty] },
                    attached, slides,
                ] },
                "textBody": [text],
                "htmlBody": [text],
                "attachments": [empty, attached, slides],
                "bodyValues": { "1": { "value": "Join us" } },
            }),
        );
        model.blobs.insert(
            "cal1".into(),
            b"BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".to_vec(),
        );
        model.blobs.insert(
            "cal2".into(),
            b"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\n\
              UID:standup@example.org\r\nDTSTART:20270104T090000Z\r\nDTEND:20270104T093000Z\r\n\
              SUMMARY:Standup\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
                .to_vec(),
        );
    });
    let mut session = connect(&fake);
    fake.clear_log();
    let body = session
        .fetch_body(&ids[0], MessageId::new(1))
        .unwrap()
        .unwrap();

    let invitation = body.invitation.unwrap();
    assert_eq!(invitation.method, InvitationMethod::Request);
    assert_eq!(invitation.uid, "standup@example.org");
    assert_eq!(body.text.as_deref(), Some("Join us"));
    assert_eq!(body.attachments.len(), 3);
    let paths: Vec<String> = downloads(&fake).into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        [
            "/jmap/download/A1/cal1/invite.ics",
            "/jmap/download/A1/cal2/invite.ics"
        ]
    );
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
fn a_message_the_account_has_elsewhere_is_put_into_the_folder_too() {
    let fake = Fake::start();
    let trash = fake.with(|model| {
        model.config.one_copy = true;
        model.add_mailbox("Trash", None, Some("trash"))
    });
    let mut session = connect(&fake);
    let first = session
        .append(&trash, RAW, MessageFlags::default(), None)
        .unwrap();
    let second = session
        .append(&inbox(&fake), RAW, MessageFlags::default(), None)
        .unwrap();
    assert_eq!(first, second);
    fake.with(|model| assert_eq!(model.ids_in("Inbox"), std::slice::from_ref(&first)));

    // One the server does not file is not reported as stored.
    let archive = fake.with(|model| {
        model
            .config
            .refuse_emails
            .insert(first.clone(), "forbidden");
        model.mailbox("Archive")
    });
    assert!(
        session
            .append(&archive, RAW, MessageFlags::default(), None)
            .is_err()
    );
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

fn blob_of_bytes(fake: &Fake) {
    fake.with(|model| model.blobs.insert("bx".to_owned(), (0..=255u8).collect()));
}

#[test]
fn a_range_of_a_part_is_asked_for_with_a_range_request() {
    let fake = Fake::start();
    blob_of_bytes(&fake);
    let mut session = connect(&fake);
    assert!(session.features().part_ranges);
    fake.clear_log();

    let got = session.fetch_part_range("e1", "bx", 10, 5).unwrap();
    assert_eq!(got, Some(vec![10, 11, 12, 13, 14]));
    let requests = downloads(&fake);
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].range.as_deref(), Some("bytes=10-14"));

    // A range that runs past the end gets what there is.
    let tail = session.fetch_part_range("e1", "bx", 250, 20).unwrap();
    assert_eq!(tail, Some(vec![250, 251, 252, 253, 254, 255]));
    // One that starts at the end gets nothing, which is no error.
    let beyond = session.fetch_part_range("e1", "bx", 256, 20).unwrap();
    assert_eq!(beyond, Some(Vec::new()));
    // A blob that is gone is `None`; nothing is asked for a range of no bytes.
    assert_eq!(session.fetch_part_range("e1", "nope", 0, 5).unwrap(), None);
    fake.clear_log();
    assert_eq!(
        session.fetch_part_range("e1", "bx", 0, 0).unwrap(),
        Some(Vec::new())
    );
    assert!(fake.requests().is_empty());
}

#[test]
fn a_server_that_ignores_range_has_its_whole_answer_cut() {
    let fake = Fake::start();
    blob_of_bytes(&fake);
    fake.with(|model| model.config.range = false);
    let mut session = connect(&fake);
    fake.clear_log();

    let got = session.fetch_part_range("e1", "bx", 10, 5).unwrap();
    assert_eq!(got, Some(vec![10, 11, 12, 13, 14]));
    let past = session.fetch_part_range("e1", "bx", 254, 10).unwrap();
    assert_eq!(past, Some(vec![254, 255]));
    let beyond = session.fetch_part_range("e1", "bx", 400, 10).unwrap();
    assert_eq!(beyond, Some(Vec::new()));
    // The header was sent all the same; the server answered `200`.
    let requests = downloads(&fake);
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].range.as_deref(), Some("bytes=10-14"));
}
