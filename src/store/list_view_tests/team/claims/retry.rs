//! A full device or a refused write must not break the link between
//! a real delivery and its claim, even when the queue row disappears.
use super::*;
use nsh_core::storage::{Storage as Prefs, StorageBackend, StorageChange};
use nsh_engine::FileStorage;
use std::{collections::BTreeMap, sync::Arc};

static CHECKED: AtomicBool = AtomicBool::new(false);
static REFUSE: AtomicBool = AtomicBool::new(false);

struct Device(Arc<FileStorage>);

impl StorageBackend for Device {
    fn load(&self) -> Result<BTreeMap<String, String>, String> {
        self.0.load()
    }

    fn write(&self, change: StorageChange) -> Result<(), String> {
        if let StorageChange::Set(key, _) = &change
            && key.starts_with("fluxmail.expense_history.")
            && REFUSE.load(Ordering::SeqCst)
        {
            return Err("device refused the update".into());
        }
        self.0.write(change)
    }
}

fn check(store: Store, expected: &[Stage]) {
    let batches = store.claim_batches(ACCOUNT).unwrap();
    assert_eq!(batches.len(), 2);
    let current = batches.first().unwrap();
    assert_eq!(current.deliveries.len(), expected.len());
    assert_eq!(current.lines.first().unwrap().paid(), 0);
    assert!(
        current
            .deliveries
            .iter()
            .map(|d| d.stage)
            .eq(expected.iter().copied())
    );
    assert!(batches.last().unwrap().deliveries.is_empty());
}

pub(super) fn fixture(store: Store) {
    on_host_event("retry-claim-log", move |restart| {
        if restart.as_bool() == Some(true) {
            check(store, &[Stage::Sent, Stage::Canceled]);
            return;
        }
        store.run_operation(async move {
            start_batch(store).await;
            let (sender, track) = start_batch(store).await;
            let send = |id| queued(store, &track, &sender, id);

            capacity::leave_free(0);
            let first = send(105);
            assert!(store.claim_history_unsaved());
            Prefs::remove_item(capacity::PADDING);
            // A repeat of exactly the same row can finally be saved.
            for _ in 0..2 {
                store.apply(Event::OutboxChanged(vec![first.clone()]));
            }
            check(store, &[Stage::Queued]);
            assert!(!store.claim_history_unsaved());

            REFUSE.store(true, Ordering::SeqCst);
            store.apply(Event::MessageSent {
                id: first.id,
                account: ACCOUNT,
            });
            assert!(store.claim_history_unsaved());
            REFUSE.store(false, Ordering::SeqCst);
            store.apply(Event::OutboxChanged(Vec::new()));
            check(store, &[Stage::Sent]);
            assert!(!store.claim_history_unsaved());

            // The first observation and the terminal event both happen
            // while offline storage refuses updates. The row then vanishes.
            REFUSE.store(true, Ordering::SeqCst);
            let second = send(106);
            store.apply(Event::OutboxChanged(Vec::new()));
            store.apply(Event::OutgoingCanceled {
                id: second.id,
                account: ACCOUNT,
            });
            assert!(store.claim_history_unsaved());
            // A refused manual payment must never hitch a ride on the retry.
            let rows = store.claim_batches(ACCOUNT).unwrap();
            assert!(
                store
                    .revise_claim(rows.first().unwrap(), |lines| {
                        lines.first_mut().unwrap().pay(10, 102)
                    })
                    .is_err()
            );
            store.apply(Event::MessageSent {
                id: second.id,
                account: ACCOUNT,
            });
            check(store, &[Stage::Sent, Stage::Canceled]);
            CHECKED.store(true, Ordering::SeqCst);
        });
    });
}

#[test]
fn delivery_updates_survive_refused_writes_and_an_empty_queue() {
    let dir = tempdir().unwrap();
    drop(start(dir.path()));
    let mut config = EngineConfig::new(crate::configure_root(Root::of::<ListApp>()));
    config.data_dir = Some(dir.path().to_owned());
    config.storage = Some(Arc::new(Device(FileStorage::open(dir.path()))));
    let mut app = Headless::start(config).unwrap();
    app.wait_for(&format!("id:pane-mailbox >> text:{SUBJECT}"))
        .unwrap();
    update(&mut app, "first", "Ada");
    CHECKED.store(false, Ordering::SeqCst);
    app.send_host_event("retry-claim-log", json!(false))
        .unwrap();
    app.wait_until("recovered delivery log", GONE, |_| {
        CHECKED.load(Ordering::SeqCst)
    })
    .unwrap();
    app.press("role:button[Mail organizer]").unwrap();
    app.press("role:button[Receipts]").unwrap();
    app.press("role:button[Claim history]").unwrap();
    let retry = "role:button[Retry saving history]";
    app.wait_for(retry).unwrap();
    app.press(retry).unwrap();
    app.settle();
    assert!(app.screen().matches(retry).unwrap());
    REFUSE.store(false, Ordering::SeqCst);
    app.press(retry).unwrap();
    app.settle();
    assert!(!app.screen().matches(retry).unwrap());
    assert!(
        !app.shows("Some claim history updates are only in memory. Save them before quitting.")
    );
    assert!(!app.shows("Couldn’t read or save local claim history."));
    drop(app);
    let mut app = reopen_list(dir.path(), Idiom::Desktop);
    app.wait_for(&format!("id:pane-mailbox >> text:{SUBJECT}"))
        .unwrap();
    update(&mut app, "first", "Ada");
    app.send_host_event("retry-claim-log", json!(true)).unwrap();
}
