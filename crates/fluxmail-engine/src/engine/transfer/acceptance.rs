//! Exporting and importing messages through the engine's queries and
//! commands: over the scripted IMAP server, and over a POP3 server whose
//! maildrop is empty.

use std::sync::Arc;

use fluxmail_proto::{
    ArchiveFormat, Auth, Bytes, Command, Event, ExportFilter, ExportReport, ExportRequest,
    ExportSource, Failure, FailureKind, MailboxId, MailboxRole, MessageFlags, MessageFormat,
    MessageId, MessageScope, OperationKind, Pop3Retention, Pop3Settings, Query, Response,
    ServerSettings, SyncState,
};

use crate::engine::rig::{Rig, new_mail, server};
use crate::testing::{Call, Fixture, PASSWORD, imap_settings, manual_sync, unseen};
use crate::{
    Engine, Error, Interrupt, Login, PopConnector, PopEntry, PopFeatures, PopSession, RemoteError,
    RemoteErrorKind, Storage,
};

/// Its first line after the headers starts with `From `, which an mbox file
/// has to quote.
pub(super) const QUOTING: &[u8] = b"From: ada@example.org\r\nSubject: Quoting\r\nDate: Mon, 01 Dec 2025 00:00:00 +0000\r\n\r\nFrom the start of a line\r\n>From already quoted\r\nFromage is not a separator\r\n";
pub(super) const PLAIN: &[u8] = b"From: bob@example.org\r\nSubject: Plain\r\nDate: Tue, 02 Dec 2025 00:00:00 +0000\r\n\r\nHello\r\n";

pub(super) fn everything_but_unread() -> MessageFlags {
    MessageFlags {
        seen: true,
        flagged: true,
        answered: true,
        ..MessageFlags::default()
    }
}

/// An export of all of `source` that is stored here.
pub(super) fn whole(source: ExportSource, format: ArchiveFormat, path: &str) -> ExportRequest {
    ExportRequest {
        source,
        filter: ExportFilter::default(),
        format,
        server: false,
        path: path.to_owned(),
    }
}

pub(super) fn export_mail(engine: &Engine, request: ExportRequest) -> Result<ExportReport, Error> {
    engine.query(Query::ExportMail(request)).map(report_of)
}

fn report_of(response: Response) -> ExportReport {
    match response {
        Response::ExportMail(report) => report,
        response => panic!("unexpected response: {response:?}"),
    }
}

/// An inbox with the quoting message (read, flagged, answered) and the plain
/// one (unread), in that order of arrival.
fn inbox_of_two() -> (Rig, [MessageId; 2]) {
    let fx = server();
    fx.server
        .deliver_raw("INBOX", QUOTING, everything_but_unread());
    fx.server.deliver_raw("INBOX", PLAIN, unseen());
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    let ids = ["Quoting", "Plain"].map(|subject| rig.id_of(inbox, subject));
    (rig, ids)
}

fn export(
    engine: &Engine,
    messages: &[MessageId],
    format: MessageFormat,
) -> Result<Vec<u8>, Error> {
    engine
        .query(Query::ExportMessages {
            messages: messages.to_vec(),
            format,
        })
        .map(file_of)
}

fn file_of(response: Response) -> Vec<u8> {
    match response {
        Response::ExportMessages(Bytes(file)) => file,
        response => panic!("unexpected response: {response:?}"),
    }
}

pub(super) fn import(
    engine: &Engine,
    mailbox: MailboxId,
    format: MessageFormat,
    data: &[u8],
) -> Result<(), Error> {
    engine.execute(Command::ImportMessages {
        mailbox,
        format,
        data: Bytes(data.to_vec()),
    })
}

fn kind_of<T: std::fmt::Debug>(result: Result<T, Error>) -> FailureKind {
    Failure::from(result.unwrap_err()).kind
}

