//! Saving the settings to a file, and choosing one to restore.

use nsh_core::{
    element::{pick_paths, pick_save_path},
    file_dialog::{FileFilter, OpenDialog, SaveDialog},
    prelude::*,
};

use super::{Picker, restore};
use crate::{
    i18n::tr,
    store::{BackupFile, Message, Store},
    ui::{self, Variant, reader::can_save_files},
};

fn backup_filter() -> FileFilter {
    FileFilter::new(nsh_core::t!("data.backup.format"), ["json"])
}

pub(super) fn section(store: Store) -> impl IntoElement {
    let picker = Picker::new(store);
    let restoring = signal(None::<BackupFile>);
    let choose = move || {
        picker.run(async move {
            let picked = pick_paths(
                OpenDialog::files()
                    .title(nsh_core::t!("data.restore.title"))
                    .button_label(nsh_core::t!("data.restore.choose"))
                    .filter(backup_filter()),
            )
            .await
            .map_err(Message::Unavailable)?;
            if let Some(path) = picked.and_then(|paths| paths.into_iter().next()) {
                let backup = store.open_backup(path).await?;
                restoring.try_set(Some(backup));
            }
            Ok(())
        });
    };
    ui::section(
        tr("data.backup.title"),
        view()
            .gap_4()
            .child(
                view()
                    .gap_2()
                    .child(ui::note(tr("data.backup.includes")))
                    .child(ui::note(tr("data.backup.excludes"))),
            )
            .child(if can_save_files() {
                save_form(store, picker).into_element()
            } else {
                ui::note(tr("data.backup.phone")).into_element()
            })
            .child(
                ui::button(Variant::Outline, tr("data.restore.open"))
                    .self_start()
                    .disabled(move || picker.blocked())
                    .on_press(choose),
            )
            .child(picker.feedback())
            .child(when(
                move || restoring.with(Option::is_some),
                move || {
                    restoring.get_untracked().map(|backup| {
                        // A restore may end after the page is gone.
                        restore::dialog(store, backup, move || {
                            restoring.try_set(None);
                        })
                    })
                },
            )),
    )
}

fn save_form(store: Store, picker: Picker) -> impl IntoElement {
    let with_keys = signal(false);
    let passphrase = signal(String::new());
    let repeated = signal(String::new());
    let matches = move || passphrase.with(|first| repeated.with(|second| first == second));
    let ready = move || !with_keys.get() || (passphrase.with(|text| !text.is_empty()) && matches());
    let save = move || {
        if !untracked(ready) {
            return;
        }
        let secret = with_keys
            .get_untracked()
            .then(|| passphrase.get_untracked());
        picker.run(async move {
            let picked = pick_save_path(
                SaveDialog::new()
                    .title(nsh_core::t!("data.backup.title"))
                    .button_label(nsh_core::t!("data.backup.submit"))
                    .file_name("fluxmail-backup.json")
                    .filter(backup_filter()),
            )
            .await
            .map_err(Message::Unavailable)?;
            if let Some(path) = picked {
                store.back_up(path, secret);
                batch(|| {
                    passphrase.try_set(String::new());
                    repeated.try_set(String::new());
                });
            }
            Ok(())
        });
    };
    view()
        .gap_4()
        .child(ui::switch_row(
            "data.backup.keys",
            Some("data.backup.keys_hint"),
            move || with_keys.get(),
            move |next| {
                batch(|| {
                    with_keys.set(next);
                    passphrase.set(String::new());
                    repeated.set(String::new());
                });
            },
        ))
        .child(when(
            move || with_keys.get(),
            move || {
                ui::cross_fade(
                    view()
                        .gap_3()
                        .child(ui::text_field("data.backup.passphrase", passphrase).masked())
                        .child(ui::text_field("data.backup.repeat", repeated).masked())
                        .child(when(
                            move || repeated.with(|text| !text.is_empty()) && !matches(),
                            || ui::inline_error(tr("data.backup.mismatch")),
                        )),
                )
            },
        ))
        .child(
            ui::button(Variant::Primary, tr("data.backup.save"))
                .self_start()
                .disabled(move || picker.blocked() || !ready())
                .on_press(save),
        )
}
