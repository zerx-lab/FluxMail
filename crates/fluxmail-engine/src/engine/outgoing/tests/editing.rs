use fluxmail_proto::{
    AttachmentContent, Bytes, DeliverBy, DeliverByMode, DraftSource, EditableDraft, NewAttachment,
    Priority, QuoteKind, QuoteLabels, QuoteRequest, QuoteStyle, ReplyActivity, ReplySource,
    ReplyTiming, ScheduledSend, SignaturePosition,
};

use super::*;
use crate::testing::ScriptedPgp;

const IMAGE: &[u8] = &[0x89, b'P', b'N', b'G', 0, 1, 2, 3];

const ORIGINAL: &[u8] = b"From: Bob <bob@example.org>\r\nTo: ada@example.com\r\n\
Message-ID: <original@example.org>\r\nReferences: <older@example.org>\r\nSubject: Plans\r\n\
MIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
<p>See the <b>plan</b></p><table><tr><td>Monday</td></tr></table>";

fn sign(engine: &Engine, account: AccountId, position: SignaturePosition) {
    let identity = match engine.query(Query::Identities).unwrap() {
        Response::Identities(all) => all
            .into_iter()
            .find(|identity| identity.account == account)
            .unwrap(),
        response => panic!("unexpected response: {response:?}"),
    };
    engine
        .execute(Command::UpdateIdentity {
            id: identity.id,
            fields: IdentityFields {
                name: "Ada".to_owned(),
                address: identity.address,
                reply_to: None,
                signature: "Ada Lovelace\nLondon".to_owned(),
                signature_html: None,
                is_default: true,
                signature_position: position,
            },
        })
        .unwrap();
}

pub(super) fn edit(engine: &Engine, source: DraftSource) -> Result<EditableDraft, Error> {
    engine
        .query(Query::EditableDraft {
            source,
            compose: ComposeId(77),
        })
        .map(editable)
}

fn editable(response: Response) -> EditableDraft {
    match response {
        Response::EditableDraft(draft) => *draft,
        response => panic!("unexpected response: {response:?}"),
    }
}

pub(super) fn save(
    engine: &Engine,
    events: &Receiver<Event>,
    draft: Draft,
    replaces: Option<MessageId>,
) -> MessageId {
    engine
        .execute(Command::SaveDraft { draft, replaces })
        .unwrap();
    match until(events, |event| matches!(event, Event::DraftSaved { .. })) {
        Event::DraftSaved { message, .. } => message,
        event => panic!("unexpected event: {event:?}"),
    }
}

/// The draft as a composer that changed nothing hands it back.
pub(super) fn unchanged(edited: &EditableDraft) -> Draft {
    let mut draft = edited.draft.clone();
    draft.text = Some(format!(
        "{}{}",
        edited.text,
        draft.text.as_deref().unwrap_or_default()
    ));
    draft.html = edited
        .html
        .as_ref()
        .map(|html| format!("{html}{}", draft.html.as_deref().unwrap_or_default()));
    draft
}

pub(super) fn file(
    name: &str,
    mime_type: &str,
    content_id: Option<&str>,
    data: &[u8],
) -> NewAttachment {
    NewAttachment {
        name: name.to_owned(),
        mime_type: mime_type.to_owned(),
        content_id: content_id.map(str::to_owned),
        content: AttachmentContent::Bytes(Bytes(data.to_vec())),
    }
}

fn quoted(engine: &Engine, message: MessageId, kind: QuoteKind) -> Draft {
    match engine
        .query(Query::QuotedDraft {
            request: QuoteRequest {
                message,
                kind,
                compose: ComposeId(42),
                identity: None,
                signature_identity: None,
                style: QuoteStyle {
                    attribution: "On {date}, {name} wrote:".to_owned(),
                    forward_banner: "---------- Forwarded ----------".to_owned(),
                    labels: QuoteLabels {
                        from: "From".to_owned(),
                        date: "Date".to_owned(),
                        subject: "Subject".to_owned(),
                        to: "To".to_owned(),
                        cc: "Cc".to_owned(),
                    },
                    utc_offset_minutes: 0,
                },
            },
        })
        .unwrap()
    {
        Response::QuotedDraft { draft, .. } => draft,
        response => panic!("unexpected response: {response:?}"),
    }
}