pub(super) fn pending_kinds(engine: &Engine) -> Vec<OperationKind> {
    match engine.query(Query::PendingOperations).unwrap() {
        Response::PendingOperations(operations) => operations
            .into_iter()
            .map(|operation| operation.kind)
            .collect(),
        response => panic!("unexpected response: {response:?}"),
    }
}

pub(super) fn appended(fx: &Fixture) -> Vec<(String, MessageFlags)> {
    fx.server
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            Call::Append { remote, flags, .. } => Some((remote, flags)),
            _ => None,
        })
        .collect()
}

#[test]
fn an_mbox_round_trips_between_folders_with_its_flags_and_its_quoted_from_lines() {
    let (rig, [quoting, plain]) = inbox_of_two();
    let archive = rig.mailbox("Archive").id;

    let file = export(&rig.engine, &[quoting, plain], MessageFormat::Mbox).unwrap();
    let text = String::from_utf8(file.clone()).unwrap();
    assert!(text.starts_with("From ada@example.org "), "{text}");
    assert!(text.contains("\nFrom bob@example.org "), "{text}");
    // mboxrd: every `From ` line of a message gets one more `>`; what only
    // looks like one does not.
    assert!(text.contains("\n>From the start of a line\n"), "{text}");
    assert!(text.contains("\n>>From already quoted\n"), "{text}");
    assert!(text.contains("\nFromage is not a separator\n"), "{text}");

    rig.drain();
    import(&rig.engine, archive, MessageFormat::Mbox, &file).unwrap();
    let events = rig.drain();
    // Stored at once, and no news: the person did this.
    assert!(new_mail(&events).is_empty());
    let announced: usize = events
        .iter()
        .map(|event| match event {
            Event::MessagesUpserted(rows) => rows.len(),
            _ => 0,
        })
        .sum();
    assert_eq!(announced, 2, "{events:?}");

    let imported = rig.messages(archive);
    assert_eq!(imported.len(), 2);
    let by = |subject: &str| imported.iter().find(|row| row.subject == subject).unwrap();
    assert_eq!(by("Quoting").flags, everything_but_unread());
    assert_eq!(by("Plain").flags, MessageFlags::default());
    assert_eq!(by("Quoting").date, 1_764_547_200);

    // The text comes back exactly, behind the status headers the file adds.
    let raw = rig
        .fx
        .storage
        .message_body(by("Quoting").id)
        .unwrap()
        .unwrap();
    assert!(raw.ends_with(QUOTING), "{}", String::from_utf8_lossy(&raw));
    let Response::MessageBody(body) = rig
        .engine
        .query(Query::MessageBody {
            id: by("Quoting").id,
        })
        .unwrap()
    else {
        panic!("not a body");
    };
    assert_eq!(
        body.text.as_deref().map(str::trim_end),
        Some("From the start of a line\r\n>From already quoted\r\nFromage is not a separator")
    );

    let archive = rig.mailbox("Archive");
    assert_eq!((archive.total, archive.unread), (2, 1));
    // The originals stay where they were.
    assert_eq!(rig.messages(rig.mailbox("INBOX").id).len(), 2);
}

#[test]
fn one_message_is_exported_as_its_source_and_two_are_not_an_eml_file() {
    let (rig, [quoting, plain]) = inbox_of_two();
    let archive = rig.mailbox("Archive").id;

    assert_eq!(
        export(&rig.engine, &[plain], MessageFormat::Eml).unwrap(),
        PLAIN
    );
    assert_eq!(
        kind_of(export(&rig.engine, &[quoting, plain], MessageFormat::Eml)),
        FailureKind::InvalidInput
    );
    assert_eq!(
        kind_of(export(&rig.engine, &[], MessageFormat::Mbox)),
        FailureKind::InvalidInput
    );
    assert_eq!(
        kind_of(export(
            &rig.engine,
            &[plain, MessageId::new(9999)],
            MessageFormat::Mbox
        )),
        FailureKind::NotFound
    );

    // An eml file imports as one message, unread as it came.
    import(&rig.engine, archive, MessageFormat::Eml, PLAIN).unwrap();
    let imported = rig.messages(archive);
    assert_eq!(imported.len(), 1);
    assert_eq!(imported[0].subject, "Plain");
    assert_eq!(imported[0].flags, MessageFlags::default());
    assert_eq!(
        rig.fx
            .storage
            .message_body(imported[0].id)
            .unwrap()
            .unwrap(),
        PLAIN
    );
}

