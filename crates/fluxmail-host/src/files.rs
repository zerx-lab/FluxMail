//! This machine's file system for the engine's exports and Maildir
//! imports.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use fluxmail_engine::{FileEntry, FileError, FileErrorKind, FileWriter, Files};

/// Files of the machine the program runs on.
pub(crate) struct NativeFiles;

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
        let mut entries = Vec::new();
        for entry in fs::read_dir(dir).map_err(error)? {
            let entry = entry.map_err(error)?;
            let meta = entry.metadata().map_err(error)?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            entries.push(FileEntry {
                name,
                is_dir: meta.is_dir(),
                size: if meta.is_dir() { 0 } else { meta.len() },
            });
        }
        Ok(entries)
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, FileError> {
        fs::read(path).map_err(error)
    }
}