#[test]
fn a_saved_message_is_edited_with_everything_it_was_written_with() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    sign(&engine, account, SignaturePosition::Below);
    let mut written = draft(account);
    written.cc = vec![person(Some("Carol"), "carol@example.net")];
    written.text = Some("Hello there".to_owned());
    written.html = Some("<p>Hello <strong>there</strong></p><img src=\"cid:pic@1\">".to_owned());
    written.attachments = vec![
        file("pic.png", "image/png", Some("pic@1"), IMAGE),
        file("notes.txt", "text/plain", None, b"the notes"),
    ];
    written.priority = Some(Priority::High);
    written.request_receipt = true;
    written.dsn = Some(DsnRequest {
        notify: DsnNotify::On {
            success: true,
            failure: true,
            delay: false,
        },
        ret: Some(DsnReturn::Full),
        envelope_id: None,
    });
    written.require_tls = true;
    written.deliver_by = Some(DeliverBy {
        seconds: 3600,
        mode: DeliverByMode::Return,
        trace: false,
    });
    let saved = save(&engine, &events, written.clone(), None);

    let edited = edit(&engine, DraftSource::Message(saved)).unwrap();

    assert_eq!(
        edited.draft.expected_mailbox,
        Some(
            fixture
                .storage
                .account(account)
                .unwrap()
                .unwrap()
                .mailbox_fingerprint()
        )
    );
    assert_eq!(edited.replaces, Some(saved));
    assert_eq!(edited.html, written.html);
    assert_eq!(edited.text, "Hello there");
    assert_eq!((&edited.draft.text, &edited.draft.html), (&None, &None));
    assert_eq!(edited.draft.compose, ComposeId(77));
    assert_eq!(edited.draft.to, written.to);
    assert_eq!(edited.draft.cc, written.cc);
    assert_eq!(edited.draft.bcc, written.bcc);
    assert_eq!(edited.draft.subject, written.subject);
    assert_eq!(edited.draft.attachments, written.attachments);
    assert_eq!(edited.draft.priority, Some(Priority::High));
    assert!(edited.draft.request_receipt);
    assert_eq!(edited.draft.dsn, written.dsn);
    assert!(edited.draft.require_tls);
    assert_eq!(edited.draft.deliver_by, written.deliver_by);

    // Saved again as it is, it is the same message: signed once.
    let again = save(&engine, &events, unchanged(&edited), Some(saved));
    assert!(fixture.storage.message_location(saved).unwrap().is_none());
    let raw = fixture.storage.message_body(again).unwrap().unwrap();
    let body = parse::body(again, &raw);
    assert_eq!(body.html.unwrap().matches("Ada Lovelace").count(), 1);
    assert_eq!(body.text.unwrap().matches("Ada Lovelace").count(), 1);
}

#[test]
fn an_edited_answer_keeps_its_quote_apart_and_its_thread() {
    for position in [SignaturePosition::Above, SignaturePosition::Below] {
        let (fixture, account, smtp) = setup();
        fixture.server.deliver_raw("INBOX", ORIGINAL, unseen());
        let (engine, events) = start(&fixture, &smtp, Http::default());
        sign(&engine, account, position);
        let original = latest(&engine, MailboxRole::Inbox);
        let quote = quoted(&engine, original, QuoteKind::Reply);
        let mut written = quote.clone();
        written.text = quote.text.as_ref().map(|text| format!("My answer{text}"));
        written.html = quote
            .html
            .as_ref()
            .map(|html| format!("<p>My answer</p>{html}"));
        let saved = save(&engine, &events, written, None);

        let edited = edit(&engine, DraftSource::Message(saved)).unwrap();

        assert_eq!(edited.html.as_deref(), Some("<p>My answer</p>"));
        assert_eq!(edited.text, "My answer");
        assert_eq!(edited.draft.html, quote.html);
        assert_eq!(edited.draft.text, quote.text);
        assert_eq!(edited.draft.reply_of, Some(original));
    }
}

