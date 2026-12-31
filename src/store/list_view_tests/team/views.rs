//! A person may use one login for a team inbox and their own mailbox.
//! Switch, switch back, and remove the entire account as distinct actions.
use super::*;
use crate::{
    attachment_search,
    store::task_views::{Filters, Period, Preset},
};

static VERIFIED: AtomicBool = AtomicBool::new(false);
static PRIMARY_CHECKS: AtomicU32 = AtomicU32::new(0);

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
    on_host_event("verify-primary-views", move |action| {
        let action = action.as_str().unwrap().to_owned();
        store.run_operation(async move {
            check_primary(store, &action).await;
            PRIMARY_CHECKS.fetch_add(1, Ordering::SeqCst);
        });
    });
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

async fn check_primary(store: Store, action: &str) {
    use crate::store::{
        claims::Line,
        task_templates::{Action, Template},
    };
    use fluxmail_proto::Expense;

    if action == "unbound" {
        assert!(store.task_scope(ACCOUNT).is_none());
        assert!(store.attachment_filter_scope(Some(ACCOUNT)).is_none());
        return;
    }
    if action == "refresh" {
        store.transfer_mailbox(ACCOUNT).await.unwrap();
    }
    let key = store.task_scope(ACCOUNT).unwrap();
    let files = store.attachment_filter_scope(Some(ACCOUNT)).unwrap();
    if action == "save" {
        save_views(store);
        store
            .change_task_template(
                &key,
                None,
                Some(Template {
                    name: "Procurement".into(),
                    project: "Private".into(),
                    sender: "jo@example.org".into(),
                    phrase: String::new(),
                    actions: vec![Action {
                        title: "Compare quotes".into(),
                        person: String::new(),
                    }],
                }),
            )
            .unwrap();
        store
            .create_claim(
                ACCOUNT,
                100,
                vec![Line {
                    message: MESSAGE,
                    date: 90,
                    invoice_count: 1,
                    receipt: Expense {
                        hundredths: Some(200),
                        currency: "USD".into(),
                        ..Default::default()
                    },
                    returned: false,
                    payments: vec![],
                }],
            )
            .unwrap();
    }
    let count = usize::from(matches!(action, "save" | "restore"));
    assert_eq!(store.task_views(&key).len(), count);
    assert_eq!(store.attachment_filters(&files).len(), count);
    assert_eq!(store.task_templates(&key).len(), count);
    assert_eq!(store.claim_batches(ACCOUNT).unwrap().len(), count);
}

#[test]
fn the_primary_resolves_to_the_same_local_books_as_an_explicit_jmap_mailbox() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    let check = |app: &mut Headless, action: &str| {
        let pass = PRIMARY_CHECKS.load(Ordering::SeqCst);
        app.send_host_event("verify-primary-views", json!(action))
            .unwrap();
        app.wait_until("primary scoped", GONE, |_| {
            PRIMARY_CHECKS.load(Ordering::SeqCst) > pass
        })
        .unwrap();
    };
    let default = |app: &mut Headless, id: &str| {
        app.send_host_event("group-primary", json!(id)).unwrap();
        app.send_host_event("search-provider", json!("jmap"))
            .unwrap();
        app.wait(Duration::from_millis(50)).unwrap();
    };
    default(&mut app, "first");
    check(&mut app, "save");
    update(&mut app, "second", "Ada");
    check(&mut app, "hidden");
    default(&mut app, "third");
    check(&mut app, "hidden");
    update(&mut app, "first", "Ada");
    check(&mut app, "restore");
    default(&mut app, "first");
    check(&mut app, "restore");
    app.send_host_event("group-primary", json!("third"))
        .unwrap();
    check(&mut app, "refresh");
    update(&mut app, "second", "Ada");
    app.send_host_event("group-primary", json!(null)).unwrap();
    app.send_host_event("search-provider", json!("jmap"))
        .unwrap();
    check(&mut app, "unbound");
}