#[test]
fn what_cannot_be_imported_is_refused_before_anything_is_stored() {
    let (rig, _) = inbox_of_two();
    let archive = rig.mailbox("Archive").id;
    assert_eq!(
        kind_of(import(&rig.engine, archive, MessageFormat::Mbox, b"")),
        FailureKind::InvalidInput
    );
    assert_eq!(
        kind_of(import(&rig.engine, archive, MessageFormat::Eml, b"")),
        FailureKind::InvalidInput
    );
    assert_eq!(
        kind_of(import(
            &rig.engine,
            MailboxId::new(9999),
            MessageFormat::Mbox,
            b"From a Mon Dec  1 00:00:00 2025\nSubject: x\n\nbody\n"
        )),
        FailureKind::NotFound
    );
    assert!(rig.messages(archive).is_empty());
    assert!(pending_kinds(&rig.engine).is_empty());
}

#[test]
fn an_import_into_an_imap_account_reaches_the_server_with_each_message_and_its_flags() {
    let (rig, [quoting, plain]) = inbox_of_two();
    let archive = rig.mailbox("Archive").id;
    let file = export(&rig.engine, &[quoting, plain], MessageFormat::Mbox).unwrap();
    import(&rig.engine, archive, MessageFormat::Mbox, &file).unwrap();
    let stored: Vec<Vec<u8>> = ["Quoting", "Plain"]
        .map(|subject| {
            rig.fx
                .storage
                .message_body(rig.id_of(archive, subject))
                .unwrap()
                .unwrap()
        })
        .into();

    rig.sync();
    assert_eq!(
        appended(&rig.fx),
        [
            ("Archive".to_owned(), everything_but_unread()),
            ("Archive".to_owned(), MessageFlags::default()),
        ]
    );
    let uids = rig.fx.server.uids_of("Archive");
    assert_eq!(uids.len(), 2);
    for (uid, (raw, flags)) in uids.iter().zip(
        stored
            .iter()
            .zip([everything_but_unread(), MessageFlags::default()]),
    ) {
        assert_eq!(rig.fx.server.raw_of("Archive", *uid).as_ref(), Some(raw));
        assert_eq!(rig.fx.server.flags_of("Archive", *uid), Some(flags));
    }
    // Sent once, and the queue is empty: the messages are the server's now,
    // not duplicated by the round that follows.
    assert!(pending_kinds(&rig.engine).is_empty());
    assert_eq!(rig.messages(archive).len(), 2);
    rig.sync();
    assert_eq!(rig.messages(archive).len(), 2);
    assert_eq!(appended(&rig.fx).len(), 2);
}

#[test]
fn a_message_the_server_refuses_as_too_large_is_forgotten_and_the_round_goes_on() {
    let (rig, _) = inbox_of_two();
    let archive = rig.mailbox("Archive").id;
    let big = "x".repeat(2000);
    let file = format!(
        "From a@example.org Mon Dec  1 00:00:00 2025\nSubject: Big one\n\n{big}\n\n\
         From b@example.org Mon Dec  1 00:00:01 2025\nSubject: Small\n\nok\n\n\
         From c@example.org Mon Dec  1 00:00:02 2025\nSubject: Big two\n\n{big}\n"
    );
    rig.fx.server.set_append_limit(Some(1000));
    rig.drain();
    import(&rig.engine, archive, MessageFormat::Mbox, file.as_bytes()).unwrap();

    // The import wakes the worker, whose next round carries the queue out;
    // the refusals are reported at its end, after the rest was done.
    let events = rig.until_failed();
    let removed: usize = events
        .iter()
        .map(|event| match event {
            Event::MessagesRemoved { ids } => ids.len(),
            _ => 0,
        })
        .sum();
    assert_eq!(removed, 2, "{events:?}");
    let left = rig.messages(archive);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].subject, "Small");
    let uids = rig.fx.server.uids_of("Archive");
    assert_eq!(uids.len(), 1);
    assert!(
        rig.fx
            .server
            .raw_of("Archive", uids[0])
            .is_some_and(|raw| String::from_utf8_lossy(&raw).contains("Subject: Small"))
    );
    assert_eq!(rig.mailbox("Archive").total, 1);
    assert!(pending_kinds(&rig.engine).is_empty());

    // Nothing is left to send: the next round is a quiet one.
    rig.fx.server.set_append_limit(None);
    rig.sync();
    assert_eq!(rig.messages(archive).len(), 1);
}

