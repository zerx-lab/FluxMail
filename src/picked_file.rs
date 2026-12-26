//! Files the person picked in the system's dialog.

use std::path::{Path, PathBuf};

use nsh_core::{element::blocking, platform::Os, prelude::*};

use crate::store::Message;

/// A picked file. A phone's picker hands out a copy that is the app's to
/// remove: it goes with this value, read or not. On a desktop the path is the
/// person's own file, which stays.
#[derive(Debug)]
pub(crate) struct PickedFile {
    path: PathBuf,
    temporary: bool,
}

impl PickedFile {
    /// For the engine's thread, as the dialog answers.
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            temporary: matches!(os(), Os::Ios | Os::Android),
        }
    }

    /// All files of one answer, so that those nobody gets to read go too.
    pub(crate) fn all(paths: Vec<PathBuf>) -> Vec<Self> {
        paths.into_iter().map(Self::new).collect()
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Runs `read` on the file off the engine's thread. A picker's copy is
    /// gone once this answers.
    pub(crate) async fn read<T: Send + 'static>(
        self,
        read: impl FnOnce(&Path) -> T + Send + 'static,
    ) -> Result<T, Message> {
        blocking(move || {
            let result = read(&self.path);
            drop(self);
            result
        })
        .await
        .map_err(|error| Message::Internal(error.to_string()))
    }
}

impl Drop for PickedFile {
    fn drop(&mut self) {
        if self.temporary
            && let Err(error) = std::fs::remove_file(&self.path)
        {
            log::warn!("cannot remove the picker's copy of a file: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_nobody_got_to_read_go_and_a_desktops_files_stay() {
        let folder = tempfile::tempdir().unwrap();
        for temporary in [true, false] {
            let paths = ["first.txt", "second.txt", "third.txt"].map(|name| {
                let path = folder.path().join(name);
                std::fs::write(&path, "picked").unwrap();
                path
            });
            let files: Vec<_> = paths
                .iter()
                .map(|path| PickedFile {
                    path: path.clone(),
                    temporary,
                })
                .collect();
            // The import ends after the first file.
            let first = files.into_iter().next();
            assert!(first.is_some());
            drop(first);
            for path in &paths {
                assert_eq!(path.exists(), !temporary, "{}", path.display());
            }
        }
    }
}