#[test]
fn a_saved_forward_sent_as_someone_else_carries_only_their_signature() {
    for position in [SignaturePosition::Above, SignaturePosition::Below] {
        let (fixture, account, smtp) = setup();
        fixture.server.deliver_raw("INBOX", ORIGINAL, unseen());
        let (engine, events) = start(&fixture, &smtp, Http::default());
        sign(&engine, account, position);
        let address = EmailAddress::parse("work@example.com").unwrap();
        engine
            .execute(Command::AddIdentity {
                account,
                fields: IdentityFields {
                    name: "Work".to_owned(),
                    address: address.clone(),
                    reply_to: None,
                    signature: "Work Desk".to_owned(),
                    signature_html: None,
                    is_default: false,
                    signature_position: position,
                },
            })
            .unwrap();
        let work = match engine.query(Query::Identities).unwrap() {
            Response::Identities(all) => {
                all.into_iter()
                    .find(|identity| identity.address == address)
                    .unwrap()
                    .id
            }
            response => panic!("unexpected response: {response:?}"),
        };
        let original = latest(&engine, MailboxRole::Inbox);
        let mut written = quoted(&engine, original, QuoteKind::ForwardInline);
        written.to = vec![person(None, "carol@example.net")];
        written.text = written.text.map(|text| format!("See below{text}"));
        written.html = written.html.map(|html| format!("<p>See below</p>{html}"));
        let saved = save(&engine, &events, written, None);

        let mut edited = edit(&engine, DraftSource::Message(saved)).unwrap();
        // Nothing in the draft says which message it forwards.
        assert_eq!(edited.draft.forward_of, None);
        let quote = edited.unsigned.take().unwrap();
        edited.draft.text = Some(quote.text);
        edited.draft.html = Some(quote.html);
        edited.draft.identity = Some(work);
        edited.draft.expected_sender = Some(address.to_string());
        engine
            .execute(Command::SendMessage {
                draft: unchanged(&edited),
                replaces: edited.replaces,
            })
            .unwrap();
        until(&events, |event| matches!(event, Event::MessageSent { .. }));

        let state = smtp.0.lock().unwrap();
        let (_, wire) = state.sends.first().unwrap();
        let body = parse::body(MessageId::new(1), wire);
        for part in [body.text.unwrap(), body.html.unwrap()] {
            assert_eq!(part.matches("Work Desk").count(), 1, "{part}");
            assert!(!part.contains("Ada Lovelace"), "{part}");
            assert!(part.contains("Monday"), "{part}");
        }
    }
}

fn reviewed(engine: &Engine, source: ReplySource) -> ReplyActivity {
    let Response::ReplyActivity(activity) = engine.query(Query::ReplyActivity { source }).unwrap()
    else {
        panic!("expected reply evidence");
    };
    activity
}

#[test]
fn an_answer_saved_without_its_original_here_stays_in_its_thread() {
    let (fixture, _, smtp) = setup();
    fixture.server.deliver_raw(
        "Drafts",
        b"From: ada@example.com\r\nTo: bob@example.org\r\nSubject: Re: Plans\r\n\
In-Reply-To: <original@example.org>\r\nReferences: <older@example.org> <original@example.org>\r\n\
\r\nMy answer\r\n",
        seen(),
    );
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let saved = latest(&engine, MailboxRole::Drafts);

    let edited = edit(&engine, DraftSource::Message(saved)).unwrap();
    assert_eq!((edited.text.as_str(), &edited.html), ("My answer", &None));
    assert_eq!(edited.draft.reply_of, None);
    let review = reviewed(&engine, ReplySource::SavedDraft(saved));
    assert!(review.is_reply());
    assert_eq!(review.parent.as_deref(), Some("original@example.org"));
    assert!(!review.comparable);
    engine
        .execute(Command::SendReviewedReply {
            draft: unchanged(&edited),
            replaces: edited.replaces,
            reviewed: Box::new(review),
            timing: ReplyTiming::Now,
        })
        .unwrap();
    until(&events, |event| matches!(event, Event::MessageSent { .. }));

    let state = smtp.0.lock().unwrap();
    let (_, wire) = state.sends.first().unwrap();
    let listing = parse::listing(wire);
    assert_eq!(listing.in_reply_to, ["original@example.org"]);
    assert_eq!(
        listing.references,
        ["older@example.org", "original@example.org"]
    );
    assert!(fixture.storage.message_location(saved).unwrap().is_none());
}

