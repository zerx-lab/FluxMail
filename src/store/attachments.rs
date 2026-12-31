//! Batch saves and invalidation of attachment results.
//!
//! One batch runs at a time and belongs to the store, not to the page that
//! started it: closing the attachment center or the message neither stops it
//! nor loses its result.

use fluxmail_proto::{
    AccountId, Failure, FailureKind, MessageId, PartId, Query, Response, SyncState,
};
use nsh_core::prelude::*;

use super::{SharedBackend, Store};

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
    results_revision: Signal<u64>,
}

impl AttachmentSaves {
    pub(super) fn new() -> Self {
        Self {
            saving: signal(Saving::Idle),
            results_revision: signal(0),
        }
    }
}

impl Store {
    pub(crate) async fn local_attachment_preview(
        self,
        source: fluxmail_proto::AttachmentRef,
        remaining: u64,
    ) -> Result<fluxmail_proto::LocalAttachmentPreview, super::Message> {
        match self
            .request(Query::LocalAttachmentPreview { source, remaining })
            .await?
        {
            Response::LocalAttachmentPreview(preview) => Ok(preview),
            _ => Err(super::Message::MailOperation),
        }
    }

    pub(crate) async fn local_attachment_previews(
        self,
        message: MessageId,
        generation: u64,
        parts: Vec<PartId>,
        remaining: u64,
    ) -> Result<Vec<fluxmail_proto::LocalAttachmentPreview>, super::Message> {
        if let [part] = parts.as_slice() {
            let source = fluxmail_proto::AttachmentRef {
                message,
                generation,
                part: part.clone(),
            };
            return self
                .local_attachment_preview(source, remaining)
                .await
                .map(|preview| vec![preview]);
        }
        let count = parts.len();
        if count == 0 {
            return Ok(Vec::new());
        }
        match self
            .request(Query::LocalAttachmentPreviews {
                message,
                generation,
                parts,
                remaining,
            })
            .await?
        {
            Response::LocalAttachmentPreviews(reads) if reads.len() == count => Ok(reads),
            _ => Err(super::Message::MailOperation),
        }
    }

    pub(crate) async fn attachment_selection_current(
        self,
        files: Vec<fluxmail_proto::AttachmentRef>,
    ) -> Result<bool, super::Message> {
        let count = files.len();
        match self.request(Query::ValidateAttachments { files }).await? {
            Response::ValidateAttachments(valid) => {
                Ok(valid.len() == count && valid.into_iter().all(|file| file))
            }
            _ => Err(super::Message::MailOperation),
        }
    }

    pub(crate) async fn compare_attachments(
        self,
        files: Vec<fluxmail_proto::AttachmentRef>,
    ) -> Result<fluxmail_proto::AttachmentComparison, super::Message> {
        match self.request(Query::CompareAttachments { files }).await? {
            Response::CompareAttachments(report) => Ok(report),
            _ => Err(super::Message::MailOperation),
        }
    }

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

    /// A user-initiated metadata read can hit an offline account between
    /// two successful syncs. No sync error will be reported in that case.
    pub(crate) fn attachments_wait_for_sync(self, accounts: &[AccountId]) {
        self.awaiting_sync.with(|waiting| {
            waiting.extend(accounts.iter().copied());
        });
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
    }

    /// Older backends don't report cache writes. Observe even a ranged
    /// request until it finishes: the server may have sent the whole file,
    /// evicting a cached part in another account after the caller left.
    pub(super) async fn legacy_attachment(
        self,
        backend: SharedBackend,
        query: Query,
    ) -> Result<Response, Failure> {
        let (tx, rx) = async_channel::bounded(1);
        self.run_operation(async move {
            if tx.is_closed() {
                return;
            }
            let result = backend.request(query).await;
            if result.is_ok() {
                self.invalidate_attachment_results();
            }
            drop(tx.try_send(result));
        });
        rx.recv().await.map_err(|_| {
            Failure::new(
                FailureKind::Unavailable,
                "the attachment request was interrupted",
            )
        })?
    }
    pub(crate) async fn fetch_for_compose(
        self,
        message: MessageId,
        part: PartId,
        generation: Option<u64>,
    ) -> Result<Vec<u8>, FailureKind> {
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
        match self.query_raw(query).await {
            Ok(Response::IndexedAttachment(bytes)) if generation.is_some() => Ok(bytes.0),
            Ok(Response::Attachment(bytes)) if generation.is_none() => Ok(bytes.0),
            Err(error) => Err(error.kind),
            _ => Err(FailureKind::Unavailable),
        }
    }

    /// Changes to existing rows need a fresh result page, not a source scan.
    pub(super) fn invalidate_attachment_results(self) {
        self.attachment_saves
            .results_revision
            .update(|revision| *revision = revision.wrapping_add(1));
    }

    pub(crate) fn attachment_results_revision(self) -> u64 {
        self.attachment_saves.results_revision.get()
    }
}