/// The `append_many` calls the server saw: the mailbox and how many
/// messages each sent in one command.
fn appended_together(fx: &Fixture) -> Vec<(String, usize)> {
    fx.server
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            Call::AppendMany { remote, sizes } => Some((remote, sizes.len())),
            _ => None,
        })
        .collect()
}

#[test]
fn an_import_reaches_a_server_with_multiappend_in_one_command() {
    let (rig, [quoting, plain]) = inbox_of_two();
    rig.fx.server.offer(|features| features.multiappend = true);
    let archive = rig.mailbox("Archive").id;
    let file = export(&rig.engine, &[quoting, plain], MessageFormat::Mbox).unwrap();
    import(&rig.engine, archive, MessageFormat::Mbox, &file).unwrap();

    rig.sync();
    assert_eq!(appended_together(&rig.fx), [("Archive".to_owned(), 2)]);
    assert!(appended(&rig.fx).is_empty());
    let uids = rig.fx.server.uids_of("Archive");
    assert_eq!(uids.len(), 2);
    for (uid, flags) in uids
        .iter()
        .zip([everything_but_unread(), MessageFlags::default()])
    {
        assert_eq!(rig.fx.server.flags_of("Archive", *uid), Some(flags));
    }
    // The messages took the server's uids: the next round lists them as
    // the same messages, not new ones.
    assert!(pending_kinds(&rig.engine).is_empty());
    rig.sync();
    assert_eq!(rig.messages(archive).len(), 2);
    assert_eq!(appended_together(&rig.fx).len(), 1);
}

#[test]
fn a_refused_multiappend_goes_again_one_by_one_and_loses_only_the_refused_message() {
    let (rig, _) = inbox_of_two();
    rig.fx.server.offer(|features| features.multiappend = true);
    let archive = rig.mailbox("Archive").id;
    let big = "x".repeat(2000);
    let file = format!(
        "From a@example.org Mon Dec  1 00:00:00 2025\nSubject: Small one\n\nok\n\n\
         From b@example.org Mon Dec  1 00:00:01 2025\nSubject: Big\n\n{big}\n\n\
         From c@example.org Mon Dec  1 00:00:02 2025\nSubject: Small two\n\nok\n"
    );
    rig.fx.server.set_append_limit(Some(1000));
    rig.drain();
    import(&rig.engine, archive, MessageFormat::Mbox, file.as_bytes()).unwrap();

    rig.until_failed();
    // The server took none of the three together, then each small one alone.
    assert_eq!(appended_together(&rig.fx), [("Archive".to_owned(), 3)]);
    let mut left: Vec<String> = rig
        .messages(archive)
        .into_iter()
        .map(|message| message.subject)
        .collect();
    left.sort();
    assert_eq!(left, ["Small one", "Small two"]);
    assert_eq!(rig.fx.server.uids_of("Archive").len(), 2);
    assert!(pending_kinds(&rig.engine).is_empty());
}

/// A POP3 server with nothing in its maildrop.
pub(super) struct Maildrop;

impl PopConnector for Maildrop {
    fn connect(
        &self,
        _: &fluxmail_proto::Endpoint,
        _: &Login<'_>,
    ) -> Result<Box<dyn PopSession>, RemoteError> {
        Ok(Box::new(Maildrop))
    }
}

