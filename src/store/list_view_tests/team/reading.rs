//! The backend has already read the old message. Hold its answer just
//! long enough for the UI to see a change, keeping the same local ids.

use super::*;
use crate::nav::{ComposeRequest, Nav};
use fluxmail_proto::{EditableDraft, IdentityId};

const MOVED: &str = "text:/The mailbox changed while the message was loading/";
const SUBJECT_FIELD: &str = "label:Subject";

#[derive(Clone, Copy, PartialEq)]
enum Read {
    SwitchBack,
    Foreign,
    BeforeIdentities,
    Identities,
    Rename,
    Retry,
}

thread_local! {
    static PENDING: Cell<Option<(Store, Read)>> = const { Cell::new(None) };
}

pub(super) fn fixture(store: Store) {
    let nav = use_context::<Nav>().unwrap();
    on_host_event("open-reviewed-source", move |data| {
        let action = data.as_str().unwrap();
        let read = match action {
            "outbox" => Read::BeforeIdentities,
            "foreign" => Read::Foreign,
            "rename" => Read::Rename,
            _ => Read::SwitchBack,
        };
        PENDING.set(Some((store, read)));
        match action {
            "reply" => nav.open_compose(ComposeRequest::Reply(MESSAGE, Some("My reply".into()))),
            "outbox" => store.run_operation(async move {
                let result = crate::pages::edit_outgoing(store, nav, OutboxId::new(7), || {}).await;
                if let Err(error) = result {
                    store.report("compose.edit.failed", error);
                }
            }),
            _ => crate::pages::edit_draft(store, nav, MESSAGE),
        }
    });
}

fn switch_back(store: Store) {
    store.apply(Event::AccountUpdated(mailbox("second", "Ada")));
    store.apply(Event::AccountUpdated(mailbox("first", "Ada")));
}

pub(in crate::store::list_view_tests) fn response(query: &Query) -> Option<Response> {
    let (store, read) = PENDING.get()?;
    let compose = match query {
        Query::QuotedDraft { request } => request.compose,
        Query::EditableDraft { compose, .. } => *compose,
        Query::Identities if read == Read::Identities => {
            PENDING.set(None);
            switch_back(store);
            return None;
        }
        _ => return None,
    };
    PENDING.set(None);
    let mut draft = crate::nav::new_draft(compose, ACCOUNT);
    draft.identity = Some(IdentityId::new(1));
    draft.expected_sender = Some("ada@example.org".to_owned());
    draft.subject = "Reviewed subject".to_owned();
    let source = if read == Read::Foreign {
        "second"
    } else {
        "first"
    };
    draft.expected_mailbox = Some(mailbox(source, "Ada").mailbox_fingerprint());
    match read {
        Read::SwitchBack => {
            switch_back(store);
            if matches!(query, Query::QuotedDraft { .. }) {
                PENDING.set(Some((store, Read::Retry)));
            }
        }
        Read::BeforeIdentities => PENDING.set(Some((store, Read::Identities))),
        Read::Rename => store.apply(Event::AccountUpdated(mailbox("first", "Ada renamed"))),
        _ => {}
    }
    Some(if matches!(query, Query::QuotedDraft { .. }) {
        Response::QuotedDraft {
            draft,
            unsigned: None,
        }
    } else {
        Response::EditableDraft(Box::new(EditableDraft {
            draft,
            text: "Previously saved".into(),
            html: None,
            replaces: None,
            unsigned: None,
            schedule: None,
        }))
    })
}

fn read(data: &Path, action: &str) -> Headless {
    let mut note = newsletter("sky.example.org", SUBJECT);
    note.raw = Some(b"Subject: Dome schedule\r\n\r\nReady".to_vec());
    let mut app = start_with(data, Some(note));
    app.wait_for("id:pane-mailbox >> text:Dome schedule")
        .unwrap();
    update(&mut app, "first", "Ada");
    app.send_host_event("open-reviewed-source", json!(action))
        .unwrap();
    app
}

#[test]
fn a_quote_cannot_cross_a_delegation_switch_and_back_but_can_be_retried() {
    let dir = tempdir().unwrap();
    let mut app = read(dir.path(), "reply");
    app.wait_for(MOVED).unwrap();
    assert!(!app.screen().matches(SUBJECT_FIELD).unwrap());
    app.press("role:button[Try again]").unwrap();
    app.wait_for(SUBJECT_FIELD).unwrap();
    assert_eq!(
        app.screen().input_text(SUBJECT_FIELD).unwrap(),
        Some("Reviewed subject")
    );
    app.wait_for("text:/My reply/").unwrap();
}

#[test]
fn opening_saved_mail_checks_the_source_before_and_after_an_identity_read() {
    for action in ["saved", "foreign", "outbox"] {
        let dir = tempdir().unwrap();
        let mut app = read(dir.path(), action);
        app.wait_for(MOVED).unwrap();
        assert!(!app.screen().matches(SUBJECT_FIELD).unwrap(), "{action}");
        assert!(!app.screen().shows("Previously saved"), "{action}");
    }
}

#[test]
fn renaming_the_account_during_a_read_keeps_the_saved_message_editable() {
    let dir = tempdir().unwrap();
    let mut app = read(dir.path(), "rename");
    app.wait_for(SUBJECT_FIELD).unwrap();
    assert_eq!(
        app.screen().input_text(SUBJECT_FIELD).unwrap(),
        Some("Reviewed subject")
    );
    app.wait_for("text:/Previously saved/").unwrap();
    assert!(app.screen().enabled("role:button[Save draft]").unwrap());
}
