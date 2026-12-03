//! An in-memory file system for the exports and Maildir imports: what the
//! engine wrote is shown back, with the size of every piece it wrote, and a
//! test can make writing fail after a number of bytes.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use super::engine::{FileEntry, FileError, FileErrorKind, FileWriter, Files};
use super::locked;

#[derive(Default)]
struct State {
    dirs: BTreeSet<String>,
    files: BTreeMap<String, Vec<u8>>,
    /// Every `write_all` the engine made: the file and the piece's size.
    writes: Vec<(String, usize)>,
    /// Writing fails once this many bytes were written in all.
    fail_after: Option<usize>,
    written: usize,
}

#[derive(Clone, Default)]
pub(crate) struct FakeFiles(Arc<Mutex<State>>);

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

impl FakeFiles {
    pub(crate) fn fail_after(&self, bytes: usize) {
        locked(&self.0).fail_after = Some(bytes);
    }

    /// Puts a file there (and its directories), as the person's own.
    pub(crate) fn put(&self, path: &str, data: &[u8]) {
        let mut state = locked(&self.0);
        let mut dir = parent(path);
        while !dir.is_empty() {
            state.dirs.insert(dir.to_owned());
            dir = parent(dir);
        }
        state.files.insert(path.to_owned(), data.to_vec());
    }

    pub(crate) fn file(&self, path: &str) -> Option<Vec<u8>> {
        locked(&self.0).files.get(path).cloned()
    }

    pub(crate) fn has_dir(&self, path: &str) -> bool {
        locked(&self.0).dirs.contains(path)
    }

    /// The paths of every file, sorted.
    pub(crate) fn paths(&self) -> Vec<String> {
        locked(&self.0).files.keys().cloned().collect()
    }

    /// The sizes of the pieces written to `path`.
    pub(crate) fn pieces(&self, path: &str) -> Vec<usize> {
        locked(&self.0)
            .writes
            .iter()
            .filter(|(file, _)| file == path)
            .map(|(_, size)| *size)
            .collect()
    }
}

struct Writer {
    files: FakeFiles,
    path: String,
    done: bool,
}

impl FileWriter for Writer {
    fn write_all(&mut self, chunk: &[u8]) -> Result<(), FileError> {
        let mut state = locked(&self.files.0);
        if state
            .fail_after
            .is_some_and(|limit| state.written.saturating_add(chunk.len()) > limit)
        {
            return Err(FileError::new(FileErrorKind::Io, "the disk is full"));
        }
        state.written += chunk.len();
        state.writes.push((self.path.clone(), chunk.len()));
        state
            .files
            .entry(self.path.clone())
            .or_default()
            .extend_from_slice(chunk);
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> Result<(), FileError> {
        self.done = true;
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if !self.done {
            locked(&self.files.0).files.remove(&self.path);
        }
    }
}

impl Files for FakeFiles {
    fn join(&self, dir: &str, name: &str) -> String {
        format!("{}/{name}", dir.trim_end_matches('/'))
    }

    fn create_dir_all(&self, path: &str) -> Result<(), FileError> {
        let mut state = locked(&self.0);
        let mut dir = path;
        while !dir.is_empty() {
            if state.files.contains_key(dir) {
                return Err(FileError::new(
                    FileErrorKind::Exists,
                    "a file is in the way",
                ));
            }
            state.dirs.insert(dir.to_owned());
            dir = parent(dir);
        }
        Ok(())
    }

    fn create(&self, path: &str) -> Result<Box<dyn FileWriter>, FileError> {
        let mut state = locked(&self.0);
        if !state.dirs.contains(parent(path)) {
            return Err(FileError::new(FileErrorKind::NotFound, "no such directory"));
        }
        if state.files.contains_key(path) || state.dirs.contains(path) {
            return Err(FileError::new(FileErrorKind::Exists, "the path is taken"));
        }
        state.files.insert(path.to_owned(), Vec::new());
        Ok(Box::new(Writer {
            files: self.clone(),
            path: path.to_owned(),
            done: false,
        }))
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), FileError> {
        let mut state = locked(&self.0);
        if state.files.contains_key(to) {
            return Err(FileError::new(FileErrorKind::Exists, "the path is taken"));
        }
        let data = state
            .files
            .remove(from)
            .ok_or_else(|| FileError::new(FileErrorKind::NotFound, "no such file"))?;
        state.files.insert(to.to_owned(), data);
        Ok(())
    }

    fn list(&self, dir: &str) -> Result<Vec<FileEntry>, FileError> {
        let state = locked(&self.0);
        let dir = dir.trim_end_matches('/');
        if !state.dirs.contains(dir) {
            return Err(FileError::new(FileErrorKind::NotFound, "no such directory"));
        }
        let mut entries: Vec<FileEntry> = state
            .dirs
            .iter()
            .filter(|path| parent(path) == dir)
            .map(|path| FileEntry {
                name: path.rsplit('/').next().unwrap_or_default().to_owned(),
                is_dir: true,
                size: 0,
            })
            .collect();
        entries.extend(
            state
                .files
                .iter()
                .filter(|(path, _)| parent(path) == dir)
                .map(|(path, data)| FileEntry {
                    name: path.rsplit('/').next().unwrap_or_default().to_owned(),
                    is_dir: false,
                    size: u64::try_from(data.len()).unwrap_or(u64::MAX),
                }),
        );
        Ok(entries)
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, FileError> {
        locked(&self.0)
            .files
            .get(path)
            .cloned()
            .ok_or_else(|| FileError::new(FileErrorKind::NotFound, "no such file"))
    }
}
