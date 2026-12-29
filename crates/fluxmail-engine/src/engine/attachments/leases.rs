//! Leases belong to the engine, not to workers (which can outlive it).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use fluxmail_proto::{AttachmentRef, Bytes, Event, Response};

use super::Engine;
use crate::{Abandon, Error, StorageError};

mod staging;
#[cfg(test)]
mod tests;

#[derive(Default)]
pub(in crate::engine) struct Leases {
    /// Where staged files lie, if not in the system's temporary folder.
    scratch: Option<PathBuf>,
    staged: Mutex<HashMap<String, Arc<Mutex<staging::Stage>>>>,
    retention: Mutex<Retention>,
}

#[derive(Default)]
struct Retention {
    last: u64,
    operations: HashMap<u64, Phase>,
}

enum Phase {
    Registered,
    /// Given up with the operation, so that nobody waits for the download.
    Fetching(Abandon),
}

impl Leases {
    pub(in crate::engine) fn begin(&self) -> Result<u64, Error> {
        let mut state = self.retention.lock().map_err(|_| Error::Poisoned)?;
        let operation = state.last.checked_add(1).ok_or_else(|| {
            Error::InvalidRetention("no attachment retention identifiers left".into())
        })?;
        state.last = operation;
        state.operations.insert(operation, Phase::Registered);
        Ok(operation)
    }

    pub(in crate::engine) fn cancel(&self, operation: u64) -> Result<(), Error> {
        let phase = self
            .retention
            .lock()
            .map_err(|_| Error::Poisoned)?
            .operations
            .remove(&operation);
        if let Some(Phase::Fetching(abandon)) = phase {
            abandon.abandon();
        }
        Ok(())
    }

    fn claim(&self, operation: u64) -> Result<Option<Abandon>, Error> {
        let mut state = self.retention.lock().map_err(|_| Error::Poisoned)?;
        let Some(phase @ Phase::Registered) = state.operations.get_mut(&operation) else {
            return Ok(None);
        };
        let abandon = Abandon::default();
        *phase = Phase::Fetching(abandon.clone());
        Ok(Some(abandon))
    }
}

impl Engine {
    pub(in crate::engine) fn set_attachment_retained(
        &self,
        source: &AttachmentRef,
        retained: bool,
        operation: u64,
    ) -> Result<Response, Error> {
        let Some(abandon) = self.attachments.claim(operation)? else {
            return Ok(Response::AttachmentRetentionCanceled);
        };
        // Even a failed fetch consumes the lease. Neither mutex is held
        // while waiting for the worker, and a cancellation wins over a late
        // fetch failure as well as over a late successful download.
        let data = self.retention_data(source, retained, &abandon);
        match self.finish_retention(source, operation, data) {
            Err(Error::Storage(StorageError::Full)) => Ok(Response::AttachmentStorageFull),
            result => result,
        }
    }

    fn retention_data(
        &self,
        source: &AttachmentRef,
        retained: bool,
        abandon: &Abandon,
    ) -> Result<Option<Bytes>, Error> {
        // Releasing needs no bytes, and storage checks the file itself.
        if !retained {
            return Ok(None);
        }
        if !self.shared.lock()?.attachment_member(source)? {
            return Err(Error::MessageGone(source.message));
        }
        self.read_attachment(source.message, source.part.clone(), None, abandon, false)
            .map(Some)
    }

    fn finish_retention(
        &self,
        source: &AttachmentRef,
        operation: u64,
        data: Result<Option<Bytes>, Error>,
    ) -> Result<Response, Error> {
        // Take the storage lock first so cancellation can still win while
        // waiting for unrelated writes. From removal through the atomic
        // membership check + commit, cancel cannot observe a partial result.
        let storage = self.shared.lock();
        let mut state = self
            .attachments
            .retention
            .lock()
            .map_err(|_| Error::Poisoned)?;
        if state.operations.remove(&operation).is_none() {
            return Ok(Response::AttachmentRetentionCanceled);
        }
        let data = data?;
        let mut storage = storage?;
        if data.is_some() {
            crate::ops::ensure_durable(&*storage, &[source.message])?;
        }
        if !storage.retain_attachment(source, data.as_ref().map(|bytes| bytes.0.as_slice()))? {
            return Err(Error::MessageGone(source.message));
        }
        drop(state);
        // Release commits before eviction. A maintenance failure must not
        // report the pin as still held or suppress the change notification.
        if data.is_none()
            && storage
                .prune_parts(self.shared.options.part_cache_bytes)
                .is_err()
        {
            log::warn!("could not prune the attachment cache after releasing a pin");
        }
        storage.publish(Event::AttachmentChanged {
            change: fluxmail_proto::AttachmentChange::Retention,
        });
        Ok(Response::SetAttachmentRetained)
    }
}
