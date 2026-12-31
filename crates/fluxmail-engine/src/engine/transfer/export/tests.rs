use std::sync::mpsc;
use std::time::Duration;

use fluxmail_proto::{
    ArchiveFilter, ArchiveFormat, ArchiveScope, ArchiveSource, Command, Event, ExportFilter,
    ExportRequest, ExportSource, MailboxId, MessageFlags, Query, Response,
};

use super::super::acceptance::{export_mail, whole};
use super::wait_before_retry;
use crate::engine::rig::{Rig, server};
use crate::testing::{Call, Fixture, unseen};
use crate::{Error, RemoteErrorKind, Storage};

const DAY: i64 = 86_400;
/// 1 December 2025.
const FIRST: i64 = 1_764_547_200;

/// Message `index` is dated that many days after [`FIRST`]; every fifth is
/// Bob's.
fn raw(index: u32) -> Vec<u8> {
    let at = mail_parser::DateTime::from_timestamp(FIRST + i64::from(index) * DAY).to_rfc822();
    let from = if index.is_multiple_of(5) {
        "Bob <bob@example.org>"
    } else {
        "Ada <ada@example.org>"
    };
    format!(
        "From: {from}\r\nSubject: Note {index}.\r\nMessage-ID: <{index}@x>\r\nDate: {at}\r\n\r\nHello\r\n"
    )
    .into_bytes()
}

/// An inbox of 60 messages of which a sync stores the newest 50.
fn sixty() -> Fixture {
    let fx = server();
    for index in 0..60 {
        fx.server.deliver_raw("INBOX", &raw(index), unseen());
    }
    fx
}

fn with_server(mailbox: MailboxId, filter: ExportFilter) -> ExportRequest {
    ExportRequest {
        filter,
        server: true,
        ..whole(
            ExportSource::Mailbox(mailbox),
            ArchiveFormat::Mbox,
            "out/inbox.mbox",
        )
    }
}

fn launch(fx: Fixture) -> (Rig, MailboxId) {
    let rig = Rig::new(fx);
    rig.fx.files.put("out/.keep", b"");
    let inbox = rig.mailbox("INBOX").id;
    assert_eq!(rig.messages(inbox).len(), 50);
    (rig, inbox)
}

/// The numbers of the messages in the mbox file at `path`, sorted.
fn written(rig: &Rig, path: &str) -> Vec<u32> {
    let file = rig.fx.files.file(path).unwrap();
    let mut numbers: Vec<u32> = String::from_utf8_lossy(&file)
        .lines()
        .filter_map(|line| line.strip_prefix("Subject: Note ")?.strip_suffix('.'))
        .map(|number| number.parse().unwrap())
        .collect();
    numbers.sort_unstable();
    numbers
}

#[test]
fn mail_only_on_the_server_is_exported_once_and_not_stored() {
    let (rig, inbox) = launch(sixty());

    let stored = whole(
        ExportSource::Mailbox(inbox),
        ArchiveFormat::Mbox,
        "out/stored.mbox",
    );
    let done = export_mail(&rig.engine, stored).unwrap();
    assert_eq!((done.messages, done.from_server), (50, 0));

    let events = rig.engine.subscribe();
    let done = export_mail(&rig.engine, with_server(inbox, ExportFilter::default())).unwrap();
    assert_eq!((done.messages, done.from_server), (60, 10));
    assert_eq!((done.skipped, done.unreadable, done.unlisted), (0, 0, 0));
    assert_eq!(written(&rig, "out/inbox.mbox"), (0..60).collect::<Vec<_>>());
    assert_eq!(rig.messages(inbox).len(), 50);
    let last = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            Event::ExportProgress(progress) => Some(progress),
            _ => None,
        })
        .last()
        .unwrap();
    assert_eq!(
        (last.path.as_str(), last.done, last.total),
        ("out/inbox.mbox", 60, 60)
    );
}

#[test]
fn a_filter_takes_the_same_messages_here_and_on_the_server() {
    let (rig, inbox) = launch(sixty());

    // From the sixth day up to, not including, the sixteenth: the first
    // stored message is the eleventh.
    let dates = ExportFilter {
        since: Some(FIRST + 5 * DAY),
        before: Some(FIRST + 15 * DAY),
        ..ExportFilter::default()
    };
    let done = export_mail(&rig.engine, with_server(inbox, dates.clone())).unwrap();
    assert_eq!((done.messages, done.from_server), (10, 5));
    assert_eq!(written(&rig, "out/inbox.mbox"), (5..15).collect::<Vec<_>>());

    let bobs = ExportFilter {
        from: Some(" BOB ".to_owned()),
        ..dates
    };
    let request = ExportRequest {
        path: "out/bob.mbox".to_owned(),
        ..with_server(inbox, bobs)
    };
    let done = export_mail(&rig.engine, request).unwrap();
    assert_eq!((done.messages, done.from_server), (2, 1));
    assert_eq!(written(&rig, "out/bob.mbox"), [5, 10]);
}

