//! Each anonymous file has its own cursor lock. Release only removes the
//! capability: in-flight I/O can finish but can never republish the token.

use std::collections::hash_map::Entry;
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use fluxmail_proto::{ATTACHMENT_CHUNK_BYTES, Bytes, StagedProbe};
use sha2::{Digest, Sha256};

use super::{Engine, Leases};
use crate::{CryptoError, Error, FileError, FileErrorKind, StorageError};

#[cfg(test)]
mod tests;

const PREFIX_BYTES: usize = 512;

pub(super) struct Stage {
    file: File,
    state: State,
}

enum State {
    Pending(Upload),
    Sealed(Option<StagedProbe>), // Whole-file clients don't supply or need a probe.
    Failed,
}

struct Upload {
    expected: u64,
    written: u64,
    prefix: Vec<u8>,
    digest: Sha256,
}

impl Upload {
    fn append(&mut self, file: &mut File, offset: u64, bytes: &[u8]) -> Result<(), Error> {
        if offset != self.written || bytes.is_empty() || bytes.len() > ATTACHMENT_CHUNK_BYTES {
            return Err(Error::InvalidTransfer("invalid attachment chunk".into()));
        }
        let end = u64::try_from(bytes.len())
            .ok()
            .and_then(|len| offset.checked_add(len))
            .filter(|end| *end <= self.expected)
            .ok_or_else(|| Error::InvalidTransfer("attachment exceeds declared size".into()))?;
        file.write_all(bytes).map_err(StorageError::backend)?;
        self.digest.update(bytes);
        self.prefix
            .extend(bytes.iter().take(PREFIX_BYTES - self.prefix.len()));
        self.written = end;
        Ok(())
    }
}

impl Stage {
    fn sealed(&self) -> Result<&Option<StagedProbe>, Error> {
        match &self.state {
            State::Sealed(probe) => Ok(probe),
            _ => Err(Error::InvalidTransfer("attachment is not sealed".into())),
        }
    }
}

impl Leases {
    pub(in crate::engine) fn new(scratch: Option<PathBuf>) -> Self {
        Self {
            scratch,
            ..Self::default()
        }
    }

    /// A file without a name, which goes with its last handle.
    fn unnamed(&self) -> Result<File, Error> {
        let file = match &self.scratch {
            Some(folder) => tempfile::tempfile_in(folder),
            None => tempfile::tempfile(),
        };
        Ok(file.map_err(StorageError::backend)?)
    }

    fn register(&self, stage: Stage) -> Result<String, Error> {
        let stage = Arc::new(Mutex::new(stage));
        loop {
            let mut random = [0; 24];
            getrandom::fill(&mut random)
                .map_err(|error| CryptoError::Failed(format!("no random numbers: {error}")))?;
            let token = URL_SAFE_NO_PAD.encode(random);
            let mut files = self.staged.lock().map_err(|_| Error::Poisoned)?;
            if let Entry::Vacant(entry) = files.entry(token.clone()) {
                entry.insert(stage);
                return Ok(token);
            }
        }
    }

    fn lookup(&self, token: &str) -> Result<Arc<Mutex<Stage>>, Error> {
        self.staged
            .lock()
            .map_err(|_| Error::Poisoned)?
            .get(token)
            .cloned()
            .ok_or_else(|| {
                FileError::new(FileErrorKind::NotFound, "staged attachment expired").into()
            })
    }

    pub(in crate::engine) fn release(&self, token: &str) -> Result<(), Error> {
        let removed = self
            .staged
            .lock()
            .map_err(|_| Error::Poisoned)?
            .remove(token);
        // Closing the last file handle can itself block; unlock the map first.
        drop(removed);
        Ok(())
    }

    pub(in crate::engine) fn stage(&self, bytes: &[u8]) -> Result<String, Error> {
        let mut file = self.unnamed()?;
        file.write_all(bytes).map_err(StorageError::backend)?;
        self.register(Stage {
            file,
            state: State::Sealed(None),
        })
    }

    pub(in crate::engine) fn begin_stage(&self, size: u64) -> Result<String, Error> {
        self.register(Stage {
            file: self.unnamed()?,
            state: State::Pending(Upload {
                expected: size,
                written: 0,
                prefix: Vec::new(),
                digest: Sha256::new(),
            }),
        })
    }

    pub(in crate::engine) fn append_stage(
        &self,
        token: &str,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), Error> {
        let stage = self.lookup(token)?;
        let mut stage = stage.lock().map_err(|_| Error::Poisoned)?;
        let Stage { file, state } = &mut *stage;
        let State::Pending(upload) = state else {
            return Err(Error::InvalidTransfer("attachment is not pending".into()));
        };
        if let Err(error) = upload.append(file, offset, bytes) {
            // A failed write_all may have advanced the cursor. Invalidate even
            // callers already waiting for this file before dropping the lease.
            *state = State::Failed;
            self.release(token)?;
            return Err(error);
        }
        Ok(())
    }

    pub(in crate::engine) fn finish_stage(&self, token: &str) -> Result<StagedProbe, Error> {
        let stage = self.lookup(token)?;
        let mut stage = stage.lock().map_err(|_| Error::Poisoned)?;
        let State::Pending(upload) = &mut stage.state else {
            return Err(Error::InvalidTransfer("attachment is not pending".into()));
        };
        if upload.written != upload.expected {
            stage.state = State::Failed;
            self.release(token)?;
            return Err(Error::InvalidTransfer("incomplete attachment".into()));
        }
        let probe = StagedProbe {
            size: upload.written,
            prefix: Bytes(std::mem::take(&mut upload.prefix)),
            sha256: format!("{:x}", std::mem::take(&mut upload.digest).finalize()),
        };
        stage.state = State::Sealed(Some(probe.clone()));
        Ok(probe)
    }

    pub(in crate::engine) fn probe(&self, token: &str) -> Result<Option<StagedProbe>, Error> {
        let stage = self.lookup(token)?;
        let stage = stage.lock().map_err(|_| Error::Poisoned)?;
        stage.sealed().cloned()
    }
}

impl Engine {
    pub(in crate::engine) fn staged_attachment(&self, token: &str) -> Result<Bytes, Error> {
        let stage = self.attachments.lookup(token)?;
        let mut stage = stage.lock().map_err(|_| Error::Poisoned)?;
        stage.sealed()?;
        stage.file.rewind().map_err(StorageError::backend)?;
        let mut bytes = Vec::new();
        stage
            .file
            .read_to_end(&mut bytes)
            .map_err(StorageError::backend)?;
        Ok(Bytes(bytes))
    }
}
