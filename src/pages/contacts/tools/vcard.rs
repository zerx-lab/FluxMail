//! vCard transfer through the native file dialogs.

use fluxmail_proto::ContactId;
use nsh_core::{platform::Os, prelude::*};

#[cfg(not(target_arch = "wasm32"))]
use {
    fluxmail_proto::Bytes,
    nsh_core::{
        element::{blocking, pick_paths, pick_save_path},
        file_dialog::{FileFilter, OpenDialog, SaveDialog},
    },
    std::io::Read,
};

use crate::{
    i18n::tr,
    store::{Message, Store},
    ui::{self, Variant},
};

use super::{Operation, cancel, dialog};

pub(super) fn native_save_dialog() -> bool {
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
    dialog(
        title,
        view()
            .child(ui::dialog_body().child(ui::note(tr("contacts.tools.import_scope"))))
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(cancel(move || operation.busy.get(), on_close))
                    .child(
                        ui::button(Variant::Primary, tr("contacts.tools.choose_vcard"))
                            .disabled(move || operation.busy.get())
                            .busy(move || operation.busy.get())
                            .on_press(move || {
                                operation.run(
                                    "contacts.tools.import_failure",
                                    import_file(store),
                                    move |imported| {
                                        if imported {
                                            close();
                                        }
                                    },
                                );
                            }),
                    ),
            )),
        on_close,
        false,
    )
}

pub(super) fn export(store: Store, operation: Operation, id: Option<ContactId>) {
    operation.run(
        "contacts.tools.export_failure",
        async move {
            if native_save_dialog() {
                export_file(store, id).await
            } else {
                let bytes = export_data(store, id).await?;
                let text = String::from_utf8(bytes.0)
                    .map_err(|error| Message::Internal(error.to_string()))?;
                if set_clipboard_text(text).await == ClipboardWrite::Failed {
                    return Err(Message::Label("contacts.tools.clipboard_failure"));
                }
                Ok(())
            }
        },
        |()| {},
    );
}

async fn export_data(
    store: Store,
    id: Option<ContactId>,
) -> Result<fluxmail_proto::Bytes, Message> {
    let bytes = store.export_contact_vcard(id).await?;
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
async fn export_file(store: Store, id: Option<ContactId>) -> Result<(), Message> {
    let title = if id.is_some() {
        "contacts.tools.export_selected_title"
    } else {
        "contacts.tools.export_all_title"
    };
    let picked = pick_save_path(
        SaveDialog::new()
            .title(nsh_core::t!(title))
            .button_label(nsh_core::t!("contacts.tools.export_submit"))
            .file_name(if id.is_some() {
                "contact.vcf"
            } else {
                "contacts.vcf"
            })
            .filter(vcard_filter()),
    )
    .await
    .map_err(Message::Unavailable)?;
    if let Some(path) = picked {
        let data = export_data(store, id).await?;
        blocking(move || std::fs::write(path, data.0))
            .await
            .map_err(|error| Message::Internal(error.to_string()))?
            .map_err(|error| Message::Unavailable(error.to_string()))?;
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
async fn import_file(store: Store) -> Result<bool, Message> {
    let picked = pick_paths(
        OpenDialog::files()
            .title(nsh_core::t!("contacts.tools.import_title"))
            .button_label(nsh_core::t!("contacts.tools.import_submit"))
            .filter(vcard_filter()),
    )
    .await
    .map_err(Message::Unavailable)?;
    let Some(path) = picked.and_then(|paths| paths.into_iter().next()) else {
        return Ok(false);
    };
    let temporary = matches!(os(), Os::Ios | Os::Android);
    let data = blocking(move || {
        let result = std::fs::File::open(&path)
            .map_err(|error| Message::Unavailable(error.to_string()))
            .and_then(|file| read_vcard(file, 32 * 1024 * 1024));
        // Mobile pickers return app-owned copies of the chosen file.
        if temporary && let Err(error) = std::fs::remove_file(path) {
            log::warn!("could not remove the vCard picker copy: {error}");
        }
        result
    })
    .await
    .map_err(|error| Message::Internal(error.to_string()))??;
    store.import_contact_vcard(data).await?;
    Ok(true)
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
async fn export_file(_: Store, _: Option<ContactId>) -> Result<(), Message> {
    Err(Message::Label("contacts.tools.picker_unavailable"))
}

#[cfg(target_arch = "wasm32")]
async fn import_file(_: Store) -> Result<bool, Message> {
    Err(Message::Label("contacts.tools.picker_unavailable"))
}
