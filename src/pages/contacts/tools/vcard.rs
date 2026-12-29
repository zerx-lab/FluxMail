//! vCard transfer through the native file dialogs.

use fluxmail_proto::{Bytes, ContactId, ContactImport};
use nsh_core::{platform::Os, prelude::*};

#[cfg(not(target_arch = "wasm32"))]
use {
    crate::picked_file::PickedFile,
    nsh_core::{element::blocking, file_dialog::FileFilter},
    std::io::Read,
};

use crate::{
    i18n::tr,
    store::{Message, Store},
    ui::{self, Variant},
};

use super::{Operation, cancel, dialog};

pub(in crate::pages::contacts) fn native_save_dialog() -> bool {
    matches!(os(), Os::MacOs | Os::Windows | Os::Linux)
}

pub(super) fn import(
    store: Store,
    operation: Operation,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let on_close = move || {
        if !operation.busy.get_untracked() {
            close();
        }
    };
    let title = tr("contacts.tools.import_title");
    let owner = Owner::current();
    let pending = stored(None::<(Bytes, Bytes)>);
    let review = signal(None::<ContactImport>);
    let examples = signal(String::new());
    let replace = signal(false);
    let choose = move || {
        operation.run(
            "contacts.tools.import_failure",
            async move {
                let Some(data) = import_file().await? else {
                    return Ok(None);
                };
                let result = store.review_contact_vcard(data.clone()).await?;
                Ok(Some((result, data)))
            },
            move |result| {
                if owner.is_live()
                    && let Some((result, data)) = result
                {
                    pending.replace(
                        (result.changes != ContactImport::default())
                            .then_some((data, result.version)),
                    );
                    examples.set(result.examples.join(", "));
                    replace.set(false);
                    review.set(Some(result.changes));
                }
            },
        );
    };
    let submit = move || {
        if operation.busy.get_untracked() {
            return;
        }
        let Some((data, version)) = pending.replace(None) else {
            return;
        };
        let overwrite = replace.get_untracked();
        operation.run(
            "contacts.tools.import_failure",
            async move {
                let result = store.import_contact_vcard(data, version, overwrite).await;
                if result.is_err() && owner.is_live() {
                    review.set(None);
                }
                result
            },
            move |()| close(),
        );
    };
    dialog(
        title,
        view()
            .child(
                ui::dialog_body()
                    .gap_3()
                    .child(ui::note(move || match review.get() {
                        None => nsh_core::t!("contacts.tools.import_scope"),
                        Some(ContactImport {
                            added: 0,
                            updated: 0,
                        }) => {
                            nsh_core::t!("contacts.tools.import_unchanged")
                        }
                        Some(changes) => nsh_core::t!(
                            "book.import.summary",
                            added = changes.added,
                            updated = changes.updated
                        ),
                    }))
                    .child(when(
                        move || review.get().is_some_and(|changes| changes.updated > 0),
                        move || {
                            view()
                                .gap_2()
                                .child(
                                    ui::caption(move || {
                                        nsh_core::t!(
                                            "book.import.examples",
                                            entries = examples.get()
                                        )
                                    })
                                    .truncate(),
                                )
                                .child(
                                    ui::switch_row(
                                        "book.import.replace",
                                        Some("book.import.replace_hint"),
                                        move || replace.get(),
                                        move |on| replace.set(on),
                                    )
                                    .disabled(operation.busy),
                                )
                        },
                    )),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(cancel(move || operation.busy.get(), on_close))
                    .child(dynamic(move || {
                        let changes = review.get().unwrap_or_default();
                        if changes == ContactImport::default() {
                            return ui::button(Variant::Primary, tr("contacts.tools.choose_vcard"))
                                .disabled(operation.busy)
                                .busy(operation.busy)
                                .on_press(choose)
                                .into_element();
                        }
                        let (variant, label) = if replace.get() {
                            (Variant::Danger, "book.import.submit_replace")
                        } else {
                            (Variant::Primary, "book.import.submit_new")
                        };
                        ui::button(variant, tr(label))
                            .disabled(move || {
                                operation.busy.get() || (changes.added == 0 && !replace.get())
                            })
                            .busy(operation.busy)
                            .on_press(submit)
                            .into_element()
                    })),
            )),
        on_close,
        false,
    )
}

