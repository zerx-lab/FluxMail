//! A person may use one login for a team inbox and their own mailbox.
//! Switch, switch back, and remove the entire account as distinct actions.
use super::*;
use crate::{
    attachment_search,
    store::task_views::{Filters, Period, Preset},
};

static VERIFIED: AtomicBool = AtomicBool::new(false);

fn preset() -> Preset {
    Preset {
        name: "On call".into(),
        filters: Filters {
            period: Period::Today,
            project: Some("Support desk".into()),
            person: None,
            owner: None,
            text: "Critical".into(),
        },
    }
}

fn save_views(store: Store) {
    let tasks = store.task_scope(ACCOUNT).unwrap();
    let files = store.attachment_filter_scope(Some(ACCOUNT)).unwrap();
    store
        .change_task_view(&tasks, None, Some(preset()))
        .unwrap();
    store
        .change_attachment_filter(
            &files,
            "Invoices".into(),
            None,
            Some(attachment_search::Filters {
                query: "type:pdf".into(),
                period: attachment_search::Period::Week,
                ..Default::default()
            }),
        )
        .unwrap();
}

fn verify_switch(store: Store) {
    let tasks = store.task_scope(ACCOUNT).unwrap();
    let files = store.attachment_filter_scope(Some(ACCOUNT)).unwrap();
    save_views(store);
    let check = |count| {
        assert_eq!(store.task_views(&tasks).len(), count);
        assert_eq!(store.attachment_filters(&files).len(), count);
    };
    check(1);
    store.apply(Event::AccountUpdated(mailbox("second", "Ada")));
    check(0);
    assert!(
        store
            .change_task_view(&tasks, Some(&preset()), None)
            .is_err()
    );
    assert!(
        store
            .change_attachment_filter(&files, "Invoices".into(), None, None)
            .is_err()
    );
    save_views(store);
    store.apply(Event::AccountUpdated(mailbox("first", "Ada")));
    check(1);
    assert!(store.task_views(&tasks).first() == Some(&preset()));
    assert_eq!(
        store
            .attachment_filters(&files)
            .first()
            .unwrap()
            .filters
            .period,
        attachment_search::Period::Week
    );
    store.apply(Event::AccountRemoved { id: ACCOUNT });
    store.apply(Event::AccountAdded(mailbox("first", "Ada")));
    check(0);
    store.apply(Event::AccountUpdated(mailbox("second", "Ada")));
    assert!(
        store
            .task_views(&store.task_scope(ACCOUNT).unwrap())
            .is_empty()
    );
}

pub(super) fn fixture(store: Store) {
    on_host_event("verify-switch-views", move |_| {
        verify_switch(store);
        VERIFIED.store(true, Ordering::SeqCst);
    });
}

#[test]
fn saved_filters_survive_a_delegated_switch_and_disappear_on_account_removal() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    update(&mut app, "first", "Ada");
    VERIFIED.store(false, Ordering::SeqCst);
    app.send_host_event("verify-switch-views", json!(null))
        .unwrap();
    app.wait_until("switch verified", GONE, |_| VERIFIED.load(Ordering::SeqCst))
        .unwrap();
}
