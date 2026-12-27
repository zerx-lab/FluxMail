//! What a chosen backup would change, and the go-ahead to restore it.

use nsh_core::prelude::*;

use super::form_dialog;
use crate::{
    i18n::tr,
    store::{BackupFile, Message, Store},
    ui::{self, Variant},
};

pub(super) fn dialog(
    store: Store,
    backup: BackupFile,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let passphrase = signal(String::new());
    let running = signal(false);
    let issue = signal(None::<Message>);
    // Another passphrase is another attempt.
    effect(move || {
        passphrase.with(|_| ());
        issue.set(None);
    });
    let secret_keys = backup.secret_keys;
    let name = SharedString::from(backup.name.clone());
    let accounts = backup.accounts.iter().cloned().map(|address| {
        let title = address.to_string();
        ui::setting(move || title.clone()).control(ui::note(move || {
            nsh_core::t!(if store.has_address(&address) {
                "data.restore.will_keep"
            } else {
                "data.restore.will_add"
            })
        }))
    });
    let counts = [
        ("data.restore.contacts", backup.contacts),
        ("data.restore.searches", backup.saved_searches),
        ("data.restore.rules", backup.rules),
        ("data.restore.keys", backup.keys),
    ]
    .into_iter()
    .filter(|(_, count)| *count > 0)
    .map(|(key, count)| ui::setting(tr(key)).control(ui::note(count.to_string())));
    let contents = accounts.chain(counts).fold(ui::form(), ui::Form::row);
    let contents = if secret_keys {
        contents.row(
            view()
                .gap_1()
                .child(
                    ui::text_field("data.restore.passphrase", passphrase)
                        .masked()
                        .inline(),
                )
                .child(ui::note(tr("data.restore.passphrase_hint"))),
        )
    } else {
        contents
    };
    let restore = move || {
        let secret = passphrase.get_untracked();
        batch(|| {
            issue.set(None);
            running.set(true);
        });
        store.restore_backup(
            backup.clone(),
            (!secret.is_empty()).then_some(secret),
            move |result| {
                // The person may have closed the dialog meanwhile.
                if running.try_get().is_none() {
                    return result;
                }
                match result {
                    Ok(()) => close(),
                    Err(message) => batch(|| {
                        running.set(false);
                        issue.set(Some(message));
                    }),
                }
                Ok(())
            },
        );
    };
    form_dialog(
        "data.restore.title",
        close,
        ui::dialog_body().child(ui::form_section(
            name,
            contents.footer(tr("data.restore.effect")),
        )),
        view()
            .flex_1()
            .gap_2()
            // In the footer, which stays in sight while the body scrolls.
            .child(when(
                move || issue.with(Option::is_some),
                move || {
                    ui::inline_error(move || {
                        issue.with(|issue| issue.as_ref().map(Message::text).unwrap_or_default())
                    })
                },
            ))
            .child(
                view()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(ui::button(Variant::Outline, tr("common.cancel")).on_press(close))
                    .child(
                        ui::button(Variant::Primary, tr("data.restore.submit"))
                            .disabled(move || store.transferring())
                            .busy(running)
                            .on_press(restore),
                    ),
            ),
    )
}
