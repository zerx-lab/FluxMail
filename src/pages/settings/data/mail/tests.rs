//! Exercise the same reactive selectors as the transfer form while data
//! arrives, changes order and disappears underneath an open page.

use super::*;
use nsh_engine::{EngineConfig, Root};
use nsh_testing::Headless;

#[component]
fn SelectionProbe() -> impl IntoElement {
    let ada = AccountId::new(1);
    let grace = AccountId::new(2);
    let folder = MailboxId::new(10);
    let stage = signal(0_u8);
    let picked_account = signal(None::<AccountId>);
    let picked_folder = signal(None::<MailboxId>);
    let accounts = computed(move || {
        let a = (ada, SharedString::from("Ada"));
        let g = (grace, SharedString::from("Grace"));
        match stage.get() {
            1 => vec![a, g],
            2..=5 => vec![g, a],
            6..=7 => vec![g],
            _ => vec![],
        }
    });
    let folders = computed(move || {
        if stage.get() == 3 {
            vec![(folder, SharedString::from("Receipts"))]
        } else {
            Vec::new()
        }
    });
    let selected = active_account(accounts, picked_account);
    let target = active_target(selected, folders, picked_folder);
    view()
        .child(text(move || match target.get() {
            Some(Target::Account { name, .. }) => format!("All of {name}"),
            Some(Target::Folder { name, .. }) => format!("Only {name}"),
            None => "No target".to_owned(),
        }))
        .child(
            ui::button(Variant::Outline, || "Next".to_owned()).on_press(move || {
                batch(|| {
                    let next = stage.get_untracked() + 1;
                    match next {
                        3 => picked_folder.set(Some(folder)),
                        5 => picked_folder.set(None),
                        7 => picked_account.set(Some(grace)),
                        _ => {}
                    }
                    stage.set(next);
                });
            }),
        )
}

#[test]
fn a_vanished_selection_never_expands_to_an_account_or_falls_back_to_another() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = EngineConfig::new(crate::configure_root(Root::of::<SelectionProbe>()));
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for("No target").unwrap();
    for expected in [
        "All of Ada",
        "All of Ada",
        "Only Receipts",
        "No target",
        "All of Ada",
        "No target",
        "All of Grace",
        "No target",
    ] {
        app.press("role:button[Next]").unwrap();
        app.wait_for(expected).unwrap();
    }
}