#[test]
fn reviewed_saved_reply_retries_once_after_a_refused_outbox_snapshot() {
    let (fixture, account, smtp) = setup();
    fixture.server.deliver_raw(
        "Drafts",
        b"From: ada@example.com\r\nTo: bob@example.org\r\nSubject: Re: Plans\r\n\
In-Reply-To: <original@example.org>\r\n\r\nMy answer\r\n",
        seen(),
    );
    let (engine, _events) = start(&fixture, &smtp, Http::default());
    let saved = latest(&engine, MailboxRole::Drafts);
    let edited = edit(&engine, DraftSource::Message(saved)).unwrap();
    let now = fixture.clock.now();
    let at = now + 3600;
    // A clock change can put a new entry between two older entries.
    for (compose, time) in [(41, now), (42, now + 1)] {
        fixture.clock.set(time);
        engine
            .execute(Command::SendLater {
                draft: Draft {
                    compose: ComposeId(compose),
                    ..draft(account)
                },
                replaces: None,
                at,
                server_hold: false,
            })
            .unwrap();
        settled(&engine, account);
    }
    fixture.clock.set(now);
    let before = outbox(&engine);
    let review = reviewed(&engine, ReplySource::SavedDraft(saved));
    let submit = || {
        engine.execute(Command::SendReviewedReply {
            draft: unchanged(&edited),
            replaces: edited.replaces,
            reviewed: Box::new(review.clone()),
            timing: ReplyTiming::Later {
                at,
                server_hold: false,
            },
        })
    };
    let events = engine.subscribe();
    fixture.storage.fail_next_outbox_read();
    let result = submit();
    assert!(matches!(result, Err(Error::Storage(_))), "{result:?}");
    assert_eq!(outbox(&engine), before);
    assert!(fixture.storage.message_location(saved).unwrap().is_some());
    let notice = || {
        std::iter::from_fn(|| events.try_recv().ok()).find_map(|event| match event {
            Event::OutboxChanged(items) => Some(items),
            _ => None,
        })
    };
    assert!(notice().is_none());
    submit().unwrap();
    // The worker may immediately announce its own progress. The first
    // notification must already contain the complete, ordered queue.
    let queued = notice().unwrap();
    let [earlier, reply, later] = queued.as_slice() else {
        panic!("expected both previous entries and one reviewed reply");
    };
    assert_eq!(
        [earlier, later],
        [before.first().unwrap(), before.last().unwrap()]
    );
    assert_eq!(reply.compose, edited.draft.compose);
    assert_eq!(reply.queued_at, earlier.queued_at);
    assert!(reply.id > earlier.id);
    assert_eq!(reply.state, OutboxState::Queued);
    assert_eq!(outbox(&engine).len(), 3);
    assert!(smtp.0.lock().unwrap().sends.is_empty());
}

