//! Shared message-scoped attachment preview, inspection and export. Previews and
//! files opened in other apps belong to the page owner, not a transient result
//! row, menu, or preview stage; saves belong to the store and outlive the page.

mod batch;
mod export;
mod find;
mod preview;

pub(crate) use find::TextMatch;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use fluxmail_proto::{
    Attachment, AttachmentAction, AttachmentContent, AttachmentRef, AttachmentSecurityReport,
    Command, MessageId, PartId, Query, Response,
};
use nsh_core::element::blocking;
use nsh_core::prelude::{Owner, SharedString, Signal, Spawned, Stored, signal, stored};

use crate::attachment_security::inspect_attachment_bytes;
use crate::extensions::{AttachmentInspectionInput, Extensions, ensure_extensions};
use crate::nav::{Nav, ensure_nav};
use crate::store::{Message, Store, use_store};
use preview::AttachmentPreviewState;

/// A center can stay mounted while many messages are opened. Retain only
/// the current message; a late fetch must not repopulate another session.
/// Each part keeps the generation of the MIME source it was read from:
/// another source may reuse its number.
#[derive(Default)]
struct PartCache {
    message: Option<MessageId>,
    parts: HashMap<PartId, (u64, Arc<Vec<u8>>)>,
}

impl PartCache {
    fn select(&mut self, message: Option<MessageId>) {
        if self.message != message {
            self.message = message;
            self.parts.clear();
        }
    }

    fn snapshot(&self, message: MessageId, part: &PartId) -> Option<(u64, Arc<Vec<u8>>)> {
        if self.message != Some(message) {
            return None;
        }
        self.parts.get(part).cloned()
    }

    fn get(&self, message: MessageId, generation: u64, part: &PartId) -> Option<Arc<Vec<u8>>> {
        let (cached, bytes) = self.snapshot(message, part)?;
        (cached == generation).then_some(bytes)
    }

    fn insert(&mut self, message: MessageId, generation: u64, part: PartId, bytes: &Arc<Vec<u8>>) {
        if self.message == Some(message) {
            self.parts.insert(part, (generation, Arc::clone(bytes)));
        }
    }
}

// A reader may show material that has no catalog entry. In the absence of
// a token still allow direct reads, but never reuse bytes or record history.
pub(crate) async fn reader_generation(store: Store, message: MessageId) -> Option<u64> {
    match store
        .query_raw(Query::AttachmentGeneration { message })
        .await
    {
        Ok(Response::AttachmentGeneration(generation)) => generation,
        _ => None,
    }
}

fn history_source(
    message: MessageId,
    generation: Option<u64>,
    file: &Attachment,
) -> Option<AttachmentRef> {
    if file.inline || file.part.0.starts_with("secure:") {
        return None;
    }
    Some(AttachmentRef {
        message,
        generation: generation?,
        part: file.part.clone(),
    })
}

fn record_use(store: Store, source: Option<AttachmentRef>) {
    if let Some(source) = source {
        // The engine validates membership (including opaque MIME envelopes)
        // and the original generation again at commit.
        store.run_operation(async move {
            if store
                .send_raw(Command::RecordAttachmentUse { source })
                .await
                .is_err()
            {
                log::warn!("could not record recent attachment use");
            }
        });
    }
}

/// Where the files of a message being written are, by the part ids its editor
/// gave them. `None` once a file was removed.
type DraftFiles = Rc<dyn Fn(&PartId) -> Option<AttachmentContent>>;

#[derive(Clone, Copy)]
pub(crate) struct AttachmentActions {
    store: Store,
    draft: Option<Stored<DraftFiles>>,
    generation: Option<u64>,
    extensions: Extensions,
    original: Option<Nav>,
    /// The files being saved or opened one by one.
    busy: Signal<HashSet<(MessageId, PartId)>>,
    unsaved: Signal<batch::Unsaved>,
    preview: Signal<Option<AttachmentPreviewState>>,
    /// What fills the preview. Another preview takes its place, so that a
    /// file nobody waits for holds up no other.
    preview_task: Stored<Option<Spawned<()>>>,
    cache: Stored<PartCache>,
    owner: Owner,
}

impl AttachmentActions {
    pub(crate) fn new() -> Self {
        Self::create(use_store(), Some(ensure_nav()), None)
    }

