//! Keys and certificates in and out of the app: the native file dialogs,
//! and the clipboard where there is no save dialog.

use nsh_core::{
    element::{ClipboardWrite, set_clipboard_text},
    platform::Os,
    prelude::*,
};

#[cfg(not(target_arch = "wasm32"))]
use {nsh_core::element::blocking, std::io::Read};

use crate::store::Message;
#[cfg(not(target_arch = "wasm32"))]
use crate::{picked_file::PickedFile, store::write_private};

/// Far above any key or certificate bundle, so a wrong pick is not read
/// into memory whole.
#[cfg(not(target_arch = "wasm32"))]
const MAX_BYTES: u64 = 8 * 1024 * 1024;

/// A file the person chose.
#[derive(Clone, PartialEq)]
pub(super) struct Picked {
    pub(super) name: String,
    pub(super) data: Vec<u8>,
}

pub(super) fn can_save() -> bool {
    matches!(os(), Os::MacOs | Os::Windows | Os::Linux)
}

pub(super) async fn copy(text: String) -> Result<(), Message> {
    if set_clipboard_text(text).await == ClipboardWrite::Failed {
        return Err(Message::Label("security.clipboard_failed"));
    }
    Ok(())
}

/// Asks where to save `data`; `false` when the person cancelled.
#[cfg(not(target_arch = "wasm32"))]
pub(super) async fn save(filename: String, data: Vec<u8>) -> Result<bool, Message> {
    let picked = file_dialog()
        .title(nsh_core::t!("security.file.save_title"))
        .file_name(filename)
        .save_file()
        .await
        .map_err(Message::Unavailable)?;
    let Some(path) = picked else {
        return Ok(false);
    };
    blocking(move || write_private(&path, &data))
        .await
        .map_err(|error| Message::Internal(error.to_string()))??;
    Ok(true)
}

/// The file the person chose; `None` when they cancelled.
#[cfg(not(target_arch = "wasm32"))]
pub(super) async fn pick() -> Result<Option<Picked>, Message> {
    let picked = file_dialog()
        .title(nsh_core::t!("security.file.open_title"))
        .open_file()
        .await
        .map_err(Message::Unavailable)?;
    let Some(path) = picked else {
        return Ok(None);
    };
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let data = PickedFile::new(path)
        .read(|path| {
            std::fs::File::open(path)
                .map_err(|error| Message::Unavailable(error.to_string()))
                .and_then(read)
        })
        .await??;
    Ok(Some(Picked { name, data }))
}

#[cfg(not(target_arch = "wasm32"))]
fn read(file: std::fs::File) -> Result<Vec<u8>, Message> {
    let mut data = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|error| Message::Unavailable(error.to_string()))?;
    if u64::try_from(data.len()).is_ok_and(|len| len > MAX_BYTES) {
        return Err(Message::Label("security.file.too_large"));
    }
    Ok(data)
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn save(_: String, _: Vec<u8>) -> Result<bool, Message> {
    Err(Message::Label("security.file.unavailable"))
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn pick() -> Result<Option<Picked>, Message> {
    Err(Message::Label("security.file.unavailable"))
}
