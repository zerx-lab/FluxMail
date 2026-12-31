//! Store-owned batch exports and bounded confirmation groups.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use fluxmail_proto::{Attachment, AttachmentAction, AttachmentRef, MessageId};
use nsh_core::element::blocking;
use nsh_core::prelude::file_dialog;

use super::export::{attachment_filename, confirm_save, policy};
use super::{AttachmentActions, AttachmentData, reader_generation, record_use};
use crate::attachment_security::PolicyDecision;
use crate::extensions::Extensions;
use crate::store::{Message, Store};
use crate::ui::reader as styled;

/// A file of a batch, with its bytes where the page had them already.
struct BatchFile {
    message: MessageId,
    generation: Option<u64>,
    indexed: bool,
    attachment: Attachment,
    cached: Option<(u64, Arc<Vec<u8>>)>,
}

/// A retry is scoped to the current search. Keep only identities, never
/// the chosen folder, approval decisions, filenames or file contents.
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Unsaved {
    scope: u64,
    files: HashSet<AttachmentRef>,
}

impl AttachmentActions {
    pub(crate) fn unsaved_count(self) -> usize {
        self.unsaved.with(|batch| batch.files.len())
    }

    pub(crate) fn unsaved_files(self) -> Vec<AttachmentRef> {
        self.unsaved
            .with_untracked(|batch| batch.files.iter().cloned().collect())
    }

    pub(crate) fn dismiss_unsaved(self) {
        self.unsaved.update(|batch| {
            batch.scope = batch.scope.wrapping_add(1);
            batch.files.clear();
        });
    }

    pub(super) fn saved_individually(self, source: &AttachmentRef) {
        if self.owner.is_live()
            && self
                .unsaved
                .with_untracked(|batch| batch.files.contains(source))
        {
            self.unsaved.update(|batch| {
                batch.files.remove(source);
            });
        }
    }

    /// The save can finish after the tab closes or switches accounts. Only
    /// publish a result back to its original page and search.
    fn publish_unsaved(self) -> impl FnOnce(Option<HashSet<AttachmentRef>>) {
        let scope = self.unsaved.with_untracked(|batch| batch.scope);
        move |remaining| {
            if let Some(files) = remaining
                && self.original.is_some()
                && self.owner.is_live()
                && self.unsaved.with_untracked(|batch| batch.scope == scope)
            {
                self.unsaved.set(Unsaved { scope, files });
            }
        }
    }

    pub(crate) fn save_group(self, message: MessageId, files: &[Attachment]) {
        self.save_batch(
            files
                .iter()
                .map(|file| (message, self.generation, file.clone())),
            0,
        );
    }

    /// Saves `files` to a folder, one batch at a time. `missing` more were
    /// asked for but are gone: the result counts them.
    pub(crate) fn save_indexed_batch(
        self,
        files: Vec<(MessageId, u64, Attachment)>,
        missing: usize,
    ) {
        self.save_batch(
            files
                .into_iter()
                .map(|(id, generation, file)| (id, Some(generation), file)),
            missing,
        );
    }

    /// Like [`Self::save_indexed_batch`], for files that `gather` has to look
    /// up first: `None` from it means that it could not.
    pub(crate) fn save_gathered(
        self,
        gather: impl Future<Output = Option<(Vec<(MessageId, u64, Attachment)>, usize)>> + 'static,
    ) {
        let (store, extensions) = (self.store, self.extensions);
        if !styled::can_save_files() || !store.claim_attachment_batch() {
            return;
        }
        let publish = self.publish_unsaved();
        store.run_operation(async move {
            match gather.await {
                Some((files, missing)) => {
                    let files = files
                        .into_iter()
                        .map(|(message, generation, attachment)| BatchFile {
                            message,
                            generation: Some(generation),
                            indexed: true,
                            attachment,
                            cached: None,
                        })
                        .collect();
                    publish(run_batch(store, extensions, files, missing).await);
                }
                None => store.report(
                    "notifications.attachment",
                    Message::Label("attachments.selection_failed"),
                ),
            }
            store.end_attachment_batch();
        });
    }