#[test]
fn restored_reply_catches_new_sent_copies_and_saved_answers_even_before_the_parent_syncs() {
    let (fixture, account, smtp) = setup();
    let deliver = |key: &str, parent: &str| {
        fixture.server.deliver_raw(
            "Drafts",
            format!("From: ada@example.com\r\nTo: bob@example.org\r\nMessage-ID: <{key}@example.org>\r\nSubject: Plans\r\nIn-Reply-To: <{parent}@example.org>\r\n\r\nMy answer\r\n").as_bytes(),
            seen(),
        );
    };
    deliver("first", "original");
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let first = latest(&engine, MailboxRole::Drafts);
    let edited = edit(&engine, DraftSource::Message(first)).unwrap();
    let read = |id| reviewed(&engine, ReplySource::SavedDraft(id));
    let baseline = read(first);
    assert!(baseline.sent.is_empty() && baseline.queued.is_empty() && !baseline.comparable);
    let submit = |reviewed| {
        engine.execute(Command::SendReviewedReply {
            draft: unchanged(&edited),
            replaces: edited.replaces,
            reviewed: Box::new(reviewed),
            timing: ReplyTiming::Later {
                at: 1_900_000_000,
                server_hold: false,
            },
        })
    };
    deliver("second", "original");
    fixture.server.deliver_raw(
        "Sent",
        b"Message-ID: <done@example.org>\r\nIn-Reply-To: <original@example.org>\r\nSubject: Resolved\r\n\r\nDone",
        seen(),
    );
    sync(&engine, &events, account);
    let second = latest(&engine, MailboxRole::Drafts);
    assert_ne!(first, second);
    assert!(matches!(submit(baseline), Err(Error::ReplyActivityChanged)));
    assert!(matches!(
        submit(read(second)),
        Err(Error::ReplyActivityChanged)
    ));
    assert!(outbox(&engine).is_empty());
    let fresh = read(first);
    assert_eq!(fresh.sent.len(), 1);
    assert!(!fresh.comparable);
    submit(fresh).unwrap();
    let id = outbox(&engine).first().unwrap().id;
    assert_eq!(read(second).queued, [id]);
    deliver("other", "different");
    fixture.server.deliver_raw("INBOX", ORIGINAL, unseen());
    sync(&engine, &events, account);
    let unrelated = latest(&engine, MailboxRole::Drafts);
    assert!(read(unrelated).queued.is_empty() && read(unrelated).sent.is_empty());
    assert!(read(second).comparable);
    let original = ReplySource::Original(latest(&engine, MailboxRole::Inbox));
    assert_eq!(reviewed(&engine, original).queued, [id]);
    fixture
        .storage
        .clone()
        .set_outbox_progress(id, Some(&OutboxState::Returned), Some(&OutboxPhase::Ready))
        .unwrap();
    assert!(read(second).queued.is_empty());
    assert!(reviewed(&engine, original).queued.is_empty());
    assert!(smtp.0.lock().unwrap().sends.is_empty());
}

#[test]
fn a_queued_or_returned_replacement_keeps_the_same_draft_from_being_sent_twice() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let saved = save(&engine, &events, draft(account), None);
    assert!(!reviewed(&engine, ReplySource::SavedDraft(saved)).is_reply());
    let mut newer = draft(account);
    newer.subject = "Revised plans".to_owned();
    engine
        .execute(Command::SendWithUndo {
            draft: newer,
            replaces: Some(saved),
            seconds: 60,
        })
        .unwrap();
    let queued = outbox(&engine).first().unwrap().id;
    let mut other = draft(account);
    other.compose = ComposeId(734);
    for returned in [false, true] {
        if returned {
            fixture
                .storage
                .clone()
                .set_outbox_progress(
                    queued,
                    Some(&OutboxState::Returned),
                    Some(&OutboxPhase::Ready),
                )
                .unwrap();
        }
        assert!(matches!(
            edit(&engine, DraftSource::Message(saved)),
            Err(Error::MessageBusy(id)) if id == saved
        ));
        for command in [
            Command::SendMessage {
                draft: other.clone(),
                replaces: Some(saved),
            },
            Command::SaveDraft {
                draft: other.clone(),
                replaces: Some(saved),
            },
        ] {
            assert!(matches!(
                engine.execute(command),
                Err(Error::MessageBusy(id)) if id == saved
            ));
        }
        assert_eq!(outbox(&engine).len(), 1);
        let replacement = edit(&engine, DraftSource::Outbox(queued)).unwrap();
        assert_eq!(replacement.draft.subject, "Revised plans");
        assert_eq!(replacement.replaces, Some(saved));
    }
    engine
        .execute(Command::TakeBackOutgoing { id: queued })
        .unwrap();
    assert!(edit(&engine, DraftSource::Message(saved)).is_ok());
    assert!(outbox(&engine).is_empty());
    assert!(smtp.0.lock().unwrap().sends.is_empty());
}

#[test]
fn a_waiting_message_is_edited_with_the_recipients_it_hides() {
    let (fixture, account, smtp) = setup();
    smtp.0
        .lock()
        .unwrap()
        .connect_errors
        .push_back(RemoteErrorKind::Unreachable);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let mut written = draft(account);
    written.html = Some("<p>Some body text</p>".to_owned());
    written.attachments = vec![file("notes.txt", "text/plain", None, b"the notes")];
    queue(&engine, written.clone());
    let id = failed(&events, FailureKind::Unavailable);

    let edited = edit(&engine, DraftSource::Outbox(id)).unwrap();

    assert_eq!(
        edited.draft.expected_mailbox,
        Some(
            fixture
                .storage
                .account(account)
                .unwrap()
                .unwrap()
                .mailbox_fingerprint()
        )
    );
    assert_eq!(edited.draft.to, written.to);
    assert_eq!(edited.draft.bcc, written.bcc);
    assert_eq!(edited.draft.attachments, written.attachments);
    assert_eq!(edited.html, written.html);
    assert_eq!(edited.replaces, None);
    // Reading it changes nothing: taking it back is the client's to do.
    assert_eq!(outbox(&engine).len(), 1);
}

