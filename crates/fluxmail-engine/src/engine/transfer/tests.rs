use fluxmail_proto::MessageFlags;

use super::mbox;
use crate::Error;

const MONDAY: i64 = 1_764_547_200;

/// What a message of no flags gets in front of its headers, once read back.
const UNFLAGGED: &[u8] = b"Status: O\r\nX-Mozilla-Status: 0000\r\n";

fn exported_with(sender: Option<&str>, flags: MessageFlags, raw: &[u8]) -> Vec<u8> {
    let mut file = Vec::new();
    mbox::write(&mut file, sender, MONDAY, flags, raw);
    file
}

fn exported(sender: Option<&str>, raw: &[u8]) -> Vec<u8> {
    exported_with(sender, MessageFlags::default(), raw)
}

#[test]
fn a_message_starts_with_its_sender_and_date_and_says_its_flags() {
    let file = exported(Some("ada@example.org"), b"Subject: Hi\r\n\r\nHello\r\n");
    assert_eq!(
        String::from_utf8(file).unwrap(),
        "From ada@example.org Mon Dec  1 00:00:00 2025\nStatus: O\nX-Mozilla-Status: 0000\nSubject: Hi\n\nHello\n\n"
    );
    let file = exported(None, b"Subject: Hi\r\n\r\nHello");
    assert!(
        file.starts_with(b"From MAILER-DAEMON Mon Dec  1 00:00:00 2025\n"),
        "{}",
        String::from_utf8_lossy(&file)
    );
    assert!(file.ends_with(b"Hello\n\n"));
    let everything = MessageFlags {
        seen: true,
        flagged: true,
        answered: true,
        draft: true,
        forwarded: true,
    };
    let file = exported_with(None, everything, b"Subject: Hi\r\n\r\nHello");
    let text = String::from_utf8(file).unwrap();
    assert!(
        text.contains("\nStatus: RO\nX-Status: AFT\nX-Mozilla-Status: 1007\nSubject: Hi\n"),
        "{text}"
    );
}

#[test]
fn every_combination_of_flags_survives_writing_and_reading() {
    for bits in 0_u8..32 {
        let flags = MessageFlags {
            seen: bits & 1 != 0,
            flagged: bits & 2 != 0,
            answered: bits & 4 != 0,
            draft: bits & 8 != 0,
            forwarded: bits & 16 != 0,
        };
        let file = exported_with(
            Some("a@example.org"),
            flags,
            b"Subject: Hi\r\n\r\nHello\r\n",
        );
        let read = mbox::read(&file).unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].flags, flags, "{bits:05b}");
    }
}

#[test]
fn status_headers_the_message_carries_give_way_to_the_current_flags() {
    let raw = b"Status: RO\r\nSubject: folded\r\n title\r\nX-Status: FD\r\n continued\r\nx-mozilla-status : 0001\r\nTo: b@example.org\r\n\r\nStatus: RO\r\nX-Status: F\r\n";
    let answered = MessageFlags {
        answered: true,
        ..MessageFlags::default()
    };
    let text = String::from_utf8(exported_with(None, answered, raw)).unwrap();
    assert!(
        text.ends_with(
            "\nStatus: O\nX-Status: A\nX-Mozilla-Status: 0002\nSubject: folded\n title\nTo: b@example.org\n\nStatus: RO\nX-Status: F\n\n"
        ),
        "{text}"
    );
    let read = mbox::read(text.as_bytes()).unwrap();
    assert_eq!(read[0].flags, answered);
}

#[test]
fn from_lines_are_quoted_one_level_deeper_and_read_back_exactly() {
    let first = b"Subject: One\r\n\r\nFrom the start\r\n>From quoted\r\n>>From twice\r\nFromage\r\n\r\nAfter a blank line\r\nFrom: header-like\r\n";
    let second = b"Subject: Two\r\n\r\nFrom Ada Mon Dec  1 00:00:00 2025\r\n\r\n";
    let mut file = exported(Some("a@example.org"), first);
    file.extend(exported(Some("b@example.org"), second));
    let text = String::from_utf8(file.clone()).unwrap();
    assert!(text.contains("\n>From the start\n"), "{text}");
    assert!(text.contains("\n>>From quoted\n"), "{text}");
    assert!(text.contains("\n>>>From twice\n"), "{text}");
    assert!(text.contains("\nFromage\n"), "{text}");
    assert!(text.contains("\nFrom: header-like\n"), "{text}");
    assert!(
        text.contains("\n>From Ada Mon Dec  1 00:00:00 2025\n"),
        "{text}"
    );
    assert_eq!(text.matches("\nFrom ").count() + 1, 2, "{text}");

    let read = mbox::read(&file).unwrap();
    assert_eq!(read.len(), 2);
    // What was written is what comes back, behind the status headers.
    assert_eq!(read[0].raw, [UNFLAGGED, first].concat());
    assert_eq!(read[1].raw, [UNFLAGGED, second].concat());
}