    fn save_batch(
        self,
        files: impl Iterator<Item = (MessageId, Option<u64>, Attachment)>,
        missing: usize,
    ) {
        if !styled::can_save_files() {
            return;
        }
        // Take what the page cache holds now. A save does not need the
        // original page to stay open and never fills its cache.
        let files: Vec<_> = self.cache.with(|cache| {
            files
                .map(|(message, generation, attachment)| BatchFile {
                    cached: cache.snapshot(message, &attachment.part),
                    message,
                    generation,
                    indexed: self.original.is_some(),
                    attachment,
                })
                .collect()
        });
        let (store, extensions) = (self.store, self.extensions);
        if files.is_empty() || !store.claim_attachment_batch() {
            return;
        }
        let publish = self.publish_unsaved();
        store.run_operation(async move {
            publish(run_batch(store, extensions, files, missing).await);
            store.end_attachment_batch();
        });
    }
}

/// Asks for a folder and saves `files` there. With nothing left to save it
/// only says so.
async fn run_batch(
    store: Store,
    extensions: Extensions,
    mut files: Vec<BatchFile>,
    missing: usize,
) -> Option<HashSet<AttachmentRef>> {
    let total = files.len().saturating_add(missing);
    if files.is_empty() {
        store.report(
            "notifications.attachment",
            Message::Invalid(nsh_core::t!(
                "mail.reader.attachment_saved_missing",
                saved = 0,
                total = total,
                missing = missing
            )),
        );
        return Some(HashSet::new());
    }
    // Only a reader group can be unbound. Stamp the entire message once,
    // before the folder picker, without reaching back into the page.
    if let Some(first) = files.first()
        && first.generation.is_none()
    {
        let generation = reader_generation(store, first.message).await;
        for file in &mut files {
            file.generation = generation;
        }
    }
    match file_dialog().open_folder().await {
        Ok(Some(dir)) => {
            store.begin_attachment_batch(total, missing);
            Some(save_to_folder(store, extensions, &dir, files, missing).await)
        }
        Ok(None) => None,
        Err(error) => {
            store.report("notifications.attachment", Message::Unavailable(error));
            None
        }
    }
}

/// Saves the files one after another and tells how it ended. Each download
/// checks the source its name came from, so mail that arrives or moves
/// meanwhile does not matter.
async fn save_to_folder(
    store: Store,
    extensions: Extensions,
    dir: &Path,
    files: Vec<BatchFile>,
    missing: usize,
) -> HashSet<AttachmentRef> {
    let total = files.len().saturating_add(missing);
    let mut progress = Progress {
        store,
        dir,
        saved: 0,
        unsaved: files
            .iter()
            .filter(|file| file.indexed)
            .filter_map(|file| {
                Some(AttachmentRef {
                    message: file.message,
                    generation: file.generation?,
                    part: file.attachment.part.clone(),
                })
            })
            .collect(),
    };
    let mut pending = PendingSaves::default();
    for file in files {
        if store.attachment_batch_stopping() {
            break;
        }
        save_batch_file(&mut progress, extensions, file, &mut pending).await;
    }
    pending.flush(&mut progress).await;
    let saved = progress.saved;
    if saved == total {
        store.notifications().done(if total == 1 {
            nsh_core::t!("mail.reader.attachment_saved_one")
        } else {
            nsh_core::t!("mail.reader.attachment_saved_all", count = saved)
        });
    } else if store.attachment_batch_stopping() {
        store.notifications().done(nsh_core::t!(
            "mail.reader.attachment_saved_stopped",
            saved = saved,
            total = total
        ));
    } else {
        store.report(
            "notifications.attachment",
            Message::Invalid(if missing == 0 {
                nsh_core::t!(
                    "mail.reader.attachment_saved_partial",
                    saved = saved,
                    total = total
                )
            } else {
                nsh_core::t!(
                    "mail.reader.attachment_saved_missing",
                    saved = saved,
                    total = total,
                    missing = missing
                )
            }),
        );
    }
    progress.unsaved
}

/// Count a file once its result is known. A group waiting for the person's
/// consent is still unfinished, even if its last download has completed.
struct Progress<'a> {
    store: Store,
    dir: &'a Path,
    saved: usize,
    unsaved: HashSet<AttachmentRef>,
}

impl Progress<'_> {
    fn finish(&mut self, saved: bool) {
        self.saved += usize::from(saved);
        self.store.advance_attachment_batch(self.saved);
    }

    async fn save(&mut self, mut data: AttachmentData) {
        let valid = data.validate(self.store).await.is_ok();
        let original = data.catalog.take();
        let saved = valid && save_in_folder(self.store, self.dir, data).await;
        if saved && let Some(source) = original {
            self.unsaved.remove(&source);
        }
        self.finish(saved);
    }
}

