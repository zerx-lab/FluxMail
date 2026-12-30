//! Saving the settings to a file, and choosing one to restore.

use nsh_core::{file_dialog::FileFilter, prelude::*};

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
            let picked = file_dialog()
                .title(nsh_core::t!("data.restore.title"))
                .button_label(nsh_core::t!("data.restore.choose"))
                .filter(backup_filter())
                .open_file()
                .await
                .map_err(Message::Unavailable)?;
            if let Some(path) = picked {
                let backup = store.open_backup(path).await?;
                restoring.try_set(Some(backup));
            }
            Ok(())
        });
    };
    let form = if can_save_files() {
        save_rows(store, picker)
    } else {
        ui::form().row(ui::note(tr("data.backup.phone")))
    };
    ui::form_section(
        tr("data.backup.title"),
        form.row(
            ui::setting(tr("data.restore.row")).control(
                ui::button(Variant::Outline, tr("data.restore.open"))
                    .disabled(move || picker.blocked())
                    .on_press(choose),
            ),
        )
        .row_when(move || picker.failed(), move || picker.feedback())
        .overlay(when(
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

/// What a backup holds beyond the settings, and the button that saves it.
fn save_rows(store: Store, picker: Picker) -> ui::Form {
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
            let picked = file_dialog()
                .title(nsh_core::t!("data.backup.title"))
                .button_label(nsh_core::t!("data.backup.submit"))
                .file_name("fluxmail-backup.json")
                .filter(backup_filter())
                .save_file()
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
    ui::form()
        .row(ui::switch_row(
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
        .row_when(
            move || with_keys.get(),
            move || {
                ui::cross_fade(
                    view()
                        .gap_3()
                        .child(
                            ui::text_field("data.backup.passphrase", passphrase)
                                .masked()
                                .inline(),
                        )
                        .child(
                            ui::text_field("data.backup.repeat", repeated)
                                .masked()
                                .inline(),
                        )
                        .child(when(
                            move || repeated.with(|text| !text.is_empty()) && !matches(),
                            || ui::inline_error(tr("data.backup.mismatch")),
                        )),
                )
            },
        )
        .row(
            ui::setting(tr("data.backup.row"))
                .hint(tr("data.backup.contents"))
                .control(
                    ui::button(Variant::Primary, tr("data.backup.save"))
                        .disabled(move || picker.blocked() || !ready())
                        .on_press(save),
                ),
        )
}