#[test]
fn a_scheduled_message_is_edited_with_the_time_it_was_scheduled_for() {
    let (fixture, account, smtp) = setup();
    let (engine, _events) = start(&fixture, &smtp, Http::default());
    let at = fixture.clock.now() + 86_400;
    engine
        .execute(Command::SendLater {
            draft: draft(account),
            replaces: None,
            at,
            server_hold: false,
        })
        .unwrap();
    let id = outbox(&engine).first().unwrap().id;

    let edited = edit(&engine, DraftSource::Outbox(id)).unwrap();

    assert_eq!(
        edited.schedule,
        Some(ScheduledSend {
            at,
            server_hold: false
        })
    );
}

#[test]
fn an_entry_the_engine_made_itself_cannot_be_edited() {
    let (fixture, account, smtp) = setup();
    let (engine, _events) = start(&fixture, &smtp, Http::default());
    let mut written = draft(account);
    written.compose = ComposeId(0);
    engine
        .execute(Command::SendWithUndo {
            draft: written,
            replaces: None,
            seconds: 60,
        })
        .unwrap();
    let id = outbox(&engine).first().unwrap().id;

    let error = edit(&engine, DraftSource::Outbox(id)).unwrap_err();

    assert_eq!(Failure::from(error).kind, FailureKind::InvalidInput);
}

#[test]
fn an_entry_on_its_way_out_cannot_be_edited() {
    let (fixture, account, smtp) = setup();
    smtp.0
        .lock()
        .unwrap()
        .connect_errors
        .push_back(RemoteErrorKind::Unreachable);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    let id = failed(&events, FailureKind::Unavailable);
    fixture
        .storage
        .clone()
        .set_outbox_progress(
            id,
            Some(&OutboxState::Working),
            Some(&OutboxPhase::Submitting),
        )
        .unwrap();

    let error = edit(&engine, DraftSource::Outbox(id)).unwrap_err();

    assert_eq!(Failure::from(error).kind, FailureKind::Conflict);
    assert_eq!(outbox(&engine).len(), 1);
}

#[test]
fn an_encrypted_draft_opens_with_its_own_subject_or_not_at_all() {
    let (fixture, _, smtp) = setup();
    fixture.server.deliver_raw(
        "Drafts",
        b"From: ada@example.com\r\nTo: bob@example.org\r\nSubject: ...\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=c\r\n\r\n\
opaque\r\n",
        seen(),
    );
    let pgp = ScriptedPgp::default();
    let mut services = fixture.services();
    services.submitter = Box::new(smtp);
    services.crypto = Box::new(pgp.clone());
    let first_connect = fixture.server.hold_next_connect();
    let engine = Engine::new(services, manual_sync(50));
    let events = engine.subscribe();
    first_connect.send(()).unwrap();
    until(&events, |event| {
        matches!(
            event,
            Event::SyncStateChanged(AccountSync {
                state: SyncState::Idle,
                ..
            })
        )
    });
    let saved = latest(&engine, MailboxRole::Drafts);

    let error = edit(&engine, DraftSource::Message(saved)).unwrap_err();
    assert_eq!(Failure::from(error).kind, FailureKind::InvalidInput);

    pgp.opens_as(
        b"From: ada@example.com\r\nSubject: Secret plans\r\n\
Content-Type: text/plain; charset=utf-8; hp=\"cipher\"\r\n\r\nBurn this\r\n",
    );
    let edited = edit(&engine, DraftSource::Message(saved)).unwrap();
    assert_eq!(edited.draft.subject, "Secret plans");
    assert_eq!(edited.text, "Burn this");
    assert!(edited.draft.protection.unwrap().encrypt);
}