/// Saves the cards of `ids` (every contact when empty) to a file the person
/// picks, or copies them where no save dialog exists.
pub(in crate::pages::contacts) async fn export_vcard(
    store: Store,
    ids: Vec<ContactId>,
) -> Result<(), Message> {
    if native_save_dialog() {
        export_file(store, ids).await
    } else {
        let bytes = export_data(store, ids).await?;
        let text =
            String::from_utf8(bytes.0).map_err(|error| Message::Internal(error.to_string()))?;
        if set_clipboard_text(text).await == ClipboardWrite::Failed {
            return Err(Message::Label("contacts.tools.clipboard_failure"));
        }
        store.notifications().done(nsh_core::t!("common.copied"));
        Ok(())
    }
}

async fn export_data(store: Store, ids: Vec<ContactId>) -> Result<fluxmail_proto::Bytes, Message> {
    let bytes = store.export_contact_vcard(ids).await?;
    if bytes.0.is_empty() {
        return Err(Message::Label("contacts.tools.no_export_contacts"));
    }
    Ok(bytes)
}

#[cfg(not(target_arch = "wasm32"))]
fn vcard_filter() -> FileFilter {
    FileFilter::new(
        nsh_core::t!("contacts.tools.vcard_format"),
        ["vcf", "vcard"],
    )
}

#[cfg(not(target_arch = "wasm32"))]
async fn export_file(store: Store, ids: Vec<ContactId>) -> Result<(), Message> {
    let title = if !ids.is_empty() {
        "contacts.tools.export_selected_title"
    } else {
        "contacts.tools.export_all_title"
    };
    let picked = file_dialog()
        .title(nsh_core::t!(title))
        .button_label(nsh_core::t!("contacts.tools.export_submit"))
        .file_name(if ids.len() == 1 {
            "contact.vcf"
        } else {
            "contacts.vcf"
        })
        .filter(vcard_filter())
        .save_file()
        .await
        .map_err(Message::Unavailable)?;
    if let Some(path) = picked {
        let data = export_data(store, ids).await?;
        blocking(move || std::fs::write(path, data.0))
            .await
            .map_err(|error| Message::Internal(error.to_string()))?
            .map_err(|error| Message::Unavailable(error.to_string()))?;
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
async fn import_file() -> Result<Option<Bytes>, Message> {
    let picked = file_dialog()
        .title(nsh_core::t!("contacts.tools.import_title"))
        .button_label(nsh_core::t!("contacts.tools.import_submit"))
        .filter(vcard_filter())
        .open_file()
        .await
        .map_err(Message::Unavailable)?;
    let Some(path) = picked else {
        return Ok(None);
    };
    let data = PickedFile::new(path)
        .read(|path| {
            std::fs::File::open(path)
                .map_err(|error| Message::Unavailable(error.to_string()))
                .and_then(|file| read_vcard(file, 32 * 1024 * 1024))
        })
        .await??;
    Ok(Some(data))
}

/// Read at most the engine's vCard import limit plus a byte to detect overflow.
#[cfg(not(target_arch = "wasm32"))]
fn read_vcard(file: impl Read, limit: u64) -> Result<Bytes, Message> {
    let mut data = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut data)
        .map_err(|error| Message::Unavailable(error.to_string()))?;
    if u64::try_from(data.len()) == Ok(limit + 1) {
        return Err(Message::Label("contacts.tools.import_too_large"));
    }
    Ok(Bytes(data))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn vcard_import_rejects_oversize_data_instead_of_importing_the_prefix() {
    let card = b"BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Ada\r\nEND:VCARD\r\n";
    let limit = u64::try_from(card.len()).unwrap();
    let mut oversized = card.as_slice().chain(std::io::repeat(b'x'));
    assert_eq!(
        read_vcard(&mut oversized, limit),
        Err(Message::Label("contacts.tools.import_too_large")),
    );
    assert_eq!(read_vcard(card.as_slice(), limit), Ok(Bytes(card.to_vec())));
}

#[cfg(target_arch = "wasm32")]
async fn export_file(_: Store, _: Vec<ContactId>) -> Result<(), Message> {
    Err(Message::Label("contacts.tools.picker_unavailable"))
}

#[cfg(target_arch = "wasm32")]
async fn import_file() -> Result<Option<Bytes>, Message> {
    Err(Message::Label("contacts.tools.picker_unavailable"))
}