#[test]
fn a_filter_narrows_picked_messages_and_each_is_written_once() {
    let fx = server();
    let seen = MessageFlags {
        seen: true,
        ..MessageFlags::default()
    };
    fx.server.deliver_raw("INBOX", &raw(1), seen);
    fx.server.deliver_raw("INBOX", &raw(2), unseen());
    fx.server.deliver_raw("Archive", &raw(3), unseen());
    let rig = Rig::new(fx);
    rig.fx.files.put("out/.keep", b"");
    let (inbox, archive) = (rig.mailbox("INBOX").id, rig.mailbox("Archive").id);
    let picked = vec![
        rig.id_of(inbox, "Note 1."),
        rig.id_of(inbox, "Note 2."),
        rig.id_of(archive, "Note 3."),
        rig.id_of(inbox, "Note 2."),
    ];
    let request = whole(
        ExportSource::Messages(picked),
        ArchiveFormat::Mbox,
        "out/inbox.mbox",
    );

    let done = export_mail(&rig.engine, request.clone()).unwrap();
    assert_eq!((done.folders, done.messages), (0, 3));
    assert_eq!(written(&rig, "out/inbox.mbox"), [1, 2, 3]);

    let filter = ExportFilter {
        unread: Some(true),
        ..ExportFilter::default()
    };
    let request = ExportRequest {
        filter,
        path: "out/unread.mbox".to_owned(),
        ..request
    };
    let done = export_mail(&rig.engine, request).unwrap();
    assert_eq!(done.messages, 2);
    assert_eq!(written(&rig, "out/unread.mbox"), [2, 3]);
}

#[test]
fn an_export_goes_on_after_the_connection_is_lost() {
    let (rig, inbox) = launch(sixty());
    // More often than the account's worker logs in again on its own.
    let mut left = 3;
    rig.fx.server.drop_on(move |call| {
        let now = left > 0 && matches!(call, Call::FetchRaw(5));
        left -= i32::from(now);
        now
    });

    let done = export_mail(&rig.engine, with_server(inbox, ExportFilter::default())).unwrap();

    assert_eq!((done.messages, done.from_server), (60, 10));
    assert_eq!(written(&rig, "out/inbox.mbox"), (0..60).collect::<Vec<_>>());
}

#[test]
fn an_archive_export_goes_on_after_the_connection_is_lost() {
    let (rig, inbox) = launch(sixty());
    let mut left = 3;
    rig.fx.server.drop_on(move |call| {
        // A stored message, after others have come from the server.
        let now = left > 0 && matches!(call, Call::FetchRaw(30));
        left -= i32::from(now);
        now
    });

    let answer = rig.engine.query(Query::ExportArchive {
        scope: ArchiveScope::Mailbox {
            mailbox: inbox,
            filter: ArchiveFilter::All,
        },
        format: ArchiveFormat::Mbox,
        source: ArchiveSource::FetchMissing,
        path: "out/inbox.mbox".to_owned(),
    });

    let Ok(Response::ExportArchive(done)) = answer else {
        panic!("{answer:?}")
    };
    assert_eq!((done.messages, done.unreadable), (50, 0));
    assert_eq!(
        written(&rig, "out/inbox.mbox"),
        (10..60).collect::<Vec<_>>()
    );
}

#[test]
fn a_server_cannot_hold_an_export_back_for_more_than_a_day() {
    let day = Duration::from_secs(86_400);
    assert_eq!(
        wait_before_retry(2, Some(Duration::from_secs(999_999_999))),
        day
    );
    assert_eq!(
        wait_before_retry(2, Some(Duration::from_secs(90))),
        Duration::from_secs(90)
    );
    assert_eq!(wait_before_retry(5, None), Duration::from_secs(5));
}

#[test]
fn an_export_whose_server_never_answers_fails_without_waiting() {
    let (rig, inbox) = launch(sixty());
    rig.fx.server.fail(Some(|call| {
        matches!(call, Call::SearchUids(_)).then_some(RemoteErrorKind::Unreachable)
    }));

    let before = rig.fx.server.calls().len();
    let result = export_mail(&rig.engine, with_server(inbox, ExportFilter::default()));

    assert!(matches!(result, Err(Error::Remote(_))), "{result:?}");
    let calls = rig.fx.server.calls();
    let tries = calls
        .iter()
        .skip(before)
        .filter(|call| matches!(call, Call::SearchUids(_)));
    // The account's worker logs in again and repeats a request once.
    assert_eq!(tries.count(), 2);
    assert_eq!(rig.fx.files.paths(), ["out/.keep"]);
}

