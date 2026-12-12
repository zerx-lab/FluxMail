//! Local image selection. Never fetch a linked photo from an imported card.
use crate::{
    i18n::tr,
    ui::{self, Variant},
};
use fluxmail_proto::ContactPhoto;
use nsh_core::prelude::*;

pub(super) fn picker(
    photo: Signal<Option<ContactPhoto>>,
    locked: impl Fn() -> bool + Copy + 'static,
    edited: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let failed = signal(false);
    let busy = signal(false);
    let disabled = move || locked() || busy.get();
    let controls = view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(dynamic(move || {
            photo.with(|image| image.as_ref().and_then(ui::contacts::contact_photo))
        }));
    #[cfg(not(target_arch = "wasm32"))]
    let controls = controls.child(
        ui::button(Variant::Outline, tr("contact_editor.photo"))
            .disabled(disabled)
            .on_press(move || {
                busy.set(true);
                failed.set(false);
                spawn(async move {
                    let result = choose().await;
                    busy.set(false);
                    match result {
                        Ok(Some(next)) if !locked() => {
                            photo.set(Some(next));
                            edited();
                        }
                        Ok(_) => (),
                        Err(()) => failed.set(true),
                    }
                });
            }),
    );
    view()
        .gap_1()
        .child(controls.child(when(
            move || photo.with(Option::is_some),
            move || {
                ui::button(Variant::Ghost, tr("contact_editor.remove_photo"))
                    .disabled(disabled)
                    .on_press(move || {
                        photo.set(None);
                        failed.set(false);
                        edited();
                    })
            },
        )))
        .child(when(failed, || {
            ui::inline_error(tr("contact_editor.photo_error"))
        }))
}

#[cfg(not(target_arch = "wasm32"))]
async fn choose() -> Result<Option<ContactPhoto>, ()> {
    use nsh_core::{
        element::{blocking, pick_paths},
        file_dialog::{FileFilter, OpenDialog},
        platform::Os,
    };
    use std::io::Read;
    let dialog = OpenDialog::files().filter(FileFilter::new("JPEG / PNG", ["jpg", "jpeg", "png"]));
    let Some(path) = pick_paths(dialog)
        .await
        .map_err(|_| ())?
        .and_then(|paths| paths.into_iter().next())
    else {
        return Ok(None);
    };
    let temporary = matches!(os(), Os::Ios | Os::Android);
    blocking(move || {
        let mut bytes = Vec::new();
        let result = std::fs::File::open(&path)
            .and_then(|f| f.take(5 * 1024 * 1024 + 1).read_to_end(&mut bytes));
        if temporary && let Err(error) = std::fs::remove_file(path) {
            log::warn!("could not remove temporary contact photo: {error}");
        }
        result.map_err(|_| ())?;
        let media_type = ui::contacts::photo_type(&bytes).ok_or(())?.to_owned();
        Ok(Some(ContactPhoto {
            media_type,
            data: fluxmail_proto::Bytes(bytes),
        }))
    })
    .await
    .map_err(|_| ())?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn embedded_photo_rejects_unbounded_or_active_content() {
        assert_eq!(ui::contacts::photo_type(b"<svg></svg>"), None);
        assert_eq!(
            ui::contacts::photo_type(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\x10\x01\0\0\0\x01"),
            None
        );
    }
}