/// Saves one file of a batch, or leaves it to `pending` where the person has
/// to agree first.
async fn save_batch_file(
    progress: &mut Progress<'_>,
    extensions: Extensions,
    file: BatchFile,
    pending: &mut PendingSaves,
) {
    let store = progress.store;
    let BatchFile {
        message,
        generation,
        indexed,
        attachment,
        cached,
    } = file;
    let bytes = match cached {
        Some((stamp, bytes)) if Some(stamp) == generation => bytes,
        _ => match store
            .attachment(message, attachment.part.clone(), generation, None)
            .await
        {
            Ok(bytes) => Arc::new(bytes),
            Err(_) => return progress.finish(false),
        },
    };
    let data = AttachmentData::from_part(message, generation, attachment, bytes, indexed);
    match policy(extensions, message, &data, AttachmentAction::Save).await {
        Ok(PolicyDecision::Deny) | Err(_) => progress.finish(false),
        Ok(PolicyDecision::Confirm) => {
            // Reported sizes are estimates. Bound the bytes we actually retain,
            // and ask about a single oversized part before fetching another.
            if pending.exceeds_budget(&data) {
                pending.flush(progress).await;
            }
            if pending.declined {
                progress.finish(false);
            } else if !store.attachment_batch_stopping() {
                pending.push(data);
                if pending.full() {
                    pending.flush(progress).await;
                }
            }
        }
        Ok(PolicyDecision::Allow | PolicyDecision::Warn) => {
            progress.save(data).await;
        }
    }
}

#[derive(Default)]
struct PendingSaves {
    files: Vec<AttachmentData>,
    bytes: usize,
    declined: bool,
}

impl PendingSaves {
    const BYTES: usize = 8 * 1024 * 1024;
    const FILES: usize = 16;

    fn exceeds_budget(&self, next: &AttachmentData) -> bool {
        !self.files.is_empty() && self.bytes.saturating_add(next.bytes.capacity()) > Self::BYTES
    }

    fn push(&mut self, file: AttachmentData) {
        self.bytes += file.bytes.capacity();
        self.files.push(file);
    }

    fn full(&self) -> bool {
        self.bytes >= Self::BYTES || self.files.len() >= Self::FILES
    }

    /// Asks about the files that wait and saves them if the person agrees.
    /// Somebody who cancelled the batch is asked nothing more.
    async fn flush(&mut self, progress: &mut Progress<'_>) {
        let store = progress.store;
        if store.attachment_batch_stopping() {
            return;
        }
        let Some(first) = self.files.first() else {
            return;
        };
        let name = attachment_filename(&first.attachment);
        let approved = match confirm_save(&name, self.files.len()).await {
            Ok(approved) => approved,
            Err(error) => {
                store.report("notifications.attachment", error);
                false
            }
        };
        self.bytes = 0;
        if !approved {
            // Do not keep prompting on later batches after cancellation. Other
            // files that do not require confirmation still follow their policy.
            self.declined = true;
        }
        for file in self.files.drain(..) {
            // The user can stop while the prompt is open or while any one
            // of the approved files is being written to a slow disk.
            if store.attachment_batch_stopping() {
                break;
            }
            if approved {
                progress.save(file).await;
            } else {
                progress.finish(false);
            }
        }
    }
}

async fn save_in_folder(store: Store, dir: &Path, data: AttachmentData) -> bool {
    let dir = dir.to_owned();
    let name = attachment_filename(&data.attachment);
    let Ok(Ok((_, source))) = blocking(move || data.save(&dir, &name)).await else {
        return false;
    };
    record_use(store, source);
    true
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{AttachmentLocation, PartId};

    use super::*;

    #[test]
    fn attachment_confirmation_batches_bound_actual_allocations_and_tiny_files() {
        let file = |bytes| AttachmentData {
            source: None,
            catalog: None,
            attachment: Attachment {
                part: PartId("2".into()),
                name: Some("report.bin".into()),
                mime_type: "application/octet-stream".into(),
                size: 1,
                content_id: None,
                inline: false,
                location: AttachmentLocation::Remote,
            },
            bytes: Arc::new(vec![0; bytes]),
        };
        let mut batch = PendingSaves::default();
        batch.push(file(1));
        assert!(batch.exceeds_budget(&file(PendingSaves::BYTES)));
        assert!(!batch.exceeds_budget(&file(PendingSaves::BYTES - 1)));
        for _ in 1..PendingSaves::FILES {
            assert!(!batch.full());
            batch.push(file(0));
        }
        assert!(batch.full());

        let mut single = PendingSaves::default();
        let oversized = file(PendingSaves::BYTES + 1);
        assert!(!single.exceeds_budget(&oversized));
        single.push(oversized);
        assert!(single.full());
    }
}