#[test]
fn a_folder_the_server_does_not_list_is_counted_and_what_is_here_is_exported() {
    let (rig, inbox) = launch(sixty());
    rig.fx
        .server
        .refuse(|call| matches!(call, Call::SearchUids(_) | Call::Search(_)));

    let done = export_mail(&rig.engine, with_server(inbox, ExportFilter::default())).unwrap();

    assert_eq!((done.messages, done.from_server, done.unlisted), (50, 0, 1));
}

#[test]
fn a_stopped_export_ends_during_a_download_and_leaves_no_file() {
    let (rig, inbox) = launch(sixty());
    let (reached, held) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let mut first = true;
    rig.fx.server.drop_on(move |call| {
        if first && matches!(call, Call::FetchRaw(_)) {
            first = false;
            reached.send(()).unwrap();
            released.recv().unwrap();
        }
        false
    });
    let result = std::thread::scope(|scope| {
        let export =
            scope.spawn(|| export_mail(&rig.engine, with_server(inbox, ExportFilter::default())));
        held.recv().unwrap();
        // A second export to the same path would write over the first.
        let second = export_mail(&rig.engine, with_server(inbox, ExportFilter::default()));
        assert!(matches!(second, Err(Error::InvalidTransfer(_))));
        rig.engine
            .execute(Command::StopExport {
                path: "out/inbox.mbox".to_owned(),
            })
            .unwrap();
        let result = export.join().unwrap();
        release.send(()).unwrap();
        result
    });

    assert!(matches!(result, Err(Error::ExportStopped)), "{result:?}");
    assert_eq!(rig.fx.files.paths(), ["out/.keep"]);
    // The path is free again.
    let done = export_mail(&rig.engine, with_server(inbox, ExportFilter::default())).unwrap();
    assert_eq!(done.messages, 60);
}

#[test]
fn exact_archive_cancellation_unblocks_a_download_and_releases_the_shared_path() {
    let (rig, inbox) = launch(sixty());
    let messages = rig.messages(inbox);
    let id = messages.first().unwrap().id;
    let cached = messages.last().unwrap().id;
    assert_ne!(id, cached);
    rig.fx
        .storage
        .clone()
        .set_message_body(cached, raw(10), String::new())
        .unwrap();
    let path = "out/inbox.mbox";
    let request = |source, id| Query::ExportArchive {
        scope: ArchiveScope::Messages(vec![id, id]),
        format: ArchiveFormat::Mbox,
        source,
        path: path.to_owned(),
    };
    let (reached, held) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let mut first = true;
    rig.fx.server.drop_on(move |call| {
        if first && matches!(call, Call::FetchRaw(_)) {
            first = false;
            reached.send(()).unwrap();
            released.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        false
    });
    let events = rig.engine.subscribe();
    let (finished, result) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let answer = rig.engine.query(request(ArchiveSource::FetchMissing, id));
            finished.send(answer).unwrap();
        });
        held.recv_timeout(Duration::from_secs(5)).unwrap();
        let second = export_mail(&rig.engine, with_server(inbox, ExportFilter::default()));
        assert!(matches!(second, Err(Error::InvalidTransfer(_))));
        rig.engine
            .execute(Command::StopExport {
                path: path.to_owned(),
            })
            .unwrap();
        // The query must finish without waiting for the blocked server.
        let stopped = result.recv_timeout(Duration::from_secs(3));
        release.send(()).unwrap();
        assert!(
            matches!(stopped, Ok(Err(Error::ExportStopped))),
            "{stopped:?}"
        );
    });
    assert_eq!(rig.fx.files.paths(), ["out/.keep"]);
    assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
        matches!(event, Event::ExportProgress(progress)
            if progress.path == path && (progress.done, progress.total) == (0, 1))
    }));
    let resumed = rig
        .engine
        .query(request(ArchiveSource::LocalOnly, cached))
        .unwrap();
    assert!(matches!(resumed, Response::ExportArchive(report)
        if (report.messages, report.unreadable) == (1, 0)));
    assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
        matches!(event, Event::ExportProgress(progress)
            if progress.path == path && (progress.done, progress.total) == (1, 1))
    }));
}

#[test]
fn a_filtered_account_export_writes_only_the_folders_with_matches() {
    let fx = server();
    fx.server.deliver_raw("INBOX", &raw(1), unseen());
    fx.server.deliver_raw("Archive", &raw(5), unseen());
    let rig = Rig::new(fx);
    let filter = ExportFilter {
        from: Some("bob".to_owned()),
        ..ExportFilter::default()
    };
    let request = ExportRequest {
        filter,
        server: true,
        ..whole(
            ExportSource::Account(rig.account),
            ArchiveFormat::Mbox,
            "tree",
        )
    };

    let done = export_mail(&rig.engine, request).unwrap();

    assert_eq!((done.folders, done.messages), (1, 1));
    assert_eq!(rig.fx.files.paths(), ["tree/Archive.mbox"]);
    let storage = rig.fx.storage.clone();
    assert!(storage.mailboxes(Some(rig.account)).unwrap().len() > 1);
}