impl PopSession for Maildrop {
    fn features(&self) -> PopFeatures {
        PopFeatures::default()
    }

    fn list(&mut self) -> Result<Vec<PopEntry>, RemoteError> {
        Ok(Vec::new())
    }

    fn headers(&mut self, _: &[u32]) -> Result<Vec<(u32, Vec<u8>)>, RemoteError> {
        Ok(Vec::new())
    }

    fn retrieve(&mut self, _: u32) -> Result<Vec<u8>, RemoteError> {
        Err(RemoteError::new(
            RemoteErrorKind::Protocol,
            "no such message",
        ))
    }

    fn delete(&mut self, _: &[u32]) -> Result<(), RemoteError> {
        Ok(())
    }

    fn quit(&mut self) -> Result<(), RemoteError> {
        Ok(())
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        None
    }
}

#[test]
fn a_pop3_account_keeps_an_import_in_its_local_folder_and_refuses_one_into_its_inbox() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let mut services = fx.services();
    services.pop3 = Box::new(Maildrop);
    let engine = Engine::new(services, manual_sync(10));
    let events = engine.subscribe();
    let imap = imap_settings();
    engine
        .execute(Command::ConfigureAccount {
            id: account,
            settings: ServerSettings::Pop3(Pop3Settings {
                incoming: imap.incoming,
                outgoing: imap.outgoing,
                username: imap.username,
                auth: Auth::Password,
                retention: Pop3Retention::Keep,
                sieve: None,
            }),
            secret: Some(PASSWORD.to_owned()),
        })
        .unwrap();
    loop {
        let Event::SyncStateChanged(sync) = events.recv_blocking().unwrap() else {
            continue;
        };
        match sync.state {
            SyncState::Idle => break,
            SyncState::Failed(failure) => panic!("unexpected sync failure: {failure:?}"),
            _ => {}
        }
    }
    let Response::Mailboxes(mailboxes) = engine.query(Query::Mailboxes).unwrap() else {
        panic!("not mailboxes");
    };
    let role = |role| {
        mailboxes
            .iter()
            .find(|mailbox| mailbox.role == role)
            .unwrap()
            .id
    };
    let (inbox, archive) = (role(MailboxRole::Inbox), role(MailboxRole::Archive));

    let mut file = Vec::new();
    for (sender, subject, flags) in [
        ("a@example.org", "Kept", "Status: RO\nX-Status: F\n"),
        ("b@example.org", "Fresh", ""),
    ] {
        file.extend(format!("From {sender} Mon Dec  1 00:00:00 2025\n{flags}Subject: {subject}\n\nFrom the top\n\n").bytes());
    }
    // A POP3 account's inbox is what the server delivered.
    assert_eq!(
        kind_of(import(&engine, inbox, MessageFormat::Mbox, &file)),
        FailureKind::InvalidInput
    );
    import(&engine, archive, MessageFormat::Mbox, &file).unwrap();

    let Response::Messages(listed) = engine
        .query(Query::Messages {
            scope: MessageScope::Mailbox(archive),
            before: None,
            limit: 10,
        })
        .unwrap()
    else {
        panic!("not messages");
    };
    assert_eq!(listed.len(), 2);
    let kept = listed.iter().find(|row| row.subject == "Kept").unwrap();
    assert_eq!(
        kept.flags,
        MessageFlags {
            seen: true,
            flagged: true,
            ..MessageFlags::default()
        }
    );
    let fresh = listed.iter().find(|row| row.subject == "Fresh").unwrap();
    assert_eq!(fresh.flags, MessageFlags::default());
    // This device is where they live: nothing is queued for a server.
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
    let Response::Messages(in_inbox) = engine
        .query(Query::Messages {
            scope: MessageScope::Mailbox(inbox),
            before: None,
            limit: 10,
        })
        .unwrap()
    else {
        panic!("not messages");
    };
    assert!(in_inbox.is_empty());
}
