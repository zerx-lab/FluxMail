//! A committed single submission is the acknowledgement to the editor.

use super::*;

fn submit(kind: OutboxKind, replace: bool) {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let replaces = replace.then(|| save_draft(&engine, &events, account, "Original", None));

    // Keep the worker from claiming the entry until the command has answered.
    let release = fixture.server.hold_next_list();
    fixture.server.clear_calls();
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    fixture
        .server
        .wait_for_calls("the listing", |calls| calls.contains(&Call::List));
    let notices = engine.subscribe();
    fixture.storage.fail_next_outbox_read();
    let draft = draft(account);
    let command = match kind {
        OutboxKind::Send => Command::SendMessage { draft, replaces },
        OutboxKind::SaveDraft => Command::SaveDraft { draft, replaces },
    };
    let result = engine.execute(command);
    let entries = fixture.storage.outbox(Some(account)).unwrap();
    let notice = notices.try_recv().ok();
    let snapshot = engine.query(Query::Outbox);
    release.send(()).unwrap();
    sync(&engine, &events, account);

    let [entry] = entries.as_slice() else {
        panic!("expected exactly one stored entry")
    };
    assert_eq!(entry.item.state, OutboxState::Queued);
    assert_eq!(entry.replaces, replaces);
    assert_eq!(
        smtp.0.lock().unwrap().sends.len(),
        usize::from(kind == OutboxKind::Send)
    );
    assert!(outbox(&engine).is_empty());
    assert!(
        result.is_ok(),
        "the queued entry was processed despite {result:?}"
    );
    assert!(matches!(snapshot, Err(Error::Storage(_))));
    assert_eq!(
        notice,
        Some(Event::OutboxUpserted(Box::new(entry.item.clone())))
    );
    if let Some(old) = replaces {
        assert!(fixture.storage.message_location(old).unwrap().is_none());
    }
    let outcomes: Vec<_> = std::iter::from_fn(|| notices.try_recv().ok())
        .filter(|event| matches!(event, Event::MessageSent { .. } | Event::DraftSaved { .. }))
        .collect();
    let id = entry.item.id;
    let expected = match kind {
        OutboxKind::Send => Event::MessageSent { id, account },
        OutboxKind::SaveDraft => Event::DraftSaved {
            id,
            compose: entry.item.compose,
            message: latest(&engine, MailboxRole::Drafts),
        },
    };
    assert_eq!(outcomes, [expected]);
}

#[test]
fn a_committed_send_is_acknowledged_even_if_the_outbox_cannot_be_listed() {
    submit(OutboxKind::Send, false);
}

#[test]
fn a_replacement_is_acknowledged_even_if_the_outbox_cannot_be_listed() {
    submit(OutboxKind::SaveDraft, true);
    submit(OutboxKind::Send, true);
}

#[test]
fn a_refused_write_leaves_the_original_draft_and_announces_no_send() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let old = save_draft(&engine, &events, account, "Original", None);
    let notices = engine.subscribe();
    let draft = draft(account);
    fixture.storage.refuse_next_enqueue(draft.compose);
    assert!(matches!(
        engine.execute(Command::SendMessage {
            draft,
            replaces: Some(old)
        }),
        Err(Error::Storage(_))
    ));
    sync(&engine, &events, account);
    assert!(outbox(&engine).is_empty());
    assert_eq!(latest(&engine, MailboxRole::Drafts), old);
    assert!(smtp.0.lock().unwrap().sends.is_empty());
    assert!(std::iter::from_fn(|| notices.try_recv().ok()).all(|event| {
        event.outbox_items().is_empty() && !matches!(event, Event::MessageSent { .. })
    }));
}
