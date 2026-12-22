//! The limits of the session resource (`maxSizeRequest`,
//! `maxConcurrentRequests`, `maxConcurrentUpload`) and the choice of the
//! mail account.

use std::thread;
use std::time::Duration;

use fluxmail_engine::{RemoteErrorKind, StoreConnector};
use fluxmail_proto::MessageFlags;

use super::fake::Fake;
use super::{connect, inbox, login, seed};
use crate::JmapConnector;

const RAW: &[u8] = b"From: ada@example.com\r\nTo: bob@example.org\r\nSubject: Hello\r\n\r\nHi Bob";
const LATENCY: Duration = Duration::from_millis(150);

#[test]
fn a_request_stays_within_the_servers_size_limit() {
    let fake = Fake::start();
    let ids = seed(&fake, 9);
    // Room for three objects over the envelope of a request.
    let limit: u64 = 2048 + 3 * 512;
    fake.with(|model| model.config.max_request = limit);
    let mut session = connect(&fake);
    fake.clear_log();
    session.mark_read(&ids).unwrap();

    let requests = fake.api_requests();
    assert_eq!(requests.len(), 3);
    for request in &requests {
        assert!(u64::try_from(request.length).unwrap() <= limit);
        assert_eq!(request.calls().len(), 1);
        assert_eq!(
            request.calls()[0].1["update"].as_object().map(|u| u.len()),
            Some(3)
        );
    }

    // Reading is chunked the same way.
    fake.clear_log();
    session.changes(&inbox(&fake), None, 10).unwrap();
    for request in fake.api_requests() {
        assert!(u64::try_from(request.length).unwrap() <= limit);
        for (_, args) in request.calls() {
            let asked = args["ids"].as_array().map_or(0, Vec::len);
            assert!(asked <= 3, "{args}");
        }
    }
}

/// The most API requests two sessions of one connector had in flight when
/// both ran at once, against a server that allows `allowed`.
fn api_peak(allowed: u64) -> usize {
    let fake = Fake::start();
    let ids = seed(&fake, 2);
    fake.with(|model| {
        model.config.max_concurrent_requests = allowed;
        model.config.latency = LATENCY;
    });
    let connector = JmapConnector::plain_http();
    let mut sessions: Vec<_> = (0..2)
        .map(|_| connector.connect(&fake.session_url(), &login()).unwrap())
        .collect();
    thread::scope(|scope| {
        for (session, id) in sessions.iter_mut().zip(&ids) {
            scope.spawn(move || session.mark_read(std::slice::from_ref(id)).unwrap());
        }
    });
    fake.peak_api_requests()
}

#[test]
fn sessions_of_one_account_share_the_servers_request_concurrency() {
    assert_eq!(api_peak(1), 1);
    // Without the limit, the two do overlap.
    assert_eq!(api_peak(2), 2);
}

/// The same for uploads.
fn upload_peak(allowed: u64) -> usize {
    let fake = Fake::start();
    fake.with(|model| {
        model.config.max_concurrent_uploads = allowed;
        model.config.latency = LATENCY;
    });
    let folder = inbox(&fake);
    let connector = JmapConnector::plain_http();
    let mut sessions: Vec<_> = (0..2)
        .map(|_| connector.connect(&fake.session_url(), &login()).unwrap())
        .collect();
    thread::scope(|scope| {
        for session in &mut sessions {
            let folder = &folder;
            scope.spawn(move || {
                session
                    .append(folder, RAW, MessageFlags::default(), None)
                    .unwrap();
            });
        }
    });
    fake.peak_uploads()
}

#[test]
fn sessions_of_one_account_share_the_servers_upload_concurrency() {
    assert_eq!(upload_peak(1), 1);
    assert_eq!(upload_peak(2), 2);
}

#[test]
fn a_named_shared_account_is_opened_and_its_mailboxes_are_marked_shared() {
    let fake = Fake::start();
    fake.with(|model| {
        model.config.shared_account = Some("S1");
        model.config.served_account = "S1";
    });
    let mut session = JmapConnector::plain_http()
        .connect_account(&fake.session_url(), &login(), Some("S1"))
        .unwrap();
    let folders = session.folders().unwrap();
    assert!(!folders.is_empty());
    assert!(folders.iter().all(|folder| folder.shared));
    let calls: Vec<_> = fake
        .api_requests()
        .iter()
        .flat_map(|request| request.calls())
        .collect();
    assert!(!calls.is_empty());
    assert!(calls.iter().all(|(_, args)| args["accountId"] == "S1"));
}

#[test]
fn without_a_name_the_primary_account_is_opened() {
    let fake = Fake::start();
    fake.with(|model| model.config.shared_account = Some("S1"));
    let mut session = connect(&fake);
    let folders = session.folders().unwrap();
    assert!(folders.iter().all(|folder| !folder.shared));
    assert!(
        fake.api_requests()
            .iter()
            .flat_map(|request| request.calls())
            .all(|(_, args)| args["accountId"] == "A1")
    );
}

#[test]
fn an_account_the_server_does_not_have_is_refused_with_the_ones_it_has() {
    let fake = Fake::start();
    fake.with(|model| model.config.shared_account = Some("S1"));
    let error = JmapConnector::plain_http()
        .connect_account(&fake.session_url(), &login(), Some("nobody"))
        .err()
        .expect("the account does not exist");
    assert_eq!(error.kind, RemoteErrorKind::MailboxUnavailable);
    assert!(error.message.contains("nobody"), "{}", error.message);
    assert!(error.message.contains("A1, S1"), "{}", error.message);
}
