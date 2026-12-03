//! The files the engine reads and writes through its host: the exports of
//! folders and accounts, the Maildirs it imports.
//!
//! The engine never opens a file itself. A host that has a file system (the
//! native app) hands it a [`Files`]; one that has none (a browser) hands it
//! one that refuses everything with [`FileErrorKind::Unsupported`]. Paths are
//! the strings the caller of a command gave, joined by [`Files::join`].
//!
//! An export writes a file piece by piece through a [`FileWriter`], so that
//! a folder larger than memory never sits in memory as a whole: the engine
//! holds one message at a time.

use std::fmt;

/// Why the host could not do what the engine asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileErrorKind {
    /// The host has no file system to reach.
    Unsupported,
    /// There is no such file or directory.
    NotFound,
    /// The file or directory is there already.
    Exists,
    /// The person's account may not do it.
    Denied,
    /// Anything else: a full disk, a broken device.
    Io,
}

/// What the host's file system said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileError {
    pub kind: FileErrorKind,
    pub message: String,
}

impl FileError {
    pub fn new(kind: FileErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FileError {}

/// One entry of a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    /// The name, without the directory.
    pub name: String,
    pub is_dir: bool,
    /// The size in bytes; 0 for a directory.
    pub size: u64,
}

/// A file being written. The file is there from [`Files::create`]; dropping
/// the writer without [`finish`](Self::finish) removes it, so that a failed
/// export leaves no half-written file behind.
pub trait FileWriter: Send {
    fn write_all(&mut self, chunk: &[u8]) -> Result<(), FileError>;

    /// Flushes and keeps the file.
    fn finish(self: Box<Self>) -> Result<(), FileError>;
}

/// The host's file system, as far as exports and Maildir imports need it.
pub trait Files: Send + Sync {
    /// `name` inside the directory `dir`, in the host's own notation.
    fn join(&self, dir: &str, name: &str) -> String;

    /// Makes the directory and its missing parents; a directory that is
    /// there already is fine.
    fn create_dir_all(&self, path: &str) -> Result<(), FileError>;

    /// Makes a new, empty file for writing. Fails with
    /// [`FileErrorKind::Exists`] when the path is taken: an export never
    /// overwrites.
    fn create(&self, path: &str) -> Result<Box<dyn FileWriter>, FileError>;

    /// Moves a file within one directory tree.
    fn rename(&self, from: &str, to: &str) -> Result<(), FileError>;

    /// The entries of a directory, in no particular order.
    fn list(&self, dir: &str) -> Result<Vec<FileEntry>, FileError>;

    /// The whole file. The engine checked its size with [`list`](Self::list)
    /// first.
    fn read(&self, path: &str) -> Result<Vec<u8>, FileError>;
}