#[test]
fn every_exported_message_comes_back_apart_whatever_its_headers() {
    let normal: &[u8] = b"Subject: Normal\r\n\r\nHello\r\n";
    let custom: &[u8] = b"X-Note: nothing known\r\n\r\nOnly custom headers\r\n";
    let bare: &[u8] = b"\r\nNo headers at all\r\n";
    for odd in [custom, bare] {
        for originals in [[normal, odd, normal], [odd, normal, normal]] {
            let file: Vec<u8> = originals
                .iter()
                .flat_map(|raw| exported(Some("a@example.org"), raw))
                .collect();

            let read: Vec<Vec<u8>> = mbox::read(&file)
                .unwrap()
                .into_iter()
                .map(|message| message.raw)
                .collect();

            assert_eq!(read, originals.map(|raw| [UNFLAGGED, raw].concat()));
        }
    }
}

#[test]
fn an_mboxo_file_reads_alike() {
    // mboxo quotes only the lines that are `From `, and a writer that does
    // not quote at all leaves a line that is no separator where it is.
    let file = b"From a@example.org Mon Dec  1 00:00:00 2025\nSubject: One\n\n>From quoted\nFrom the beginning of time\n\nFrom b@example.org Mon Dec  1 00:00:01 2025\nSubject: Two\n\nbody\n";
    let read = mbox::read(file).unwrap();
    assert_eq!(read.len(), 2);
    assert_eq!(
        read[0].raw,
        b"Subject: One\r\n\r\nFrom quoted\r\nFrom the beginning of time\r\n"
    );
    assert_eq!(read[1].raw, b"Subject: Two\r\n\r\nbody\r\n");
}

#[test]
fn unescaped_timed_examples_stay_in_the_body_of_old_archives() {
    let file = b"From daemon Fri Jul  4 9:30 PDT 97 remote from host\n\
Subject: Original\n\n\
From now on at 10:30 check your mail.\n\n\
From sample 10:30\nSubject: Example only\n\n\
From a@x Thu, 1 Jul 1999 13:00:00 +0200\nSubject: Next\n\nDone\n";
    let messages = mbox::read(file).unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(
        messages.first().unwrap().raw,
        b"Subject: Original\r\n\r\nFrom now on at 10:30 check your mail.\r\n\r\nFrom sample 10:30\r\nSubject: Example only\r\n"
    );
    assert_eq!(
        messages.last().unwrap().raw,
        b"Subject: Next\r\n\r\nDone\r\n"
    );
}

#[test]
fn a_file_that_is_not_an_mbox_is_refused() {
    let error = mbox::read(b"Subject: x\n\nbody\n").map(|_| ()).unwrap_err();
    assert!(matches!(error, Error::InvalidTransfer(_)), "{error:?}");
    assert!(mbox::read(b"").unwrap().is_empty());
    assert!(mbox::read(b"\n\n").unwrap().is_empty());
}

#[test]
fn status_headers_give_the_flags_and_deleted_is_dropped() {
    let read = |headers: &str| {
        let file = format!(
            "From a@example.org Mon Dec  1 00:00:00 2025\n{headers}Subject: x\n\nStatus: R\n"
        );
        mbox::read(file.as_bytes()).unwrap().remove(0).flags
    };
    let flags = read("Status: RO\n");
    assert!(flags.seen && !flags.answered && !flags.flagged);
    let flags = read("X-Status: AFDT\n");
    assert!(!flags.seen && flags.answered && flags.flagged && flags.draft);
    let flags = read("X-Mozilla-Status: 1007\nX-Mozilla-Status2: 00000000\n");
    assert!(flags.seen && flags.answered && flags.flagged && flags.forwarded);
    // Expunged (0x0008) is not a flag to keep, and the body is not a header.
    let flags = read("X-Mozilla-Status: 0008\n");
    assert_eq!(flags, fluxmail_proto::MessageFlags::default());
}

#[test]
fn legacy_headers_are_preserved_and_mislabeled_documents_are_not_mail() {
    let message = mbox::read_eml(b"\xef\xbb\xbfSubject: Older\n folded\n\n\xff\n").unwrap();
    assert_eq!(message.raw, b"Subject: Older\r\n folded\r\n\r\n\xff\r\n");
    assert!(mbox::read_eml(b"Not an email.").is_err());
    let mut archive =
        b"\xef\xbb\xbfFrom - Wed Jan  1 10:00:00 2025\nSubject: One\n\nFrom now on: follow up.\n"
            .to_vec();
    let messages = mbox::read(&archive).unwrap();
    assert_eq!(messages.len(), 1);
    assert!(
        messages
            .first()
            .unwrap()
            .raw
            .ends_with(b"From now on: follow up.\r\n")
    );
    // An unquoted `From ` line of the body does not cut the message short.
    archive.extend_from_slice(b"\nFrom - Wed Jan  1 11:00:00 2025\n%PDF-1.7\n");
    let messages = mbox::read(&archive).unwrap();
    assert_eq!(messages.len(), 1);
    assert!(
        messages
            .first()
            .unwrap()
            .raw
            .ends_with(b"\r\n\r\nFrom - Wed Jan  1 11:00:00 2025\r\n%PDF-1.7\r\n")
    );
    // One broken header line of the first message does not refuse the file;
    // a text without any mail field is still no mbox.
    let broken = b"From - Wed Jan  1 10:00:00 2025\nSubject: One\nlost its indent\n";
    assert_eq!(mbox::read(broken).unwrap().len(), 1);
    assert!(mbox::read(b"From - Wed Jan  1 10:00:00 2025\nplain notes\n").is_err());
}

