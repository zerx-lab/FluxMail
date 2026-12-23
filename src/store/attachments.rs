//! The batch of attachments that is being saved, and what fetching changed.
//!
//! One batch runs at a time and belongs to the store, not to the page that
//! started it: closing the attachment center or the message neither stops it
//! nor loses its result.

use fluxmail_proto::{AccountId, FailureKind, MessageId, PartId, Query, Response, SyncState};
use nsh_core::prelude::*;

use super::Store;

/// How far the running batch is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AttachmentBatch {
    pub(crate) total: usize,
    /// Files dealt with, whether they could be saved or not.
    pub(crate) finished: usize,
    pub(crate) saved: usize,
    /// The person cancelled: the file under way is the last one.
    pub(crate) stopping: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Saving {
    Idle,
    /// The folder dialog is open: nothing to show yet, but no second batch.
    Choosing,
    Running(AttachmentBatch),
}

#[derive(Clone, Copy)]
pub(super) struct AttachmentSaves {
    saving: Signal<Saving>,
    fetches: Signal<u64>,
}

impl AttachmentSaves {
    pub(super) fn new() -> Self {
        Self {
            saving: signal(Saving::Idle),
            fetches: signal(0),
        }
    }
}

impl Store {
    /// The accounts whose server refused the sign-in (untracked). The engine
    /// waits for new credentials there, and asking for anything else would
    /// send it the refused ones once more.
    pub(crate) fn refused_accounts(self) -> Vec<AccountId> {
        self.sync.with_untracked(|known| {
            known
                .iter()
                .filter(|sync| {
                    matches!(
                        &sync.state,
                        SyncState::Failed(failure) if failure.kind == FailureKind::Unauthenticated
                    )
                })
                .map(|sync| sync.account)
                .collect()
        })
    }

    /// Whether a batch holds the way for the next one (tracked).
    pub(crate) fn saving_attachments(self) -> bool {
        self.attachment_saves
            .saving
            .with(|saving| *saving != Saving::Idle)
    }

    /// The running batch, once it has a folder (tracked).
    pub(crate) fn attachment_batch(self) -> Option<AttachmentBatch> {
        match self.attachment_saves.saving.get() {
            Saving::Running(batch) => Some(batch),
            Saving::Idle | Saving::Choosing => None,
        }
    }

    /// Takes the way for a new batch; `false` while another one has it.
    pub(crate) fn claim_attachment_batch(self) -> bool {
        if untracked(|| self.saving_attachments()) {
            return false;
        }
        self.attachment_saves.saving.set(Saving::Choosing);
        true
    }

    /// The claimed batch starts with `total` files, `missing` of which are
    /// gone already.
    pub(crate) fn begin_attachment_batch(self, total: usize, missing: usize) {
        self.attachment_saves
            .saving
            .set(Saving::Running(AttachmentBatch {
                total,
                finished: missing,
                saved: 0,
                stopping: false,
            }));
    }

    fn change_batch(self, change: impl FnOnce(&mut AttachmentBatch)) {
        if let Some(mut batch) = untracked(|| self.attachment_batch()) {
            change(&mut batch);
            self.attachment_saves.saving.set(Saving::Running(batch));
        }
    }

    /// One more file is dealt with; `saved` are on disk by now.
    pub(crate) fn advance_attachment_batch(self, saved: usize) {
        self.change_batch(|batch| {
            batch.finished = batch.finished.saturating_add(1);
            batch.saved = saved;
        });
    }

    /// Stops the batch before its next file. What it saved stays.
    pub(crate) fn stop_attachment_batch(self) {
        self.change_batch(|batch| batch.stopping = true);
    }

    pub(crate) fn attachment_batch_stopping(self) -> bool {
        untracked(|| self.attachment_batch()).is_some_and(|batch| batch.stopping)
    }

    pub(crate) fn end_attachment_batch(self) {
        self.attachment_saves.saving.set(Saving::Idle);
        self.attachments_fetched();
    }

    /// A dismissed picker can abandon its copy, but the backend may already
    /// be caching the part and evicting others. Finish observing that request
    /// under the store so open catalogs refresh even after cancellation.
    pub(crate) async fn fetch_for_compose(
        self,
        message: MessageId,
        part: PartId,
        generation: Option<u64>,
    ) -> Result<Vec<u8>, FailureKind> {
        let (tx, rx) = async_channel::bounded(1);
        self.run_operation(async move {
            if tx.is_closed() {
                return;
            }
            let query = match generation {
                Some(generation) => Query::IndexedAttachment {
                    message,
                    part,
                    generation,
                    range: None,
                },
                None => Query::Attachment {
                    message,
                    part,
                    range: None,
                },
            };
            let result = match self.query_raw(query).await {
                Ok(Response::IndexedAttachment(bytes)) if generation.is_some() => Ok(bytes.0),
                Ok(Response::Attachment(bytes)) if generation.is_none() => Ok(bytes.0),
                Err(error) => Err(error.kind),
                _ => Err(FailureKind::Unavailable),
            };
            if result.is_ok() {
                self.attachments_fetched();
            }
            drop(tx.try_send(result));
        });
        rx.recv().await.map_err(|_| FailureKind::Unavailable)?
    }

    /// Notes that the app downloaded a part. The engine sends no event for
    /// it, though cached states and exact sizes in a result page change.
    pub(crate) fn attachments_fetched(self) {
        self.attachment_saves
            .fetches
            .update(|count| *count = count.wrapping_add(1));
    }

    /// Changes after each download the app asked for (tracked).
    pub(crate) fn attachment_fetches(self) -> u64 {
        self.attachment_saves.fetches.get()
    }
}
