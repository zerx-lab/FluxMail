//! Exercise the real storage journal, including a refused index write
//! after the replacement parts have been staged.
use super::*;
use crate::store::{claims::Batch, mailbox_scope::MailboxKey};
use nsh_core::storage::{QUOTA, Storage as Prefs, StorageBackend, StorageChange};
use nsh_engine::FileStorage;
use std::{collections::BTreeMap, sync::Arc};

const ROOT: &str = "fluxmail.expense_history.v1";

struct RefuseIndex(Arc<FileStorage>);

impl StorageBackend for RefuseIndex {
    fn load(&self) -> Result<BTreeMap<String, String>, String> {
        self.0.load()
    }

    fn write(&self, change: StorageChange) -> Result<(), String> {
        if let StorageChange::Set(key, text) = &change
            && key == ROOT
            && text.starts_with('{')
        {
            return Err("test refused the new index".into());
        }
        self.0.write(change)
    }
}

fn line() -> Line {
    Line {
        message: MESSAGE,
        date: 90,
        invoice_count: 1,
        returned: false,
        payments: vec![],
        receipt: Expense {
            number: "8".repeat(80),
            hundredths: Some(100),
            currency: "USD".into(),
            ..Default::default()
        },
    }
}

fn full_legacy() -> String {
    let mut batches = ["old", "recent"].map(|id| {
        serde_json::from_value::<Batch>(json!({
            "id": id, "account": ACCOUNT, "scope": MailboxKey::of(&mailbox("first", "Ada")),
            "created": 100, "lines": [], "deliveries": []
        }))
        .unwrap()
    });
    let bytes = 4 * 1024 * 1024 - 1;
    let count = (bytes - serde_json::to_vec(&batches).unwrap().len())
        / (serde_json::to_vec(&line()).unwrap().len() + 1)
        / batches.len();
    for batch in &mut batches {
        batch.lines = vec![line(); count];
    }
    let left = bytes - serde_json::to_vec(&batches).unwrap().len();
    batches
        .first_mut()
        .unwrap()
        .lines
        .first_mut()
        .unwrap()
        .receipt
        .number
        .push_str(&"9".repeat(left));
    let data = serde_json::to_string(&batches).unwrap();
    assert_eq!(data.len(), bytes);
    data
}

pub(super) const PADDING: &str = "test.padding";

pub(super) fn leave_free(bytes: usize) {
    let used: usize = Prefs::get_all_keys()
        .iter()
        .map(|key| key.len() + Prefs::get_item(key).unwrap().len())
        .sum();
    Prefs::set_item(PADDING, "x".repeat(QUOTA - used - PADDING.len() - bytes)).unwrap();
}

pub(super) fn fixture(store: Store) {
    on_host_event("exercise-claim-history", move |action| {
        let action = action.as_str().unwrap();
        let batches = || store.claim_batches(ACCOUNT);
        let add = || store.create_claim(ACCOUNT, 101, vec![line()]);
        if action == "refuse" {
            // The idle inbox must not have read the register at startup.
            Prefs::set_item(ROOT, full_legacy()).unwrap();
        }
        if action == "missing" {
            Prefs::remove_item(ROOT);
        }
        if matches!(action, "damaged" | "missing") {
            assert!(batches().is_err());
            assert!(add().is_err());
            return;
        }
        let rows = batches().unwrap();
        let latest = rows.first().unwrap();
        assert_eq!(latest.id, "recent");
        let paid = || {
            batches()
                .unwrap()
                .first()
                .unwrap()
                .lines
                .first()
                .unwrap()
                .paid()
        };
        if action == "removed" {
            assert_eq!(rows.len(), 1);
            assert_eq!(paid(), 50);
            return;
        }
        let [_, old] = rows.as_slice() else {
            panic!("missing a legacy batch")
        };
        assert_eq!(old.id, "old");
        assert!(old.lines.len() > 7000);
        assert_eq!(old.lines.len(), latest.lines.len());
        assert_eq!(old.lines.first().unwrap().paid(), 0);
        if action == "full" {
            assert_eq!(paid(), 50);
            // A compressible new batch cannot consume the edit reserve.
            let mut extra = line();
            extra.receipt.number = "1".repeat(4 * 1024 * 1024 - 8192);
            assert!(matches!(
                store.create_claim(ACCOUNT, 101, vec![extra]),
                Err(Message::Label("finance.history.full"))
            ));
            leave_free(0);
            assert!(matches!(add(), Err(Message::Label("finance.history.full"))));
            assert!(batches().unwrap() == rows);
            Prefs::remove_item(PADDING);
            store.remove_claim(old).unwrap();
            return;
        }
        let before = if action == "migrate" { 25 } else { 0 };
        assert_eq!(paid(), before);
        let pay = || store.revise_claim(latest, |lines| lines.first_mut().unwrap().pay(25, 101));
        if action == "refuse" {
            assert!(matches!(
                pay(),
                Err(Message::Label("finance.history.error"))
            ));
            assert_eq!(paid(), 0);
        } else {
            if action == "packed" {
                // Not enough room to duplicate even one packed batch.
                leave_free(4096);
            }
            pay().unwrap();
            if action == "packed" {
                Prefs::remove_item(PADDING);
                assert!(Prefs::get_item(ROOT).unwrap().starts_with("z:"));
            }
            assert!(matches!(
                pay(),
                Err(Message::Label("finance.history.changed"))
            ));
            assert_eq!(paid(), before + 25);
        }
    });
}

#[test]
fn a_full_legacy_register_survives_failed_migration_quota_and_restart() {
    let dir = tempdir().unwrap();
    drop(start(dir.path()));
    for action in [
        "refuse", "packed", "migrate", "full", "removed", "damaged", "missing",
    ] {
        let mut config = EngineConfig::new(crate::configure_root(Root::of::<ListApp>()));
        config.data_dir = Some(dir.path().to_owned());
        if action == "refuse" {
            config.storage = Some(Arc::new(RefuseIndex(FileStorage::open(dir.path()))));
        }
        if action == "damaged" {
            let disk = FileStorage::open(dir.path());
            let mut entries = disk.load().unwrap();
            let index: serde_json::Value =
                serde_json::from_str(&entries.remove(ROOT).unwrap()).unwrap();
            let key = index.pointer("/parts/0").unwrap().as_str().unwrap();
            disk.write(StorageChange::Set(key.into(), "z:bad".into()))
                .unwrap();
        }
        let mut app = Headless::start(config).unwrap();
        app.wait_for(&format!("id:pane-mailbox >> text:{SUBJECT}"))
            .unwrap();
        update(&mut app, "first", "Ada");
        app.send_host_event("exercise-claim-history", json!(action))
            .unwrap();
    }
    let disk = FileStorage::open(dir.path());
    let entries = disk.load().unwrap();
    assert!(entries.values().any(|v| v == "z:bad"));
}