    pub(crate) fn for_reader(store: Store, message: MessageId) -> Self {
        Self::create(store, None, Some(message))
    }

    /// For the files of a message being written. They belong to no stored
    /// message, so nothing is cached or recorded as used.
    pub(crate) fn for_draft(
        store: Store,
        files: impl Fn(&PartId) -> Option<AttachmentContent> + 'static,
    ) -> Self {
        let files: DraftFiles = Rc::new(files);
        Self {
            draft: Some(stored(files)),
            ..Self::create(store, None, None)
        }
    }

    fn create(store: Store, original: Option<Nav>, message: Option<MessageId>) -> Self {
        let cache = stored(PartCache {
            message,
            ..PartCache::default()
        });
        Self {
            store,
            draft: None,
            extensions: ensure_extensions(),
            original,
            generation: None,
            busy: signal(HashSet::new()),
            unsaved: signal(batch::Unsaved::default()),
            preview: signal(None),
            preview_task: stored(None),
            cache,
            owner: Owner::current(),
        }
    }

    pub(crate) fn indexed(self, generation: u64) -> Self {
        Self {
            generation: Some(generation),
            ..self
        }
    }

    /// Whether this one file is being saved or opened (tracked).
    pub(crate) fn busy(self, message: MessageId, part: &PartId) -> bool {
        self.busy
            .with(|busy| busy.iter().any(|(id, busy)| *id == message && busy == part))
    }

    /// Whether a batch runs, for this page or another (tracked).
    pub(crate) fn saving_batch(self) -> bool {
        self.store.saving_attachments()
    }

    /// Printing and saving outlive the page owner. Take the stamped snapshot
    /// now and check the stamp asynchronously before using the bytes. None
    /// once the page is gone.
    pub(crate) fn cached(self, message: MessageId, part: &PartId) -> Option<(u64, Arc<Vec<u8>>)> {
        self.cache
            .try_with(|cache| cache.snapshot(message, part))
            .flatten()
    }

    async fn bind(self, message: MessageId) -> Result<Self, Message> {
        if self.original.is_some() || self.draft.is_some() {
            return Ok(self);
        }
        let generation = reader_generation(self.store, message).await;
        if self.generation.is_some() && generation != self.generation {
            return Err(Message::Label("attachments.selection_failed"));
        }
        Ok(Self { generation, ..self })
    }

    fn cached_part(self, message: MessageId, part: &PartId) -> Option<Arc<Vec<u8>>> {
        let generation = self.generation?;
        self.cache
            .try_with(|cache| cache.get(message, generation, part))
            .flatten()
    }

    pub(crate) async fn fetch(
        self,
        message: MessageId,
        part: PartId,
    ) -> Result<Arc<Vec<u8>>, Message> {
        self.bind(message).await?.full(message, part).await
    }

    async fn full(self, message: MessageId, part: PartId) -> Result<Arc<Vec<u8>>, Message> {
        if let Some(files) = self.draft {
            let content = files
                .try_with(|files| files(&part))
                .flatten()
                .ok_or(Message::MailOperation)?;
            return self.store.draft_file(content).await.map(Arc::new);
        }
        if let Some(bytes) = self.cached_part(message, &part) {
            return Ok(bytes);
        }
        let bytes = Arc::new(
            self.store
                .attachment(message, part.clone(), self.generation, None)
                .await?,
        );
        if let Some(generation) = self.generation {
            self.cache
                .try_with(|cache| cache.insert(message, generation, part, &bytes));
        }
        Ok(bytes)
    }
}

/// A real MIME part can be fetched on demand. An extracted entry is already
/// complete, as is a part the page had read; the synthetic part id of the
/// former is only for viewers and inspectors.
enum AttachmentSource {
    Part(Attachment),
    Entry(AttachmentData),
}

impl AttachmentSource {
    fn attachment(&self) -> &Attachment {
        match self {
            Self::Part(attachment) => attachment,
            Self::Entry(data) => &data.attachment,
        }
    }
}

#[derive(Clone, PartialEq)]
struct AttachmentData {
    /// Recent use is recorded for a MIME part, never for an archive entry.
    source: Option<AttachmentRef>,
    /// A center action must still refer to a visible file when it writes.
    /// An extracted entry keeps the identity of the containing archive here.
    catalog: Option<AttachmentRef>,
    attachment: Attachment,
    bytes: Arc<Vec<u8>>,
}