#[test]
fn an_eml_file_keeps_one_message_with_crlf_lines() {
    let message = mbox::read_eml(b"Status: R\nSubject: Hi\n\nline\r\nbare\n").unwrap();
    assert_eq!(
        message.raw,
        b"Status: R\r\nSubject: Hi\r\n\r\nline\r\nbare\r\n"
    );
    assert!(message.flags.seen);
    assert!(matches!(
        mbox::read_eml(b"").map(|_| ()),
        Err(Error::InvalidTransfer(_))
    ));
}

#[test]
fn reviewed_import_rechecks_destination_and_rejects_hidden_extra_messages_before_writing() {
    use crate::{
        Engine, Storage,
        testing::{Fixture, imap_settings, manual_sync},
    };
    use fluxmail_proto::{
        Bytes, Command, ImportDestination, ImportReport, MailImportSource, MailboxRole,
        MessageFormat, MessageScope, ReviewedMail, ServerSettings,
    };
    let fx = Fixture::new();
    let account = fx.account("test@example.org").id;
    let mut db = fx.storage.clone();
    db.set_account_settings(account, &ServerSettings::Imap(imap_settings()))
        .unwrap();
    let mailbox = db.seed_mailbox(account, "Contracts", MailboxRole::Inbox, 1);
    let engine = Engine::new(fx.services(), manual_sync(5));
    let target = ImportDestination {
        account,
        target: engine.transfer_mailbox(account).unwrap(),
        mailbox,
        fingerprint: db.account(account).unwrap().unwrap().mailbox_fingerprint(),
        path: vec!["Contracts".to_owned()],
        role: MailboxRole::Inbox,
        uploads: true,
    };
    let eml = ReviewedMail {
        format: MessageFormat::Eml,
        data: Bytes(b"Subject: First\r\nFrom: alice@example.org\r\n\r\nBody".to_vec()),
    };
    let archive = exported_with(
        None,
        MessageFlags {
            seen: true,
            ..Default::default()
        },
        b"Subject: Second\r\nFrom: bob@example.org\r\n\r\nBody",
    );
    let run = |destination, bytes| {
        engine.execute(Command::ImportMailTracked {
            request: Bytes(vec![1; ImportReport::REQUEST_BYTES]),
            checks: Vec::new(),
            source: MailImportSource::Reviewed {
                destination,
                messages: vec![
                    eml.clone(),
                    ReviewedMail {
                        format: MessageFormat::Mbox,
                        data: Bytes(bytes),
                    },
                ],
            },
        })
    };
    for stale in [
        ImportDestination {
            uploads: false,
            ..target.clone()
        },
        ImportDestination {
            path: vec!["Other".into()],
            ..target.clone()
        },
        ImportDestination {
            fingerprint: "retired".into(),
            ..target.clone()
        },
    ] {
        assert!(matches!(
            run(stale, archive.clone()),
            Err(Error::CrossAccount)
        ));
    }
    assert!(matches!(
        run(target.clone(), archive.repeat(2)),
        Err(Error::InvalidTransfer(_))
    ));
    // A default JMAP mailbox can change between the picker and the
    // write even though the configured endpoint and username did not.
    let settings = fluxmail_proto::JmapSettings {
        session_url: "https://mail.example.org/session".into(),
        username: "office".into(),
        account_id: None,
        auth: fluxmail_proto::Auth::Password,
    };
    db.set_account_settings(account, &ServerSettings::Jmap(settings.clone()))
        .unwrap();
    let identity = |id| crate::driver::jmap::mailbox_name(&settings, id);
    db.set_opened_mailbox(account, &identity("private"))
        .unwrap();
    let automatic = ImportDestination {
        target: engine.transfer_mailbox(account).unwrap(),
        fingerprint: db.account(account).unwrap().unwrap().mailbox_fingerprint(),
        ..target.clone()
    };
    db.set_opened_mailbox(account, &identity("shared")).unwrap();
    assert!(matches!(
        run(automatic, archive.clone()),
        Err(Error::CrossAccount)
    ));
    db.set_account_settings(account, &ServerSettings::Imap(imap_settings()))
        .unwrap();
    let messages = || {
        db.messages(MessageScope::Mailbox(mailbox), None, 10)
            .unwrap()
    };
    assert!(messages().is_empty());
    run(target, archive).unwrap();
    let stored = messages();
    assert_eq!(stored.len(), 2);
    assert!(stored.iter().any(|m| m.subject == "Second" && m.flags.seen));
}
