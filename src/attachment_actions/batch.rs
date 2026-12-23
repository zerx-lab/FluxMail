//! Store-owned batch exports and bounded confirmation groups.

use std::path::Path;
use std::sync::Arc;

use fluxmail_proto::{Attachment, AttachmentAction, MessageId};
use nsh_core::element::{blocking, pick_paths};
use nsh_core::file_dialog::OpenDialog;

use super::export::{attachment_filename, confirm_save, policy};
use super::{AttachmentActions, AttachmentData, history_source, reader_generation, record_use};
use crate::attachment_security::PolicyDecision;
use crate::extensions::Extensions;
use crate::store::{Message, Store};
use crate::ui::reader as styled;

/// A file of a batch, with its bytes where the page had them already.
struct BatchFile {
    message: MessageId,
    generation: Option<u64>,
    attachment: Attachment,
    cached: Option<(u64, Arc<Vec<u8>>)>,
}

impl AttachmentActions {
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
        store.run_operation(async move {
            match gather.await {
                Some((files, missing)) => {
                    let files = files
                        .into_iter()
                        .map(|(message, generation, attachment)| BatchFile {
                            message,
                            generation: Some(generation),
                            attachment,
                            cached: None,
                        })
                        .collect();
                    run_batch(store, extensions, files, missing).await;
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
        // Nothing of the page is in reach once the batch runs. Take what its
        // cache holds now; the export itself never fills it.
        let files: Vec<_> = self.cache.with(|cache| {
            files
                .map(|(message, generation, attachment)| BatchFile {
                    cached: cache.snapshot(message, &attachment.part),
                    message,
                    generation,
                    attachment,
                })
                .collect()
        });
        let (store, extensions) = (self.store, self.extensions);
        if files.is_empty() || !store.claim_attachment_batch() {
            return;
        }
        store.run_operation(async move {
            run_batch(store, extensions, files, missing).await;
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
) {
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
        return;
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
    match pick_paths(OpenDialog::folders()).await {
        Ok(dirs) => {
            if let Some(dir) = dirs.and_then(|dirs| dirs.into_iter().next()) {
                store.begin_attachment_batch(total, missing);
                save_to_folder(store, extensions, &dir, files, missing).await;
            }
        }
        Err(error) => store.report("notifications.attachment", Message::Unavailable(error)),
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
) {
    let total = files.len().saturating_add(missing);
    let mut saved = 0;
    let mut pending = PendingSaves::default();
    for file in files {
        if store.attachment_batch_stopping() {
            break;
        }
        saved += save_batch_file(store, extensions, dir, file, &mut pending).await;
        store.advance_attachment_batch(saved);
    }
    saved += pending.flush(store, dir).await;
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
}

/// Saves one file of a batch, or leaves it to `pending` where the person has
/// to agree first. Returns how many files reached the disk.
async fn save_batch_file(
    store: Store,
    extensions: Extensions,
    dir: &Path,
    file: BatchFile,
    pending: &mut PendingSaves,
) -> usize {
    let BatchFile {
        message,
        generation,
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
            Err(_) => return 0,
        },
    };
    let data = AttachmentData {
        source: history_source(message, generation, &attachment),
        attachment,
        bytes,
    };
    match policy(extensions, message, &data, AttachmentAction::Save).await {
        Ok(PolicyDecision::Deny) | Err(_) => 0,
        Ok(PolicyDecision::Confirm) => {
            let mut saved = 0;
            // Reported sizes are estimates. Bound the bytes we actually retain,
            // and ask about a single oversized part before fetching another.
            if pending.exceeds_budget(&data) {
                saved += pending.flush(store, dir).await;
            }
            if !pending.declined {
                pending.push(data);
                if pending.full() {
                    saved += pending.flush(store, dir).await;
                }
            }
            saved
        }
        Ok(PolicyDecision::Allow | PolicyDecision::Warn) => {
            usize::from(save_in_folder(store, dir, data).await)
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
    async fn flush(&mut self, store: Store, dir: &Path) -> usize {
        if store.attachment_batch_stopping() {
            return 0;
        }
        let Some(first) = self.files.first() else {
            return 0;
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
            self.files.clear();
            return 0;
        }
        let mut saved = 0;
        for file in self.files.drain(..) {
            saved += usize::from(save_in_folder(store, dir, file).await);
        }
        saved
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