impl AttachmentData {
    fn from_part(
        message: MessageId,
        generation: Option<u64>,
        attachment: Attachment,
        bytes: Arc<Vec<u8>>,
        indexed: bool,
    ) -> Self {
        Self {
            source: history_source(message, generation, &attachment),
            catalog: generation
                .filter(|_| indexed)
                .map(|generation| AttachmentRef {
                    message,
                    generation,
                    part: attachment.part.clone(),
                }),
            attachment,
            bytes,
        }
    }

    /// A cache hit, a folder picker and a security confirmation can all
    /// outlive the original. Check locally without downloading a second time.
    async fn validate(&self, store: Store) -> Result<(), Message> {
        let Some(source) = &self.catalog else {
            // A reader can show unindexed and decrypted parts.
            return Ok(());
        };
        match store
            .query_raw(Query::ValidateAttachments {
                files: vec![source.clone()],
            })
            .await
        {
            Ok(Response::ValidateAttachments(valid)) if valid == [true] => Ok(()),
            Ok(Response::ValidateAttachments(_)) => {
                Err(Message::Label("attachments.export.changed"))
            }
            _ => Err(Message::Label("attachments.selection_failed")),
        }
    }

    async fn inspect(
        &self,
        extensions: Extensions,
        message: MessageId,
        action: AttachmentAction,
        is_partial: bool,
    ) -> Result<AttachmentSecurityReport, Message> {
        let attachment = self.attachment.clone();
        let bytes = Arc::clone(&self.bytes);
        let base = blocking(move || inspect_attachment_bytes(&attachment, &bytes, is_partial))
            .await
            .map_err(|error| Message::Internal(error.to_string()))?;
        if extensions.security_inspectors().is_empty() {
            return Ok(base);
        }
        let input = AttachmentInspectionInput {
            message_id: message.get(),
            part: self.attachment.part.0.clone().into(),
            name: self.attachment.name.clone().map(SharedString::from),
            declared_mime: self.attachment.mime_type.clone().into(),
            detected_mime: base.detected_mime.clone().map(SharedString::from),
            sha256: base.sha256.clone().map(SharedString::from),
            size: self.attachment.size,
            is_partial,
            bytes: Rc::from(self.bytes.as_slice()),
            action,
        };
        Ok(extensions.run_security_inspectors(input, base).await)
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::AttachmentLocation;

    use super::*;

    #[test]
    fn switching_messages_evicts_reused_part_ids_and_ignores_late_downloads() {
        let mut cache = PartCache::default();
        let first = MessageId::new(1);
        let second = MessageId::new(2);
        let part = PartId("2".into());
        let a = Arc::new(vec![1]);
        let b = Arc::new(vec![2]);
        cache.select(Some(first));
        cache.insert(first, 5, part.clone(), &a);
        assert_eq!(cache.get(first, 5, &part), Some(Arc::clone(&a)));
        assert!(cache.get(first, 6, &part).is_none());
        assert!(cache.get(second, 5, &part).is_none());
        cache.select(Some(second));
        cache.insert(second, 5, part.clone(), &b);
        cache.insert(first, 5, part.clone(), &a);
        assert_eq!(cache.get(second, 5, &part), Some(b));
        assert!(cache.get(first, 5, &part).is_none());
        cache.select(Some(first));
        assert!(cache.get(first, 5, &part).is_none());
    }

    #[test]
    fn recent_files_require_a_bound_non_inline_unprotected_source() {
        let message = MessageId::new(7);
        let mut file = Attachment {
            part: PartId("1.2".into()),
            name: None,
            mime_type: "text/plain".into(),
            size: 4,
            content_id: None,
            inline: false,
            location: AttachmentLocation::Cached,
        };
        assert!(history_source(message, None, &file).is_none());
        assert_eq!(
            history_source(message, Some(9), &file),
            Some(AttachmentRef {
                message,
                generation: 9,
                part: file.part.clone(),
            })
        );
        file.inline = true;
        assert!(history_source(message, Some(9), &file).is_none());
        file.inline = false;
        file.part = PartId("secure:1.2".into());
        assert!(history_source(message, Some(9), &file).is_none());
    }
}
