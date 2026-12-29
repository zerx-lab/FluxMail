//! This machine's file system for the engine's exports and Maildir
//! imports.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use fluxmail_engine::{FileEntry, FileError, FileErrorKind, FileWriter, Files};
use fluxmail_proto::MessageFormat;

/// Files of the machine the program runs on.
pub(crate) struct NativeFiles;

fn unsafe_entry() -> FileError {
    FileError::new(
        FileErrorKind::Denied,
        "Maildir contains a link or special file",
    )
}

/// Never follow a Maildir's cur or new directory to a different location.
fn maildir_directory(path: &Path) -> Result<(), FileError> {
    if !fs::symlink_metadata(path).map_err(error)?.is_dir() {
        return Err(unsafe_entry());
    }
    if matches!(
        path.file_name().and_then(|part| part.to_str()),
        Some("cur" | "new")
    ) && let Some(root) = path.parent().filter(|dir| !dir.as_os_str().is_empty())
        && !fs::symlink_metadata(root).map_err(error)?.is_dir()
    {
        return Err(unsafe_entry());
    }
    Ok(())
}

fn error(error: io::Error) -> FileError {
    let kind = match error.kind() {
        io::ErrorKind::NotFound => FileErrorKind::NotFound,
        io::ErrorKind::AlreadyExists => FileErrorKind::Exists,
        io::ErrorKind::PermissionDenied => FileErrorKind::Denied,
        _ => FileErrorKind::Io,
    };
    FileError::new(kind, error.to_string())
}

/// A file that goes when its writer is dropped before it finished.
struct Writer {
    file: Option<BufWriter<File>>,
    path: PathBuf,
}

impl FileWriter for Writer {
    fn write_all(&mut self, chunk: &[u8]) -> Result<(), FileError> {
        match self.file.as_mut() {
            Some(file) => file.write_all(chunk).map_err(error),
            None => Err(FileError::new(FileErrorKind::Io, "the file is closed")),
        }
    }

    fn finish(mut self: Box<Self>) -> Result<(), FileError> {
        let Some(mut file) = self.file.take() else {
            return Ok(());
        };
        file.flush().map_err(error)?;
        file.into_inner()
            .map_err(|failed| error(failed.into_error()))?
            .sync_all()
            .map_err(error)?;
        // Kept: the drop must not remove it.
        self.path = PathBuf::new();
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty() {
            drop(self.file.take());
            if let Err(failed) = fs::remove_file(&self.path) {
                log::warn!(
                    "cannot remove the half-written file {}: {failed}",
                    self.path.display()
                );
            }
        }
    }
}

impl Files for NativeFiles {
    fn join(&self, dir: &str, name: &str) -> String {
        Path::new(dir).join(name).to_string_lossy().into_owned()
    }

    fn create_dir_all(&self, path: &str) -> Result<(), FileError> {
        fs::create_dir_all(path).map_err(error)
    }

    fn create(&self, path: &str) -> Result<Box<dyn FileWriter>, FileError> {
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(error)?;
        Ok(Box::new(Writer {
            file: Some(BufWriter::new(file)),
            path: PathBuf::from(path),
        }))
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), FileError> {
        fs::rename(from, to).map_err(error)
    }

    fn list(&self, dir: &str) -> Result<Vec<FileEntry>, FileError> {
        maildir_directory(Path::new(dir))?;
        let mut entries = Vec::new();
        for entry in fs::read_dir(dir).map_err(error)? {
            let entry = entry.map_err(error)?;
            let meta = entry.metadata().map_err(error)?;
            if !meta.is_file() && !meta.is_dir() {
                return Err(unsafe_entry());
            }
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| FileError::new(FileErrorKind::Io, "cannot read a Maildir filename"))?;
            entries.push(FileEntry {
                name,
                is_dir: meta.is_dir(),
                size: if meta.is_dir() { 0 } else { meta.len() },
            });
        }
        Ok(entries)
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, FileError> {
        let path = Path::new(path);
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            maildir_directory(parent)?;
        }
        let before = fs::symlink_metadata(path).map_err(error)?;
        if !before.is_file() {
            return Err(unsafe_entry());
        }
        let file = File::open(path).map_err(error)?;
        let opened = file.metadata().map_err(error)?;
        if !opened.is_file() {
            return Err(unsafe_entry());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if (opened.dev(), opened.ino()) != (before.dev(), before.ino()) {
                return Err(unsafe_entry());
            }
        }
        // A file may grow after it was listed or while it is read.
        let limit = MessageFormat::MAX_IMPORT_BYTES;
        let too_large = || {
            FileError::new(
                FileErrorKind::Io,
                "Maildir message exceeds the import limit",
            )
        };
        if opened.len() > limit {
            return Err(too_large());
        }
        let mut data = Vec::new();
        file.take(limit.saturating_add(1))
            .read_to_end(&mut data)
            .map_err(error)?;
        if u64::try_from(data.len()).unwrap_or(u64::MAX) > limit {
            return Err(too_large());
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_maildir_message_that_grew_after_listing_is_bounded_at_read_time() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("one");
        let file = File::create(&path).unwrap();
        let listed = NativeFiles
            .list(directory.path().to_str().unwrap())
            .unwrap();
        assert_eq!(listed.first().unwrap().size, 0);
        file.set_len(MessageFormat::MAX_IMPORT_BYTES + 1).unwrap();
        assert!(NativeFiles.read(path.to_str().unwrap()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn maildir_reads_never_follow_symlinks_to_other_files_or_directories() {
        use std::os::unix::fs::symlink;
        let directory = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("one");
        fs::write(&secret, b"Subject: Private").unwrap();
        let cur = directory.path().join("cur");
        symlink(outside.path(), &cur).unwrap();
        assert!(NativeFiles.list(cur.to_str().unwrap()).is_err());
        assert!(NativeFiles.read(cur.join("one").to_str().unwrap()).is_err());
        let new = directory.path().join("new");
        fs::create_dir(&new).unwrap();
        let link = new.join("one");
        symlink(&secret, &link).unwrap();
        assert!(NativeFiles.list(new.to_str().unwrap()).is_err());
        assert!(NativeFiles.read(link.to_str().unwrap()).is_err());
        let linked_root = outside.path().join("linked");
        symlink(directory.path(), &linked_root).unwrap();
        assert!(
            NativeFiles
                .list(linked_root.join("new").to_str().unwrap())
                .is_err()
        );
    }
}
